//! ClickHouse writer of the pipeline (contract §7.2–§7.4, D02, D03).
//!
//! Rows for `rastro.events`, `rastro.issues` and `rastro.alerts`, the pure conversions that build
//! them, the batch insert into `rastro.events` and the queries that resume the consumer
//! (`max(kafka_offset)` per partition) and rebuild the spike detector (counts per issue and
//! bucket of the last hour), plus the queries that settle an `INSERT` whose outcome the client
//! did not see. `inserted_at` is never sent: the server fills it.

use std::collections::BTreeMap;

use anyhow::Context;
use clickhouse::{Client, Row};
use rastro_core::alerts::{Alert, AlertStatus};
use rastro_core::event::{DeadReason, ExceptionEvent};
use rastro_core::grouping::Grouping;
use rastro_core::spikes::Spike;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Most rows of one `INSERT` into `rastro.events` (§7.1).
pub const MAX_BATCH_ROWS: usize = 20_000;
/// Most bytes of one `INSERT` into `rastro.events` (§7.1), counted as RowBinary.
pub const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;
/// Longest `raw` payload kept in a dead row (§7.2).
pub const MAX_RAW_BYTES: usize = 64 * 1024;
/// Longest issue `name` and `description`, in characters (§7.2).
pub const MAX_ISSUE_TEXT_CHARS: usize = 255;

/// Namespace of the UUID v5 of `<partition>:<offset>` given to rows without a valid `uuid`.
pub const OFFSET_NAMESPACE: Uuid = Uuid::from_u128(0x3f0c_2a5e_6d1b_4c7a_9e84_51b2_7d90_c3a6);

/// `Enum8` values of `rastro.events.status`.
pub const STATUS_OK: i8 = 1;
pub const STATUS_DEAD: i8 = 2;

/// One row of `rastro.events`, in column order; timestamps are Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Row, Serialize, Deserialize)]
pub struct EventRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub uuid: Uuid,
    pub status: i8,
    pub dead_reason: String,
    pub timestamp: i64,
    pub distinct_id: String,
    #[serde(with = "clickhouse::serde::uuid")]
    pub issue_id: Uuid,
    pub fingerprint: String,
    pub fingerprint_source: String,
    pub exception_types: Vec<String>,
    pub exception_values: Vec<String>,
    pub exception_list: String,
    pub properties: String,
    pub raw: String,
    pub kafka_partition: u16,
    pub kafka_offset: u64,
}

impl EventRow {
    /// Size of the row in RowBinary: what the row adds to the body of the `INSERT`.
    pub fn encoded_len(&self) -> usize {
        // uuid, status, timestamp, issue_id, kafka_partition, kafka_offset.
        let fixed = 16 + 1 + 8 + 16 + 2 + 8;
        let strings = [
            &self.dead_reason,
            &self.distinct_id,
            &self.fingerprint,
            &self.fingerprint_source,
            &self.exception_list,
            &self.properties,
            &self.raw,
        ];
        fixed
            + strings.iter().map(|s| string_len(s)).sum::<usize>()
            + array_len(&self.exception_types)
            + array_len(&self.exception_values)
    }
}

/// One row of `rastro.issues`; `first_seen` is Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Row, Serialize, Deserialize)]
pub struct IssueRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub issue_id: Uuid,
    pub fingerprint: String,
    pub fingerprint_source: String,
    pub name: String,
    pub description: String,
    pub first_seen: i64,
    pub version: u64,
}

/// One row of `rastro.alerts`; `bucket_start` and `window_start` are Unix seconds.
#[derive(Debug, Clone, PartialEq, Row, Serialize, Deserialize)]
pub struct AlertRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub issue_id: Uuid,
    pub bucket_start: u32,
    pub window_start: u32,
    pub count: u32,
    pub baseline: f64,
    pub status: String,
}

/// UUID v5 of `<partition>:<offset>` in [`OFFSET_NAMESPACE`].
pub fn offset_uuid(partition: u16, offset: u64) -> Uuid {
    Uuid::new_v5(
        &OFFSET_NAMESPACE,
        format!("{partition}:{offset}").as_bytes(),
    )
}

/// The `ok` row of a symbolicated and grouped event read from `partition` at `offset`.
///
/// `timestamp` is the event's own when it is a valid ISO 8601 instant, else `received_ms`. An
/// event without `uuid` gets the one of its offset. `exception_list` is the resolved chain in
/// JSON and `properties` every other property in JSON; `raw` stays empty.
pub fn ok_event_row(
    event: &ExceptionEvent,
    grouping: &Grouping,
    received_ms: i64,
    partition: u16,
    offset: u64,
) -> EventRow {
    let list = &event.properties.exception_list;
    let mut properties =
        serde_json::to_value(&event.properties).expect("event properties serialize to JSON");
    if let Value::Object(map) = &mut properties {
        map.remove("$exception_list");
    }
    EventRow {
        uuid: event.uuid.unwrap_or_else(|| offset_uuid(partition, offset)),
        status: STATUS_OK,
        dead_reason: String::new(),
        timestamp: event
            .timestamp
            .as_deref()
            .and_then(parse_timestamp_ms)
            .unwrap_or(received_ms),
        distinct_id: event.distinct_id().unwrap_or_default().to_owned(),
        issue_id: grouping.issue_id,
        fingerprint: grouping.fingerprint.clone(),
        fingerprint_source: grouping.source.as_str().to_owned(),
        exception_types: list.iter().map(|e| e.exception_type.clone()).collect(),
        exception_values: list.iter().map(|e| e.value.clone()).collect(),
        exception_list: serde_json::to_string(list).expect("exception list serializes to JSON"),
        properties: properties.to_string(),
        raw: String::new(),
        kafka_partition: partition,
        kafka_offset: offset,
    }
}

/// The `dead` row of `payload`, read from `partition` at `offset`, with its reason (§7.3).
///
/// `uuid` and `distinct_id` come from the payload when it is a JSON object that carries them
/// (`uuid` only when valid); otherwise `uuid` is the one of the offset. `raw` is the payload,
/// with invalid UTF-8 replaced, truncated to [`MAX_RAW_BYTES`] on a character boundary.
pub fn dead_event_row(
    payload: &[u8],
    reason: DeadReason,
    received_ms: i64,
    partition: u16,
    offset: u64,
) -> EventRow {
    let root = match serde_json::from_slice::<Value>(payload) {
        Ok(Value::Object(root)) => Some(root),
        _ => None,
    };
    let uuid = root
        .as_ref()
        .and_then(|r| r.get("uuid"))
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok());
    let distinct_id = root.as_ref().and_then(|r| {
        id_text(r.get("distinct_id"))
            .or_else(|| id_text(r.get("properties").and_then(|p| p.get("distinct_id"))))
    });
    EventRow {
        uuid: uuid.unwrap_or_else(|| offset_uuid(partition, offset)),
        status: STATUS_DEAD,
        dead_reason: reason.as_str().to_owned(),
        timestamp: received_ms,
        distinct_id: distinct_id.unwrap_or_default(),
        issue_id: Uuid::nil(),
        fingerprint: String::new(),
        fingerprint_source: String::new(),
        exception_types: Vec::new(),
        exception_values: Vec::new(),
        exception_list: String::new(),
        properties: String::new(),
        raw: truncate_utf8(String::from_utf8_lossy(payload).into_owned(), MAX_RAW_BYTES),
        kafka_partition: partition,
        kafka_offset: offset,
    }
}

/// The `rastro.issues` row of the first event of an issue (§7.2): `name` and `description` from
/// `$issue_name` and `$issue_description` when they are strings, else the type and the message
/// of the first exception, truncated to [`MAX_ISSUE_TEXT_CHARS`] characters.
pub fn issue_row(
    event: &ExceptionEvent,
    grouping: &Grouping,
    first_seen_ms: i64,
    version: u64,
) -> IssueRow {
    let first = event.properties.exception_list.first();
    let property = |key: &str| {
        event
            .properties
            .extra
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let name = property("$issue_name")
        .or_else(|| first.map(|e| e.exception_type.clone()))
        .unwrap_or_default();
    let description = property("$issue_description")
        .or_else(|| first.map(|e| e.value.clone()))
        .unwrap_or_default();
    IssueRow {
        issue_id: grouping.issue_id,
        fingerprint: grouping.fingerprint.clone(),
        fingerprint_source: grouping.source.as_str().to_owned(),
        name: truncate_chars(name, MAX_ISSUE_TEXT_CHARS),
        description: truncate_chars(description, MAX_ISSUE_TEXT_CHARS),
        first_seen: first_seen_ms,
        version,
    }
}

/// The `rastro.alerts` row of an alert and the spike that fired it.
pub fn alert_row(spike: &Spike, alert: &Alert) -> anyhow::Result<AlertRow> {
    let issue_id = Uuid::parse_str(&alert.issue_id)
        .with_context(|| format!("alert issue id {:?} is not a UUID", alert.issue_id))?;
    Ok(AlertRow {
        issue_id,
        bucket_start: u32::try_from(alert.bucket_start).context("bucket_start out of range")?,
        window_start: u32::try_from(alert.window_start).context("window_start out of range")?,
        count: u32::try_from(spike.count).context("spike count out of range")?,
        baseline: spike.baseline,
        status: match alert.status {
            AlertStatus::Emitted => "emitted",
            AlertStatus::Suppressed => "suppressed",
        }
        .to_owned(),
    })
}

/// Why a batch cannot go to `rastro.events` as one atomic `INSERT`.
#[derive(Debug, PartialEq, Eq)]
pub enum BatchError {
    TooManyRows(usize),
    TooManyBytes(usize),
}

impl std::fmt::Display for BatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BatchError::TooManyRows(rows) => {
                write!(
                    f,
                    "batch of {rows} rows exceeds the {MAX_BATCH_ROWS} row limit"
                )
            }
            BatchError::TooManyBytes(bytes) => {
                write!(
                    f,
                    "batch of {bytes} bytes exceeds the {MAX_BATCH_BYTES} byte limit"
                )
            }
        }
    }
}

impl std::error::Error for BatchError {}

/// Checks the caps of §7.1 that keep the `INSERT` of a batch in one block. A single row always
/// passes: it is one block whatever its size, and refusing it would stall its partition.
pub fn check_batch(batch: &[EventRow]) -> Result<(), BatchError> {
    if batch.len() > MAX_BATCH_ROWS {
        return Err(BatchError::TooManyRows(batch.len()));
    }
    let bytes: usize = batch.iter().map(EventRow::encoded_len).sum();
    if bytes > MAX_BATCH_BYTES && batch.len() > 1 {
        return Err(BatchError::TooManyBytes(bytes));
    }
    Ok(())
}

/// HTTP client of ClickHouse. Every statement names its table with the `rastro` database, so
/// the client also works before the database exists (to apply the schema).
pub fn client(url: &str, user: &str, password: &str) -> Client {
    Client::default()
        .with_url(url)
        .with_user(user)
        .with_password(password)
}

/// Writes one batch to `rastro.events` as a single `INSERT` with
/// `input_format_parallel_parsing=0`, so the server receives it as one block and the insert is
/// atomic (§7.2, D02). A batch over the caps of §7.1 is rejected before anything is sent; an
/// empty batch sends nothing. With `query_id`, the statement runs under that id, so a caller that
/// did not see the outcome can tell when it has finished ([`insert_running`]).
pub async fn insert_events(
    client: &Client,
    batch: &[EventRow],
    query_id: Option<&str>,
) -> anyhow::Result<()> {
    check_batch(batch)?;
    if batch.is_empty() {
        return Ok(());
    }
    let mut insert = client
        .insert_unescaped::<EventRow>("rastro.events")
        .await?
        .with_setting("input_format_parallel_parsing", "0");
    if let Some(query_id) = query_id {
        insert = insert.with_setting("query_id", query_id);
    }
    for row in batch {
        insert.write(row).await?;
    }
    insert.end().await.context("inserting into rastro.events")
}

/// Writes issue rows to `rastro.issues`; rewrites of an issue collapse by `version`.
pub async fn insert_issues(client: &Client, rows: &[IssueRow]) -> anyhow::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut insert = client.insert_unescaped::<IssueRow>("rastro.issues").await?;
    for row in rows {
        insert.write(row).await?;
    }
    insert.end().await.context("inserting into rastro.issues")
}

/// Writes alert rows to `rastro.alerts`.
pub async fn insert_alerts(client: &Client, rows: &[AlertRow]) -> anyhow::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut insert = client.insert_unescaped::<AlertRow>("rastro.alerts").await?;
    for row in rows {
        insert.write(row).await?;
    }
    insert.end().await.context("inserting into rastro.alerts")
}

#[derive(Debug, Row, Deserialize)]
struct PartitionOffset {
    kafka_partition: u16,
    max_offset: u64,
}

/// `max(kafka_offset)` of every partition with rows in `rastro.events`, dead rows included.
pub async fn max_offsets(client: &Client) -> anyhow::Result<BTreeMap<u16, u64>> {
    let rows = client
        .query(
            "SELECT kafka_partition, max(kafka_offset) AS max_offset \
             FROM rastro.events GROUP BY kafka_partition",
        )
        .fetch_all::<PartitionOffset>()
        .await
        .context("reading max(kafka_offset) per partition")?;
    Ok(rows
        .into_iter()
        .map(|r| (r.kafka_partition, r.max_offset))
        .collect())
}

#[derive(Debug, Row, Deserialize)]
struct PartitionMax {
    rows: u64,
    max_offset: u64,
}

/// `max(kafka_offset)` of `partition` in `rastro.events`, or `None` when it has no rows.
pub async fn partition_max_offset(client: &Client, partition: u16) -> anyhow::Result<Option<u64>> {
    let max = client
        .query(
            "SELECT count() AS rows, max(kafka_offset) AS max_offset \
             FROM rastro.events WHERE kafka_partition = ?",
        )
        .bind(partition)
        .fetch_one::<PartitionMax>()
        .await
        .with_context(|| format!("reading max(kafka_offset) of partition {partition}"))?;
    Ok((max.rows > 0).then_some(max.max_offset))
}

/// Whether the statement with `query_id` is still running on the server.
pub async fn insert_running(client: &Client, query_id: &str) -> anyhow::Result<bool> {
    let running = client
        .query("SELECT count() FROM system.processes WHERE query_id = ?")
        .bind(query_id)
        .fetch_one::<u64>()
        .await
        .context("reading system.processes")?;
    Ok(running > 0)
}

/// Whether any `INSERT` into `rastro.events` is running on the server, such as one sent by a
/// previous process that was killed after sending it. Resuming before it ends could read a
/// `max(kafka_offset)` that does not count its rows yet.
pub async fn events_insert_running(client: &Client) -> anyhow::Result<bool> {
    let running = client
        .query(
            "SELECT count() FROM system.processes \
             WHERE startsWith(query, 'INSERT INTO rastro.events')",
        )
        .fetch_one::<u64>()
        .await
        .context("reading system.processes")?;
    Ok(running > 0)
}

/// Offset where the consumer of `partition` resumes (§7.4): `max(kafka_offset)+1`, or `None`
/// (the beginning of the partition) when it has no rows.
pub fn resume_offset(max_offsets: &BTreeMap<u16, u64>, partition: u16) -> Option<u64> {
    max_offsets.get(&partition).map(|offset| offset + 1)
}

#[derive(Debug, Row, Deserialize)]
struct BucketCount {
    #[serde(with = "clickhouse::serde::uuid")]
    issue_id: Uuid,
    bucket_start: i64,
    count: u64,
}

/// Counts of `ok` rows per (issue, bucket start in Unix seconds) over the `baseline_buckets`
/// buckets before the one of `now_ms` and that bucket itself: the input of
/// `Monitor::restore` (§7.5). Buckets are aligned to the epoch and use `inserted_at`, the
/// server-side receipt time, because the pipeline buckets by receipt time (D21).
pub async fn bucket_counts(
    client: &Client,
    now_ms: i64,
    bucket_seconds: u32,
    baseline_buckets: u32,
) -> anyhow::Result<Vec<(String, i64, u64)>> {
    let bucket_ms = i64::from(bucket_seconds) * 1000;
    let since_ms =
        now_ms.div_euclid(bucket_ms) * bucket_ms - i64::from(baseline_buckets) * bucket_ms;
    let rows = client
        .query(
            "SELECT issue_id, \
                    toInt64(intDiv(toUnixTimestamp64Milli(inserted_at), ?) * ?) AS bucket_start, \
                    count() AS count \
             FROM rastro.events \
             WHERE status = 'ok' AND inserted_at >= fromUnixTimestamp64Milli(?) \
             GROUP BY issue_id, bucket_start \
             ORDER BY bucket_start, issue_id",
        )
        .bind(bucket_ms)
        .bind(i64::from(bucket_seconds))
        .bind(since_ms)
        .fetch_all::<BucketCount>()
        .await
        .context("reading counts per issue and bucket")?;
    Ok(rows
        .into_iter()
        .map(|r| (r.issue_id.to_string(), r.bucket_start, r.count))
        .collect())
}

/// Unix milliseconds of an ISO 8601 instant `YYYY-MM-DDTHH:MM:SS[.fraction](Z|±HH:MM|±HHMM)`
/// (`T` or a space between date and time); `None` for anything else.
pub fn parse_timestamp_ms(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &text[19..];
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let scaled = format!("{:0<3}", &fraction[..digits.min(3)]);
        millis = scaled.parse::<i64>().ok()?;
        rest = &fraction[digits..];
    }
    let offset_minutes = match rest.as_bytes() {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), ..] => {
            let zone = &rest[1..];
            let (h, m) = match zone.len() {
                5 if zone.as_bytes()[2] == b':' => (zone.get(0..2)?, zone.get(3..5)?),
                4 => (zone.get(0..2)?, zone.get(2..4)?),
                _ => return None,
            };
            if !(h.bytes().chain(m.bytes())).all(|c| c.is_ascii_digit()) {
                return None;
            }
            let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
            if h > 23 || m > 59 {
                return None;
            }
            if *sign == b'-' {
                -(h * 60 + m)
            } else {
                h * 60 + m
            }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second - offset_minutes * 60;
    Some(secs * 1000 + millis)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `distinct_id` as text when it is a string or a number.
fn id_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn truncate_utf8(mut text: String, max_bytes: usize) -> String {
    if text.len() > max_bytes {
        let mut end = max_bytes;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn truncate_chars(text: String, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

/// Bytes of the LEB128 length prefix of RowBinary strings and arrays.
fn leb128_len(mut n: usize) -> usize {
    let mut len = 1;
    while n >= 0x80 {
        n >>= 7;
        len += 1;
    }
    len
}

fn string_len(s: &str) -> usize {
    leb128_len(s.len()) + s.len()
}

fn array_len(items: &[String]) -> usize {
    leb128_len(items.len()) + items.iter().map(|s| string_len(s)).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rastro_core::event::parse_event;
    use rastro_core::grouping::{Rules, group_event};

    fn chained_event() -> (ExceptionEvent, Grouping) {
        let event = parse_event(include_bytes!("../../../fixtures/events/js_chained.json"))
            .expect("fixture parses");
        let grouping = group_event(&event, &Rules::empty());
        (event, grouping)
    }

    #[test]
    fn valid_chained_event_becomes_an_ok_row() {
        let (event, grouping) = chained_event();
        let row = ok_event_row(&event, &grouping, 1_800_000_000_000, 7, 42);
        assert_eq!(
            row.uuid,
            Uuid::parse_str("0193a1b0-0000-4000-8000-000000000003").unwrap()
        );
        assert_eq!(row.status, STATUS_OK);
        assert_eq!(row.dead_reason, "");
        assert_eq!(
            row.timestamp,
            parse_timestamp_ms("2026-12-01T10:15:30.250Z").unwrap()
        );
        assert_eq!(row.distinct_id, "user-3");
        assert_eq!(row.issue_id, grouping.issue_id);
        assert_eq!(row.fingerprint, grouping.fingerprint);
        assert_eq!(row.fingerprint_source, "generated");
        assert_eq!(row.exception_types, ["Error", "RangeError"]);
        assert_eq!(
            row.exception_values,
            ["failed to render note 42", "Invalid array length"]
        );
        let list: Value = serde_json::from_str(&row.exception_list).unwrap();
        assert_eq!(list.as_array().unwrap().len(), 2);
        assert_eq!(list[1]["mechanism"]["parent_id"], 0);
        let properties: Value = serde_json::from_str(&row.properties).unwrap();
        assert!(properties.get("$exception_list").is_none());
        assert_eq!(row.raw, "");
        assert_eq!((row.kafka_partition, row.kafka_offset), (7, 42));
    }

    #[test]
    fn ok_row_without_uuid_or_timestamp_uses_the_offset_and_receipt_time() {
        let (mut event, grouping) = chained_event();
        event.uuid = None;
        event.timestamp = Some("yesterday".to_owned());
        let row = ok_event_row(&event, &grouping, 1_800_000_000_123, 3, 9);
        assert_eq!(row.uuid, offset_uuid(3, 9));
        assert_eq!(row.timestamp, 1_800_000_000_123);
    }

    #[test]
    fn dead_event_without_uuid_gets_the_uuid_of_its_offset() {
        let row = dead_event_row(b"{not json", DeadReason::InvalidJson, 1_000, 5, 77);
        assert_eq!(row.uuid, Uuid::new_v5(&OFFSET_NAMESPACE, b"5:77"));
        assert_eq!(row.uuid.get_version_num(), 5);
        assert_eq!(row.status, STATUS_DEAD);
        assert_eq!(row.dead_reason, "invalid_json");
        assert_eq!(row.raw, "{not json");
        assert_eq!(row.issue_id, Uuid::nil());
        assert_eq!(row.timestamp, 1_000);
        assert_eq!((row.kafka_partition, row.kafka_offset), (5, 77));

        let invalid_uuid = dead_event_row(
            br#"{"event":"$pageview","uuid":"nope","distinct_id":12}"#,
            DeadReason::InvalidSchema,
            1_000,
            5,
            78,
        );
        assert_eq!(invalid_uuid.uuid, offset_uuid(5, 78));
        assert_eq!(invalid_uuid.distinct_id, "12");
    }

    #[test]
    fn dead_event_keeps_a_valid_uuid() {
        let row = dead_event_row(
            br#"{"event":"$pageview","uuid":"0193a1b0-0000-4000-8000-0000000000aa","properties":{"distinct_id":"u"}}"#,
            DeadReason::InvalidSchema,
            1_000,
            0,
            1,
        );
        assert_eq!(
            row.uuid,
            Uuid::parse_str("0193a1b0-0000-4000-8000-0000000000aa").unwrap()
        );
        assert_eq!(row.distinct_id, "u");
    }

    #[test]
    fn dead_raw_is_truncated_to_64_kib_on_a_char_boundary() {
        let mut payload = vec![b'a'; MAX_RAW_BYTES - 1];
        payload.extend("é".repeat(10).as_bytes());
        let row = dead_event_row(&payload, DeadReason::Oversized, 0, 0, 0);
        assert_eq!(row.raw.len(), MAX_RAW_BYTES - 1);
        assert!(row.raw.bytes().all(|b| b == b'a'));

        let big = vec![b'x'; 2 * 1024 * 1024];
        let row = dead_event_row(&big, DeadReason::Oversized, 0, 0, 1);
        assert_eq!(row.raw.len(), MAX_RAW_BYTES);

        let invalid = dead_event_row(&[0xff, b'{'], DeadReason::InvalidJson, 0, 0, 2);
        assert_eq!(invalid.raw, "\u{fffd}{");
    }

    #[test]
    fn issue_row_prefers_issue_name_and_truncates() {
        let event = parse_event(include_bytes!("../../../fixtures/events/issue_name.json"))
            .expect("fixture parses");
        let grouping = group_event(&event, &Rules::empty());
        let row = issue_row(&event, &grouping, 5, 6);
        assert_eq!(row.name, "Ledger rejects negative balance");
        assert_eq!(row.description, "");
        assert_eq!((row.first_seen, row.version), (5, 6));

        let (mut event, grouping) = chained_event();
        event.properties.extra.insert(
            "$issue_description".to_owned(),
            Value::from("ñ".repeat(300)),
        );
        let row = issue_row(&event, &grouping, 0, 0);
        assert_eq!(row.name, "Error");
        assert_eq!(row.description.chars().count(), MAX_ISSUE_TEXT_CHARS);
    }

    #[test]
    fn alert_row_carries_the_spike() {
        let issue = Uuid::new_v4().to_string();
        let spike = Spike {
            issue_id: issue.clone(),
            bucket_start: 1_800_000_000,
            count: 90,
            baseline: 4.5,
        };
        let alert = Alert {
            issue_id: issue.clone(),
            bucket_start: 1_800_000_000,
            window_start: 1_800_000_300,
            status: AlertStatus::Suppressed,
        };
        let row = alert_row(&spike, &alert).unwrap();
        assert_eq!(row.issue_id.to_string(), issue);
        assert_eq!(
            (row.bucket_start, row.window_start, row.count),
            (1_800_000_000, 1_800_000_300, 90)
        );
        assert_eq!(row.status, "suppressed");
        let bad = Alert {
            issue_id: "not-a-uuid".to_owned(),
            ..alert
        };
        assert!(alert_row(&spike, &bad).is_err());
    }

    #[test]
    fn batches_over_the_caps_are_rejected() {
        let row = dead_event_row(b"x", DeadReason::InvalidJson, 0, 0, 0);
        assert_eq!(check_batch(&vec![row.clone(); MAX_BATCH_ROWS]), Ok(()));
        assert_eq!(
            check_batch(&vec![row.clone(); MAX_BATCH_ROWS + 1]),
            Err(BatchError::TooManyRows(MAX_BATCH_ROWS + 1))
        );

        let big = dead_event_row(&vec![b'x'; MAX_RAW_BYTES], DeadReason::Oversized, 0, 0, 0);
        let per_row = big.encoded_len();
        let fits = MAX_BATCH_BYTES / per_row;
        assert_eq!(check_batch(&vec![big.clone(); fits]), Ok(()));
        assert_eq!(
            check_batch(&vec![big; fits + 1]),
            Err(BatchError::TooManyBytes(per_row * (fits + 1)))
        );

        // One row is one block whatever its size.
        let mut huge = row;
        huge.exception_list = "z".repeat(MAX_BATCH_BYTES);
        assert_eq!(check_batch(std::slice::from_ref(&huge)), Ok(()));
        assert!(check_batch(&[huge.clone(), huge]).is_err());
    }

    #[test]
    fn encoded_len_counts_rowbinary_prefixes() {
        let mut row = dead_event_row(b"", DeadReason::InvalidJson, 0, 0, 0);
        // Fixed columns, `invalid_json`, six empty strings and two empty arrays.
        assert_eq!(row.encoded_len(), 51 + (1 + 12) + 6 + 2);
        row.raw = "y".repeat(200);
        assert_eq!(row.encoded_len(), 51 + 13 + 5 + (2 + 200) + 2);
    }

    #[test]
    fn resume_starts_after_the_max_offset() {
        let offsets = BTreeMap::from([(0, 41), (3, 0)]);
        assert_eq!(resume_offset(&offsets, 0), Some(42));
        assert_eq!(resume_offset(&offsets, 3), Some(1));
        assert_eq!(resume_offset(&offsets, 1), None);
    }

    #[test]
    fn parses_iso8601_instants() {
        assert_eq!(parse_timestamp_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_timestamp_ms("1970-01-01T00:00:00.5Z"), Some(500));
        assert_eq!(
            parse_timestamp_ms("2000-02-29T00:00:00.123456Z"),
            Some(951_782_400_123)
        );
        assert_eq!(
            parse_timestamp_ms("2000-02-29 02:00:00+02:00"),
            Some(951_782_400_000)
        );
        assert_eq!(
            parse_timestamp_ms("2000-02-28T19:00:00-0500"),
            Some(951_782_400_000)
        );
        assert_eq!(parse_timestamp_ms("2001-02-29T00:00:00Z"), None);
        assert_eq!(parse_timestamp_ms("2000-02-29T00:00:00"), None);
        assert_eq!(parse_timestamp_ms("2000-02-29T00:00:00.Z"), None);
        assert_eq!(parse_timestamp_ms("2000-13-01T00:00:00Z"), None);
    }

    /// Inserts one batch into a live ClickHouse and reads `max(kafka_offset)` back. Runs only when
    /// `RASTRO_TEST_CLICKHOUSE_URL` is set at build time (see `build.rs`); user and password
    /// default to `rastro`.
    #[tokio::test]
    #[cfg_attr(
        not(rastro_test_clickhouse),
        ignore = "set RASTRO_TEST_CLICKHOUSE_URL to run against ClickHouse"
    )]
    async fn inserts_a_batch_and_reads_the_max_offset_back() {
        let url = std::env::var("RASTRO_TEST_CLICKHOUSE_URL").expect("RASTRO_TEST_CLICKHOUSE_URL");
        let env = |key: &str| std::env::var(key).unwrap_or_else(|_| "rastro".to_owned());
        let client = client(
            &url,
            &env("RASTRO_TEST_CLICKHOUSE_USER"),
            &env("RASTRO_TEST_CLICKHOUSE_PASSWORD"),
        );
        for statement in include_str!("../../../deploy/clickhouse/schema.sql").split(';') {
            let sql: String = statement
                .lines()
                .filter(|line| !line.trim_start().starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n");
            if !sql.trim().is_empty() {
                client.query(&sql).execute().await.expect("schema applies");
            }
        }

        // A partition far above the 12 of the topic, unique per run, so other rows do not count.
        let partition = 1000 + (Uuid::new_v4().as_u128() % 60_000) as u16;
        let (event, grouping) = chained_event();
        let mut batch: Vec<EventRow> = (0..5)
            .map(|offset| {
                let mut row = ok_event_row(&event, &grouping, 0, partition, offset);
                row.uuid = Uuid::new_v4();
                row
            })
            .collect();
        batch.push(dead_event_row(
            b"{not json",
            DeadReason::InvalidJson,
            0,
            partition,
            5,
        ));
        insert_events(&client, &batch, None)
            .await
            .expect("batch inserts");

        let offsets = max_offsets(&client).await.expect("offsets read");
        assert_eq!(offsets.get(&partition), Some(&5));
        assert_eq!(resume_offset(&offsets, partition), Some(6));
        assert_eq!(
            partition_max_offset(&client, partition).await.unwrap(),
            Some(5)
        );
        assert_eq!(
            partition_max_offset(&client, partition + 1).await.unwrap(),
            None
        );
    }
}
