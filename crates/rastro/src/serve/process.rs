//! CPU work of one batch (contract §7.1): validate, symbolicate with the shared store and cache,
//! group with the rules, and count each event in the shared spike detector at its receipt time
//! (§7.5, D21). Runs inside `spawn_blocking`.
//!
//! The detector's outputs (spikes, alerts, notifications) are handed to the alert publisher while
//! the detector is still locked, so they reach it in the order the detector made them, whatever
//! partition produced them. Alerts are therefore at least once (§7.4): a batch reprocessed after a
//! restart can fire its alert again.

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard};

use rastro_core::alerts::Notification;
use rastro_core::event::{DeadReason, ExceptionEvent, FrameLang, Stacktrace, parse_event};
use rastro_core::grouping::{Rules, group_event};
use rastro_core::spikes::{Monitor, Output, Spike};
use rastro_core::symbolication::{CacheStats, SymbolStore, symbolicate_event};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use super::batch::Message;
use crate::clickhouse::{
    AlertRow, EventRow, IssueRow, STATUS_OK, alert_row, dead_event_row, issue_row, ok_event_row,
};

/// Shared state of the partition tasks: the symbol store with its cache, the grouping rules, the
/// spike detector with its alert limiter, and the issues this process has already written.
pub struct Processor {
    store: SymbolStore,
    rules: Rules,
    monitor: Mutex<Monitor>,
    publish: UnboundedSender<Vec<Output>>,
    known_issues: Mutex<HashSet<Uuid>>,
}

/// Frame counts of a batch: `(lang, outcome, count)`.
pub type FrameCounts = Vec<(&'static str, String, u64)>;

/// The result of processing one batch.
#[derive(Debug, Default)]
pub struct Processed {
    /// One row per message, in the order of the messages.
    pub rows: Vec<EventRow>,
    /// Rows of the issues first seen by this process in this batch.
    pub issues: Vec<IssueRow>,
    /// Resolved frames of the `ok` rows by language and outcome.
    pub frames: FrameCounts,
    /// `$rastro_sent_at` (Unix ms) of the `ok` rows that carry it.
    pub sent_at_ms: Vec<i64>,
}

/// The per-event work of part of a batch, before it is joined (see [`Processor::prepare`]).
#[derive(Debug, Default)]
pub struct Prepared {
    /// One row per message, in the order of the messages.
    rows: Vec<EventRow>,
    /// The issue row of the first `ok` event of each issue in this part, in order.
    candidates: Vec<IssueRow>,
    frames: FrameCounts,
    sent_at_ms: Vec<i64>,
}

impl Processor {
    /// A processor that sends the detector's outputs to `publish`.
    pub fn new(
        store: SymbolStore,
        rules: Rules,
        monitor: Monitor,
        publish: UnboundedSender<Vec<Output>>,
    ) -> Self {
        Self {
            store,
            rules,
            monitor: Mutex::new(monitor),
            publish,
            known_issues: Mutex::new(HashSet::new()),
        }
    }

    /// Processes the messages of one batch, received at `received_ms` (Unix ms). Every message
    /// gives exactly one row, `ok` or `dead` (§7.3), in the same order; a dead message never
    /// stops the batch. The same as [`Processor::finish`] of one [`Processor::prepare`].
    #[cfg(test)]
    pub fn process(&self, messages: &[Message], received_ms: i64) -> Processed {
        self.finish(vec![self.prepare(messages, received_ms)], received_ms)
    }

    /// The per-event work of consecutive messages of a batch (validate, symbolicate, group and
    /// build rows), which needs no lock but the symbol cache's: the parts of one batch can be
    /// prepared on several threads and joined, in message order, by [`Processor::finish`].
    pub fn prepare(&self, messages: &[Message], received_ms: i64) -> Prepared {
        let mut prepared = Prepared {
            rows: Vec::with_capacity(messages.len()),
            ..Prepared::default()
        };
        let mut seen = HashSet::new();
        for message in messages {
            let (partition, offset) = (message.partition, message.offset);
            let dead =
                |reason| dead_event_row(&message.payload, reason, received_ms, partition, offset);
            let row = match parse_event(&message.payload) {
                Err(invalid) => dead(invalid.reason()),
                Ok(mut event) => match symbolicate_event(&mut event, &self.store) {
                    Err(_) => dead(DeadReason::CorruptSymbolSet),
                    Ok(()) => {
                        let grouping = group_event(&event, &self.rules);
                        count_frames(&event, &mut prepared.frames);
                        prepared.sent_at_ms.extend(sent_at_ms(&event));
                        if seen.insert(grouping.issue_id) {
                            prepared.candidates.push(issue_row(
                                &event,
                                &grouping,
                                received_ms,
                                issue_version(received_ms),
                            ));
                        }
                        ok_event_row(&event, &grouping, received_ms, partition, offset)
                    }
                },
            };
            prepared.rows.push(row);
        }
        prepared
    }

    /// Joins the prepared parts of one batch, in message order: keeps the issues this process
    /// sees for the first time (the first sighting in the batch wins) and counts every `ok` row
    /// in the spike detector at `received_ms`.
    pub fn finish(&self, parts: Vec<Prepared>, received_ms: i64) -> Processed {
        let mut processed = Processed {
            rows: Vec::with_capacity(parts.iter().map(|part| part.rows.len()).sum()),
            ..Processed::default()
        };
        let mut candidates = Vec::new();
        for part in parts {
            processed.rows.extend(part.rows);
            for (lang, outcome, count) in part.frames {
                add_frames(&mut processed.frames, lang, &outcome, count);
            }
            processed.sent_at_ms.extend(part.sent_at_ms);
            candidates.extend(part.candidates);
        }

        {
            let mut known = lock(&self.known_issues);
            for issue in candidates {
                if known.insert(issue.issue_id) {
                    processed.issues.push(issue);
                }
            }
        }

        let mut monitor = lock(&self.monitor);
        let mut outputs = Vec::new();
        for row in processed.rows.iter().filter(|row| row.status == STATUS_OK) {
            outputs.extend(monitor.observe(&row.issue_id.to_string(), received_ms));
        }
        self.send(outputs);
        drop(monitor);
        processed
    }

    /// Moves the detector's clock to `now_ms`, closing the buckets and alert windows that ended,
    /// so spikes and digests come out while no event arrives.
    pub fn advance_to(&self, now_ms: i64) {
        let mut monitor = lock(&self.monitor);
        let outputs = monitor.advance_to(now_ms);
        self.send(outputs);
        drop(monitor);
    }

    /// Counters and size of the symbol cache.
    pub fn cache_stats(&self) -> CacheStats {
        self.store.stats()
    }

    /// Hands outputs to the publisher; call it with the detector locked.
    fn send(&self, outputs: Vec<Output>) {
        if !outputs.is_empty() && self.publish.send(outputs).is_err() {
            tracing::error!("the alert publisher is gone; spikes and alerts are lost");
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .expect("a partition task panicked while holding shared pipeline state")
}

/// `version` of an issue row first seen at `first_seen_ms`: earlier sightings get higher
/// versions, so the `ReplacingMergeTree` of `rastro.issues` keeps the first row written for an
/// issue when a restart writes it again.
pub fn issue_version(first_seen_ms: i64) -> u64 {
    u64::MAX - u64::try_from(first_seen_ms).unwrap_or(0)
}

/// `$rastro_sent_at` of an event, when it is an integer of Unix milliseconds.
fn sent_at_ms(event: &ExceptionEvent) -> Option<i64> {
    event
        .properties
        .extra
        .get("$rastro_sent_at")
        .and_then(Value::as_i64)
}

/// Adds the resolved frames of `event` to `counts` by language and outcome.
fn count_frames(event: &ExceptionEvent, counts: &mut FrameCounts) {
    for exception in &event.properties.exception_list {
        let Some(Stacktrace::Resolved { frames }) = &exception.stacktrace else {
            continue;
        };
        for frame in frames {
            let lang = match frame.lang {
                FrameLang::JavaScript => "javascript",
                FrameLang::Java => "java",
                FrameLang::Unknown => "unknown",
            };
            let outcome = if frame.resolved {
                "resolved"
            } else {
                frame.resolve_failure.as_deref().unwrap_or("unresolved")
            };
            add_frames(counts, lang, outcome, 1);
        }
    }
}

/// Adds `count` frames of `lang` and `outcome` to `counts`.
fn add_frames(counts: &mut FrameCounts, lang: &'static str, outcome: &str, count: u64) {
    match counts
        .iter_mut()
        .find(|(l, o, _)| *l == lang && o == outcome)
    {
        Some((_, _, total)) => *total += count,
        None => counts.push((lang, outcome.to_owned(), count)),
    }
}

/// What the detector's outputs turn into: the spike count, one `rastro.alerts` row per alert and
/// the notifications for `RASTRO_NOTIFY_PATH`, in order.
#[derive(Debug, Default, PartialEq)]
pub struct AlertOutputs {
    pub spikes: u64,
    pub rows: Vec<AlertRow>,
    pub notifications: Vec<Notification>,
}

/// Pairs every alert with the spike right before it (the order of `Monitor`'s outputs).
pub fn alert_outputs(outputs: Vec<Output>) -> AlertOutputs {
    let mut result = AlertOutputs::default();
    let mut spike: Option<Spike> = None;
    for output in outputs {
        match output {
            Output::Spike(next) => {
                result.spikes += 1;
                spike = Some(next);
            }
            Output::Alert(alert) => match spike.take() {
                Some(spike) => match alert_row(&spike, &alert) {
                    Ok(row) => result.rows.push(row),
                    Err(error) => tracing::error!(%error, "alert not recorded"),
                },
                None => tracing::error!(issue_id = %alert.issue_id, "alert without its spike"),
            },
            Output::Notification(notification) => result.notifications.push(notification),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clickhouse::STATUS_DEAD;
    use rastro_core::alerts::{Alert, AlertStatus};
    use rastro_core::event::MAX_EVENT_BYTES;
    use rastro_core::spikes::SpikeConfig;
    use std::path::PathBuf;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    const CORRUPT_CHUNK: &str = "5c2e4f9a-7b1d-4e3a-9c0f-1a2b3c4d5e6f";

    fn config() -> SpikeConfig {
        SpikeConfig::from_json(include_str!("../../../../fixtures/spikes/config.json"))
            .expect("fixture config loads")
    }

    /// A store whose map for the chunk of `js_simple.json` is corrupt; nothing else is there.
    fn store(name: &str) -> (PathBuf, SymbolStore) {
        let dir = std::env::temp_dir().join(format!(
            "rastro-serve-{name}-{}-{}",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(dir.join("js")).expect("create store");
        std::fs::write(
            dir.join("js").join(format!("{CORRUPT_CHUNK}.map")),
            r#"{"version":3,"sources":[]}"#,
        )
        .expect("write map");
        let store = SymbolStore::new(&dir, 1 << 20);
        (dir, store)
    }

    fn processor(name: &str) -> (PathBuf, Processor, UnboundedReceiver<Vec<Output>>) {
        let (dir, store) = store(name);
        let (publish, published) = unbounded_channel();
        let processor = Processor::new(store, Rules::empty(), Monitor::new(&config()), publish);
        (dir, processor, published)
    }

    fn message(offset: u64, payload: &[u8]) -> Message {
        Message {
            partition: 4,
            offset,
            payload: payload.to_vec(),
        }
    }

    fn mixed_batch() -> Vec<Message> {
        let mut oversized = br#"{"event":"$exception","pad":""#.to_vec();
        oversized.extend(vec![b'a'; MAX_EVENT_BYTES]);
        oversized.extend(br#""}"#);
        vec![
            message(
                100,
                include_bytes!("../../../../fixtures/events/js_chained.json"),
            ),
            message(101, b"{not json"),
            message(
                103,
                include_bytes!("../../../../fixtures/events/invalid/wrong_event.json"),
            ),
            message(
                104,
                include_bytes!("../../../../fixtures/events/js_simple.json"),
            ),
            message(105, &oversized),
            message(106, b""),
            message(
                107,
                include_bytes!("../../../../fixtures/events/custom.json"),
            ),
            message(
                108,
                include_bytes!("../../../../fixtures/events/invalid/exception_without_type.json"),
            ),
        ]
    }

    #[test]
    fn mixed_batch_classifies_dead_events_without_stopping() {
        let (dir, processor, mut published) = processor("mixed");
        let processed = processor.process(&mixed_batch(), 1_800_000_000_000);
        let summary: Vec<(u64, i8, &str)> = processed
            .rows
            .iter()
            .map(|row| (row.kafka_offset, row.status, row.dead_reason.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                (100, STATUS_OK, ""),
                (101, STATUS_DEAD, "invalid_json"),
                (103, STATUS_DEAD, "invalid_schema"),
                (104, STATUS_DEAD, "corrupt_symbol_set"),
                (105, STATUS_DEAD, "oversized"),
                (106, STATUS_DEAD, "invalid_json"),
                (107, STATUS_OK, ""),
                (108, STATUS_DEAD, "invalid_schema"),
            ]
        );
        let corrupt = &processed.rows[3];
        assert_eq!(
            corrupt.uuid,
            Uuid::parse_str("0193a1b0-0000-4000-8000-000000000001").unwrap()
        );
        assert!(corrupt.raw.contains(CORRUPT_CHUNK));
        assert_eq!(
            processed.rows[4].raw.len(),
            crate::clickhouse::MAX_RAW_BYTES
        );
        assert!(processed.rows.iter().all(|row| row.kafka_partition == 4));

        // Each valid event opens its issue once; a second batch opens none.
        let ok_issues: Vec<Uuid> = processed
            .rows
            .iter()
            .filter(|row| row.status == STATUS_OK)
            .map(|row| row.issue_id)
            .collect();
        assert_eq!(
            processed
                .issues
                .iter()
                .map(|i| i.issue_id)
                .collect::<Vec<_>>(),
            ok_issues
        );
        assert!(
            processed
                .issues
                .iter()
                .all(|i| i.first_seen == 1_800_000_000_000)
        );
        let again = processor.process(&mixed_batch(), 1_800_000_000_500);
        assert!(again.issues.is_empty());
        assert_eq!(again.rows.len(), processed.rows.len());

        // Frames of the ok rows only: the chained JS event has no symbols in the store.
        assert!(
            processed
                .frames
                .iter()
                .any(|(lang, outcome, n)| *lang == "javascript"
                    && outcome == "missing_symbol_set"
                    && *n > 0)
        );
        assert!(published.try_recv().is_err(), "two events spike nothing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn processed_batch_keeps_order_and_one_row_per_offset() {
        let (dir, processor, _published) = processor("order");
        let chained = include_bytes!("../../../../fixtures/events/js_chained.json");
        let messages: Vec<Message> = (0..50)
            .map(|i| match i % 3 {
                0 => message(1_000 + i * 2, chained),
                1 => message(1_000 + i * 2, b"[]"),
                _ => message(1_000 + i * 2, br#"{"event":"$exception","properties":{"$exception_list":[{"type":"E","value":"v"}],"$rastro_sent_at":5}}"#),
            })
            .collect();
        let processed = processor.process(&messages, 2_000);
        assert_eq!(processed.rows.len(), messages.len());
        assert_eq!(
            processed
                .rows
                .iter()
                .map(|r| r.kafka_offset)
                .collect::<Vec<_>>(),
            messages.iter().map(|m| m.offset).collect::<Vec<_>>()
        );
        // Rows without a valid uuid (17 dead, 16 ok) get the one of their offset.
        let offset_uuids = processed
            .rows
            .iter()
            .filter(|r| r.uuid == crate::clickhouse::offset_uuid(4, r.kafka_offset))
            .count();
        assert_eq!(offset_uuids, 17 + 16);
        assert_eq!(processed.sent_at_ms, vec![5; 16]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn earlier_sightings_win_the_issue_version() {
        assert!(issue_version(1_000) > issue_version(2_000));
        assert_eq!(issue_version(0), u64::MAX);
    }

    #[test]
    fn alerts_pair_with_their_spike() {
        let issue = Uuid::new_v4().to_string();
        let spike = Spike {
            issue_id: issue.clone(),
            bucket_start: 1_800_000_000,
            count: 40,
            baseline: 2.0,
        };
        let alert = Alert {
            issue_id: issue.clone(),
            bucket_start: 1_800_000_000,
            window_start: 1_800_000_300,
            status: AlertStatus::Emitted,
        };
        let notification = Notification {
            window_start: 1_800_000_300,
            issue_ids: vec![issue.clone()],
            digest: false,
        };
        let out = alert_outputs(vec![
            Output::Spike(spike.clone()),
            Output::Alert(alert.clone()),
            Output::Notification(notification.clone()),
        ]);
        assert_eq!(out.spikes, 1);
        assert_eq!(out.rows, [alert_row(&spike, &alert).unwrap()]);
        assert_eq!(out.notifications, [notification]);
    }
}
