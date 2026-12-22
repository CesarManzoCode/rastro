//! Batches of one partition (contract §7.1) and the offset bookkeeping that keeps exactly one row
//! per Kafka message (§7.4, D03).
//!
//! A batch closes at [`MAX_BATCH_ROWS`] messages, at [`MAX_BATCH_BYTES`] of payload or
//! [`MAX_BATCH_WAIT`] after its first message. Its rows go to `rastro.events` in offset order, in
//! as few `INSERT`s as the caps allow (one unless symbolication made the rows bigger than the
//! payloads), each atomic, the next sent only after the previous one is confirmed. So the rows of
//! a partition in ClickHouse are always every offset up to `max(kafka_offset)`, which is where the
//! consumer resumes.

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use rdkafka::Offset;

use crate::clickhouse::{EventRow, MAX_BATCH_BYTES, MAX_BATCH_ROWS, resume_offset};

/// Longest time a batch stays open after its first message (§7.1).
pub const MAX_BATCH_WAIT: Duration = Duration::from_millis(500);

/// One Kafka message, detached from the consumer. A message without payload has an empty one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub partition: u16,
    pub offset: u64,
    pub payload: Vec<u8>,
}

/// Collects the messages of one partition into batches.
#[derive(Debug, Default)]
pub struct Batcher {
    messages: Vec<Message>,
    bytes: usize,
    opened_at: Option<Instant>,
}

impl Batcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// When the open batch must close by time; `None` while it is empty.
    pub fn deadline(&self) -> Option<Instant> {
        if self.is_empty() {
            return None;
        }
        self.opened_at.map(|opened| opened + MAX_BATCH_WAIT)
    }

    /// Whether the open batch has reached its time cap at `now`.
    pub fn is_due(&self, now: Instant) -> bool {
        self.deadline().is_some_and(|deadline| now >= deadline)
    }

    /// Adds `message`, received at `now`, and returns the batch it closes, if any. A message that
    /// would take the open batch over [`MAX_BATCH_BYTES`] closes it and opens the next one; a
    /// batch that reaches [`MAX_BATCH_ROWS`] messages or [`MAX_BATCH_BYTES`] closes with it.
    pub fn push(&mut self, message: Message, now: Instant) -> Option<Vec<Message>> {
        if !self.messages.is_empty() && self.bytes + message.payload.len() > MAX_BATCH_BYTES {
            let closed = self.take();
            self.add(message, now);
            return Some(closed);
        }
        self.add(message, now);
        (self.messages.len() >= MAX_BATCH_ROWS || self.bytes >= MAX_BATCH_BYTES)
            .then(|| self.take())
    }

    /// Closes the open batch (time cap) and returns it, possibly empty.
    pub fn take(&mut self) -> Vec<Message> {
        self.bytes = 0;
        self.opened_at = None;
        std::mem::take(&mut self.messages)
    }

    fn add(&mut self, message: Message, now: Instant) {
        self.opened_at.get_or_insert(now);
        self.bytes += message.payload.len();
        self.messages.push(message);
    }
}

/// Start offset of each partition (§7.1, §7.4): `max(kafka_offset)+1` of its rows in
/// `rastro.events`, or the beginning of the partition when it has none.
pub fn start_offsets(partitions: &[u16], max_offsets: &BTreeMap<u16, u64>) -> Vec<(u16, Offset)> {
    partitions
        .iter()
        .map(|&partition| {
            let offset = match resume_offset(max_offsets, partition) {
                Some(next) => Offset::Offset(next as i64),
                None => Offset::Beginning,
            };
            (partition, offset)
        })
        .collect()
}

/// Consecutive ranges of `rows` that each fit one atomic `INSERT` under the caps of §7.1, in
/// order. A row bigger than [`MAX_BATCH_BYTES`] goes alone.
pub fn insert_chunks(rows: &[EventRow]) -> Vec<Range<usize>> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut bytes = 0;
    for (index, row) in rows.iter().enumerate() {
        let len = row.encoded_len();
        let rows_in_chunk = index - start;
        if rows_in_chunk > 0 && (rows_in_chunk >= MAX_BATCH_ROWS || bytes + len > MAX_BATCH_BYTES) {
            chunks.push(start..index);
            start = index;
            bytes = 0;
        }
        bytes += len;
    }
    if start < rows.len() {
        chunks.push(start..rows.len());
    }
    chunks
}

/// Index of the first row of `rows` (in offset order) that is not in ClickHouse when the
/// partition's `max(kafka_offset)` is `max_offset`: the rows before it landed already.
pub fn first_unwritten(rows: &[EventRow], max_offset: Option<u64>) -> usize {
    match max_offset {
        Some(max) => rows.partition_point(|row| row.kafka_offset <= max),
        None => 0,
    }
}

/// Whether a message at `offset` is new for a partition whose next unwritten offset is `next`
/// (`None` before the first message). Older offsets are already in ClickHouse and are skipped.
pub fn is_new(offset: u64, next: Option<u64>) -> bool {
    next.is_none_or(|next| offset >= next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clickhouse::dead_event_row;
    use rastro_core::event::DeadReason;

    fn message(offset: u64, bytes: usize) -> Message {
        Message {
            partition: 3,
            offset,
            payload: vec![b'x'; bytes],
        }
    }

    #[test]
    fn batch_closes_at_the_row_cap() {
        let now = Instant::now();
        let mut batcher = Batcher::new();
        for offset in 0..MAX_BATCH_ROWS as u64 - 1 {
            assert_eq!(batcher.push(message(offset, 10), now), None);
        }
        let batch = batcher
            .push(message(MAX_BATCH_ROWS as u64 - 1, 10), now)
            .expect("the 20 000th message closes the batch");
        assert_eq!(batch.len(), MAX_BATCH_ROWS);
        assert_eq!(batch.last().unwrap().offset, MAX_BATCH_ROWS as u64 - 1);
        assert!(batcher.is_empty());
        assert_eq!(batcher.deadline(), None);
    }

    #[test]
    fn batch_closes_at_the_byte_cap() {
        let now = Instant::now();
        let mut batcher = Batcher::new();
        let quarter = MAX_BATCH_BYTES / 4;
        for offset in 0..3 {
            assert_eq!(batcher.push(message(offset, quarter), now), None);
        }
        // Exactly 8 MiB closes the batch with the message.
        let batch = batcher
            .push(message(3, quarter), now)
            .expect("8 MiB closes");
        assert_eq!(batch.len(), 4);
        assert!(batcher.is_empty());

        // A message that does not fit closes the open batch and starts the next one.
        assert_eq!(batcher.push(message(4, quarter * 3), now), None);
        let later = now + Duration::from_millis(100);
        let batch = batcher
            .push(message(5, quarter + 1), later)
            .expect("over 8 MiB");
        assert_eq!(batch.iter().map(|m| m.offset).collect::<Vec<_>>(), [4]);
        assert!(!batcher.is_empty());
        assert_eq!(batcher.deadline(), Some(later + MAX_BATCH_WAIT));
        assert_eq!(
            batcher.take().iter().map(|m| m.offset).collect::<Vec<_>>(),
            [5]
        );
    }

    #[test]
    fn batch_closes_500_ms_after_its_first_message() {
        let start = Instant::now();
        let mut batcher = Batcher::new();
        assert!(
            !batcher.is_due(start + Duration::from_secs(60)),
            "empty batches never close"
        );
        assert_eq!(batcher.push(message(0, 10), start), None);
        assert_eq!(
            batcher.push(message(1, 10), start + Duration::from_millis(400)),
            None
        );
        assert_eq!(batcher.deadline(), Some(start + Duration::from_millis(500)));
        assert!(!batcher.is_due(start + Duration::from_millis(499)));
        assert!(batcher.is_due(start + Duration::from_millis(500)));
        assert_eq!(batcher.take().len(), 2);
        assert!(!batcher.is_due(start + Duration::from_secs(60)));
    }

    #[test]
    fn start_offsets_follow_the_max_offset_of_existing_rows() {
        let max_offsets = BTreeMap::from([(0, 41), (2, 0), (40, 7)]);
        let starts = start_offsets(&[0, 1, 2], &max_offsets);
        assert_eq!(
            starts,
            [
                (0, Offset::Offset(42)),
                (1, Offset::Beginning),
                (2, Offset::Offset(1))
            ]
        );
        assert_eq!(
            start_offsets(&[0, 1], &BTreeMap::new()),
            [(0, Offset::Beginning), (1, Offset::Beginning)]
        );
    }

    fn rows(offsets: std::ops::Range<u64>, raw_bytes: usize) -> Vec<EventRow> {
        offsets
            .map(|offset| {
                dead_event_row(
                    &vec![b'r'; raw_bytes],
                    DeadReason::InvalidJson,
                    0,
                    3,
                    offset,
                )
            })
            .collect()
    }

    #[test]
    fn rows_split_into_ordered_chunks_under_the_caps() {
        let small = rows(0..10, 10);
        assert_eq!(insert_chunks(&small), vec![0..10]);
        assert!(insert_chunks(&[]).is_empty());

        let many = rows(0..MAX_BATCH_ROWS as u64 + 5, 1);
        assert_eq!(
            insert_chunks(&many),
            [0..MAX_BATCH_ROWS, MAX_BATCH_ROWS..MAX_BATCH_ROWS + 5]
        );

        // 64 KiB of raw each: 8 MiB holds a bit less than 128 rows.
        let big = rows(0..300, 64 * 1024);
        let chunks = insert_chunks(&big);
        assert_eq!(chunks.first().unwrap().start, 0);
        assert_eq!(chunks.last().unwrap().end, 300);
        for pair in chunks.windows(2) {
            assert_eq!(pair[0].end, pair[1].start, "chunks are consecutive");
        }
        for chunk in &chunks {
            crate::clickhouse::check_batch(&big[chunk.clone()]).expect("chunk fits");
        }
        assert!(chunks.len() >= 3);
    }

    #[test]
    fn rows_already_in_clickhouse_are_not_written_again() {
        let chunk = rows(10..15, 1);
        assert_eq!(first_unwritten(&chunk, None), 0);
        assert_eq!(first_unwritten(&chunk, Some(9)), 0);
        assert_eq!(first_unwritten(&chunk, Some(12)), 3);
        assert_eq!(first_unwritten(&chunk, Some(14)), 5);
        assert_eq!(first_unwritten(&chunk, Some(99)), 5);
    }

    #[test]
    fn offsets_before_the_next_unwritten_are_skipped() {
        assert!(is_new(0, None));
        assert!(is_new(42, Some(42)));
        assert!(is_new(43, Some(42)));
        assert!(!is_new(41, Some(42)));
    }
}
