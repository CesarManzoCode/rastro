//! Load generator (contract §7.7): `rastro loadgen` produces events to Kafka from a file (each
//! line once, in order, as fast as the producer takes them) or from a corpus cycled at a fixed
//! rate for a fixed duration, and writes a JSON report.
//!
//! Every line that is a JSON object is stamped with `$rastro_run_id`, `$rastro_seq` (the index
//! of the line in the run, 0..N−1) and `$rastro_sent_at` (Unix ms when it is handed to the
//! producer). With `--corpus` each event also gets a new `uuid`; with `--file` it keeps its own
//! or gets one when it has none. A line that is not a JSON object is sent unchanged (it still
//! takes its `$rastro_seq` number). Objects are keyed by `distinct_id`, like the HTTP capture.
//!
//! The rate is paced by 10 ms ticks: tick `k` starts at `k × 10 ms` and hands over the events
//! due by the end of that tick. The sender never waits for an acknowledgement before the next
//! event; acknowledgements and failures are counted by the producer's delivery callback, and the
//! run ends with a flush that waits for every outstanding delivery (`message.timeout.ms=0` makes
//! librdkafka retry without a local deadline).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use rdkafka::ClientConfig;
use rdkafka::client::ClientContext;
use rdkafka::error::RDKafkaErrorCode;
use rdkafka::producer::{BaseRecord, DeliveryResult, Producer, ProducerContext, ThreadedProducer};
use rdkafka::util::Timeout;
use serde_json::{Map, Value, json};
use uuid::Uuid;

/// Pacing tick of `--corpus` runs.
pub const TICK: Duration = Duration::from_millis(10);
/// Ticks per second.
const TICKS_PER_SECOND: u64 = 1000 / TICK.as_millis() as u64;
/// librdkafka `message.max.bytes`: the topic's `max.message.bytes` (§7.1).
const PRODUCER_MAX_MESSAGE_BYTES: &str = "4194304";
/// How long the sender backs off when librdkafka's local queue is full.
const QUEUE_FULL_BACKOFF: Duration = Duration::from_millis(1);

/// Where the events come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `--file`: every line once, in order, unpaced; events keep their `uuid`.
    File,
    /// `--corpus`: the lines in a cycle at `rate` events/s for `duration_s` seconds; every
    /// event gets a new `uuid`.
    Corpus { rate: u64, duration_s: u64 },
}

/// A source line, parsed once.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// A JSON object: stamped before it is sent.
    Object(Map<String, Value>),
    /// Anything else: sent byte for byte.
    Raw(Vec<u8>),
}

impl Line {
    /// Classifies one line (without its line terminator).
    pub fn parse(bytes: &[u8]) -> Line {
        match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Object(object)) => Line::Object(object),
            _ => Line::Raw(bytes.to_vec()),
        }
    }
}

/// The measurement properties of one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp<'a> {
    pub run_id: &'a str,
    pub seq: u64,
    pub sent_at_ms: i64,
}

/// One Kafka message ready to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// `distinct_id` of the event; `None` for raw lines and events without one.
    pub key: Option<String>,
    pub payload: Vec<u8>,
}

/// Builds the message of `line`. Objects get the three `$rastro_*` properties (a missing or
/// null `properties` becomes an object; a `properties` that is not an object is left as it came,
/// since replacing it would change what the consumer validates) and a `uuid`: `uuid` when
/// `replace_uuid` is set or the event has none, otherwise their own. Raw lines are unchanged.
pub fn stamp(line: &Line, stamp: Stamp<'_>, uuid: Uuid, replace_uuid: bool) -> Message {
    let mut event = match line {
        Line::Object(source) => source.clone(),
        Line::Raw(bytes) => {
            return Message {
                key: None,
                payload: bytes.clone(),
            };
        }
    };
    if replace_uuid || event.get("uuid").is_none_or(Value::is_null) {
        event.insert("uuid".to_owned(), Value::String(uuid.to_string()));
    }
    if event.get("properties").is_none_or(Value::is_null) {
        event.insert("properties".to_owned(), Value::Object(Map::new()));
    }
    if let Some(Value::Object(properties)) = event.get_mut("properties") {
        properties.insert("$rastro_run_id".to_owned(), Value::from(stamp.run_id));
        properties.insert("$rastro_seq".to_owned(), Value::from(stamp.seq));
        properties.insert("$rastro_sent_at".to_owned(), Value::from(stamp.sent_at_ms));
    }
    let key = crate::serve::capture::distinct_id(&event);
    let payload = serde_json::to_vec(&Value::Object(event)).expect("a JSON map serializes");
    Message { key, payload }
}

/// Send calendar of a `--corpus` run: `rate` events/s for `duration_s` seconds in 10 ms ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    rate: u64,
    duration_s: u64,
}

impl Schedule {
    pub fn new(rate: u64, duration_s: u64) -> Self {
        Schedule { rate, duration_s }
    }

    /// Events of the whole run.
    pub fn total(&self) -> u64 {
        self.rate.saturating_mul(self.duration_s)
    }

    /// Ticks of the whole run.
    pub fn ticks(&self) -> u64 {
        self.duration_s.saturating_mul(TICKS_PER_SECOND)
    }

    /// Events due once `ticks` ticks have elapsed: `⌊rate × ticks / 100⌋`, capped at the total.
    /// Rounding down spreads a rate that is not a multiple of 100 evenly over the ticks.
    pub fn due_after(&self, ticks: u64) -> u64 {
        let due = u128::from(self.rate) * u128::from(ticks) / u128::from(TICKS_PER_SECOND);
        u64::try_from(due).unwrap_or(u64::MAX).min(self.total())
    }

    /// Events handed over during tick `tick` (0-based).
    pub fn quota(&self, tick: u64) -> u64 {
        self.due_after(tick + 1) - self.due_after(tick)
    }

    /// Start of tick `tick` relative to the start of the run.
    pub fn tick_start(tick: u64) -> Duration {
        TICK * u32::try_from(tick).unwrap_or(u32::MAX)
    }
}

/// Delivery outcomes counted by the producer's delivery callback.
#[derive(Debug, Default)]
struct Deliveries {
    acked: AtomicU64,
    failed: AtomicU64,
}

#[derive(Clone)]
struct DeliveryContext(Arc<Deliveries>);

impl ClientContext for DeliveryContext {}

impl ProducerContext for DeliveryContext {
    type DeliveryOpaque = ();

    fn delivery(&self, result: &DeliveryResult<'_>, _: ()) {
        let counter = match result {
            Ok(_) => &self.0.acked,
            Err(_) => &self.0.failed,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// What a run produced: the §7.7 report.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub run_id: String,
    pub acked: u64,
    pub failed: u64,
    /// Requested rate with `--corpus`; achieved events/s with `--file`.
    pub rate: f64,
    /// Requested duration with `--corpus`; seconds from the first to the last hand-over with
    /// `--file`.
    pub duration_s: f64,
    pub first_sent_ms: Option<i64>,
    pub last_sent_ms: Option<i64>,
}

impl Report {
    pub fn to_json(&self) -> Value {
        json!({
            "run_id": self.run_id,
            "acked": self.acked,
            "failed": self.failed,
            "rate": self.rate,
            "duration_s": self.duration_s,
            "first_sent_ms": self.first_sent_ms,
            "last_sent_ms": self.last_sent_ms,
        })
    }
}

/// Settings of one `rastro loadgen` run.
#[derive(Debug, Clone)]
pub struct Options<'a> {
    pub brokers: &'a str,
    pub topic: &'a str,
    pub run_id: &'a str,
    pub source: &'a Path,
    pub mode: Mode,
}

/// Reads the source, produces every event and waits for every delivery.
pub fn run(options: &Options<'_>) -> anyhow::Result<Report> {
    let lines = read_lines(options.source)?;
    if lines.is_empty() {
        bail!("{} has no lines to send", options.source.display());
    }
    let deliveries = Arc::new(Deliveries::default());
    let producer: ThreadedProducer<DeliveryContext> = ClientConfig::new()
        .set("bootstrap.servers", options.brokers)
        .set("client.id", "rastro-loadgen")
        .set("enable.idempotence", "true")
        .set("acks", "all")
        .set("compression.type", "lz4")
        .set("message.timeout.ms", "0")
        .set("message.max.bytes", PRODUCER_MAX_MESSAGE_BYTES)
        .create_with_context(DeliveryContext(Arc::clone(&deliveries)))
        .context("creating the Kafka producer of the load generator")?;
    let mut sender = Sender {
        producer: &producer,
        topic: options.topic,
        run_id: options.run_id,
        lines: &lines,
        replace_uuid: matches!(options.mode, Mode::Corpus { .. }),
        sent: 0,
        first_sent_ms: None,
        last_sent_ms: None,
    };
    let started = Instant::now();
    match options.mode {
        Mode::File => {
            for _ in 0..lines.len() {
                sender.send_next()?;
            }
        }
        Mode::Corpus { rate, duration_s } => {
            let schedule = Schedule::new(rate, duration_s);
            for tick in 0..schedule.ticks() {
                let start = started + Schedule::tick_start(tick);
                let now = Instant::now();
                if start > now {
                    std::thread::sleep(start - now);
                }
                for _ in 0..schedule.quota(tick) {
                    sender.send_next()?;
                }
            }
        }
    }
    let (sent, first_sent_ms, last_sent_ms) =
        (sender.sent, sender.first_sent_ms, sender.last_sent_ms);
    producer
        .flush(Timeout::Never)
        .context("flushing the Kafka producer")?;
    let (rate, duration_s) = match options.mode {
        Mode::Corpus { rate, duration_s } => (rate as f64, duration_s as f64),
        Mode::File => {
            let span = match (first_sent_ms, last_sent_ms) {
                (Some(first), Some(last)) => (last - first) as f64 / 1000.0,
                _ => 0.0,
            };
            let rate = if span > 0.0 {
                sent as f64 / span
            } else {
                sent as f64
            };
            (rate, span)
        }
    };
    Ok(Report {
        run_id: options.run_id.to_owned(),
        acked: deliveries.acked.load(Ordering::Relaxed),
        failed: deliveries.failed.load(Ordering::Relaxed),
        rate,
        duration_s,
        first_sent_ms,
        last_sent_ms,
    })
}

struct Sender<'a> {
    producer: &'a ThreadedProducer<DeliveryContext>,
    topic: &'a str,
    run_id: &'a str,
    lines: &'a [Line],
    replace_uuid: bool,
    sent: u64,
    first_sent_ms: Option<i64>,
    last_sent_ms: Option<i64>,
}

impl Sender<'_> {
    /// Hands the next event (line `sent mod lines`) to the producer, backing off while the local
    /// queue is full. `$rastro_sent_at` is the time of the hand-over that succeeds.
    fn send_next(&mut self) -> anyhow::Result<()> {
        let seq = self.sent;
        let line = &self.lines[(seq % self.lines.len() as u64) as usize];
        let uuid = Uuid::new_v4();
        loop {
            let sent_at_ms = unix_ms();
            let message = stamp(
                line,
                Stamp {
                    run_id: self.run_id,
                    seq,
                    sent_at_ms,
                },
                uuid,
                self.replace_uuid,
            );
            let mut record = BaseRecord::to(self.topic).payload(message.payload.as_slice());
            if let Some(key) = &message.key {
                record = record.key(key.as_str());
            }
            match self.producer.send(record) {
                Ok(()) => {
                    self.first_sent_ms.get_or_insert(sent_at_ms);
                    self.last_sent_ms = Some(sent_at_ms);
                    self.sent += 1;
                    return Ok(());
                }
                Err((error, _))
                    if error.rdkafka_error_code() == Some(RDKafkaErrorCode::QueueFull) =>
                {
                    std::thread::sleep(QUEUE_FULL_BACKOFF);
                }
                Err((error, _)) => {
                    return Err(error).with_context(|| format!("producing event {seq}"));
                }
            }
        }
    }
}

/// The lines of `path` without their terminators; empty lines are skipped.
fn read_lines(path: &Path) -> anyhow::Result<Vec<Line>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(bytes
        .split(|&b| b == b'\n')
        .map(crate::trim_line_end)
        .filter(|line| !line.is_empty())
        .map(Line::parse)
        .collect())
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: &str = "0193a1b0-0000-4000-8000-000000000001";

    fn event(uuid: Option<&str>) -> Line {
        let mut value = json!({
            "event": "$exception",
            "distinct_id": "user-1",
            "properties": {"$exception_list": [{"type": "Error", "value": "x"}]},
        });
        if let Some(uuid) = uuid {
            value["uuid"] = Value::from(uuid);
        }
        Line::parse(value.to_string().as_bytes())
    }

    fn stamped(line: &Line, seq: u64, uuid: Uuid, replace: bool) -> (Option<String>, Value) {
        let message = stamp(
            line,
            Stamp {
                run_id: "run-7",
                seq,
                sent_at_ms: 1_800_000_000_000 + seq as i64,
            },
            uuid,
            replace,
        );
        (
            message.key,
            serde_json::from_slice(&message.payload).unwrap(),
        )
    }

    #[test]
    fn corpus_events_get_a_new_uuid_and_the_run_properties() {
        let line = event(Some(ORIGINAL));
        let mut uuids = std::collections::HashSet::new();
        for seq in 0..5 {
            let fresh = Uuid::new_v4();
            let (key, value) = stamped(&line, seq, fresh, true);
            assert_eq!(key.as_deref(), Some("user-1"));
            assert_eq!(value["uuid"], fresh.to_string());
            assert_ne!(value["uuid"], ORIGINAL);
            uuids.insert(value["uuid"].as_str().unwrap().to_owned());
            let properties = &value["properties"];
            assert_eq!(properties["$rastro_run_id"], "run-7");
            assert_eq!(properties["$rastro_seq"], seq);
            assert_eq!(
                properties["$rastro_sent_at"],
                1_800_000_000_000 + seq as i64
            );
            assert_eq!(properties["$exception_list"][0]["type"], "Error");
        }
        assert_eq!(uuids.len(), 5);
    }

    #[test]
    fn file_events_keep_their_uuid_or_get_one() {
        let fresh = Uuid::new_v4();
        let (_, kept) = stamped(&event(Some(ORIGINAL)), 0, fresh, false);
        assert_eq!(kept["uuid"], ORIGINAL);
        let (_, given) = stamped(&event(None), 1, fresh, false);
        assert_eq!(given["uuid"], fresh.to_string());
        assert_eq!(given["properties"]["$rastro_seq"], 1);
    }

    #[test]
    fn events_without_properties_get_an_object() {
        let line = Line::parse(br#"{"event":"$exception"}"#);
        let (key, value) = stamped(&line, 3, Uuid::new_v4(), true);
        assert_eq!(key, None);
        assert_eq!(value["properties"]["$rastro_seq"], 3);
        assert_eq!(value["properties"]["$rastro_run_id"], "run-7");
    }

    #[test]
    fn lines_that_are_not_objects_are_sent_unchanged() {
        for raw in [&b"{not json"[..], b"[1,2]", b"\"text\"", b"42"] {
            let line = Line::parse(raw);
            assert_eq!(line, Line::Raw(raw.to_vec()));
            let message = stamp(
                &line,
                Stamp {
                    run_id: "run-7",
                    seq: 9,
                    sent_at_ms: 1,
                },
                Uuid::new_v4(),
                true,
            );
            assert_eq!(message.payload, raw);
            assert_eq!(message.key, None);
        }
    }

    #[test]
    fn the_schedule_sends_the_rate_in_10_ms_ticks() {
        let schedule = Schedule::new(20_000, 300);
        assert_eq!(schedule.total(), 6_000_000);
        assert_eq!(schedule.ticks(), 30_000);
        assert!((0..schedule.ticks()).all(|tick| schedule.quota(tick) == 200));
        let sum: u64 = (0..schedule.ticks()).map(|tick| schedule.quota(tick)).sum();
        assert_eq!(sum, schedule.total());
        assert_eq!(Schedule::tick_start(0), Duration::ZERO);
        assert_eq!(Schedule::tick_start(250), Duration::from_millis(2500));
    }

    #[test]
    fn rates_below_one_event_per_tick_spread_evenly() {
        let schedule = Schedule::new(150, 2);
        let quotas: Vec<u64> = (0..schedule.ticks()).map(|t| schedule.quota(t)).collect();
        assert_eq!(quotas.iter().sum::<u64>(), 300);
        assert!(quotas.iter().all(|&q| q <= 2));
        // Every second the cumulative count is exactly the rate.
        assert_eq!(schedule.due_after(100), 150);
        assert_eq!(schedule.due_after(200), 300);
        assert_eq!(schedule.due_after(10_000), 300);
        let slow = Schedule::new(7, 1);
        let quotas: Vec<u64> = (0..slow.ticks()).map(|t| slow.quota(t)).collect();
        assert_eq!(quotas.iter().sum::<u64>(), 7);
        assert!(quotas.iter().all(|&q| q <= 1));
    }

    #[test]
    fn source_lines_skip_empty_ones() {
        let dir = std::env::temp_dir().join(format!("rastro-loadgen-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        std::fs::write(&path, b"{\"a\":1}\r\n\nnot json\n").unwrap();
        let lines = read_lines(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(lines.len(), 2);
        assert!(matches!(lines[0], Line::Object(_)));
        assert_eq!(lines[1], Line::Raw(b"not json".to_vec()));
    }
}
