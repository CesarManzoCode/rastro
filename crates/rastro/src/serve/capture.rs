//! HTTP capture (contract §7.1, D18): `POST /i/v0/e/` with one event and `POST /batch/` with
//! `{"batch":[...]}`. The capture only checks the envelope (JSON, `event` equal to `$exception`),
//! gives a UUID v4 to events without `uuid` and publishes every event to Kafka keyed by
//! `distinct_id`; the rest of the validation is the consumer's (§7.3). The answer is 200
//! `{"status":1}` only after Kafka acknowledged every event of the body; 400 for a body that is
//! not JSON or an event that is not `$exception`; 413 for a body over 4 MiB; 503 when Kafka does
//! not acknowledge.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use rdkafka::ClientConfig;
use rdkafka::error::{KafkaError, RDKafkaErrorCode};
use rdkafka::producer::{FutureProducer, FutureRecord};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::counters::Recorder;

/// Largest accepted body: 4 MiB (§7.1).
pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
/// librdkafka `message.max.bytes` of the capture producer: the topic's `max.message.bytes`.
const PRODUCER_MAX_MESSAGE_BYTES: &str = "4194304";
/// librdkafka `message.timeout.ms` of the capture producer: how long a request waits for the ack
/// before it answers 503.
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// One event ready for Kafka.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// `distinct_id` of the event, the message key; `None` without one.
    pub key: Option<String>,
    /// The event as JSON, with its `uuid`.
    pub payload: Vec<u8>,
}

/// Why a body is refused before anything reaches Kafka.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyError {
    /// The body is not JSON.
    InvalidJson,
    /// `/batch/` without a `batch` list.
    MissingBatch,
    /// An event is not an object with `event` equal to `$exception`.
    NonException,
}

impl BodyError {
    fn message(self) -> &'static str {
        match self {
            BodyError::InvalidJson => "the body is not JSON",
            BodyError::MissingBatch => "the body has no batch list",
            BodyError::NonException => "an event is not $exception",
        }
    }
}

/// Why Kafka did not take the events of a body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProduceError {
    /// An event is larger than a Kafka message may be.
    TooLarge,
    /// Kafka did not acknowledge every event.
    Unavailable(String),
}

/// Where the capture publishes. The Kafka implementation is [`KafkaProducer`]; tests use one in
/// memory.
pub trait Producer: Send + Sync + 'static {
    /// Publishes every record and completes once all of them are acknowledged, or with the
    /// first failure.
    fn produce(
        &self,
        records: Vec<Record>,
    ) -> impl Future<Output = Result<(), ProduceError>> + Send;
}

/// The idempotent Kafka producer of the capture (§7.1).
pub struct KafkaProducer {
    producer: FutureProducer,
    topic: String,
}

impl KafkaProducer {
    /// A producer to `topic` with `enable.idempotence=true` and `acks=all`.
    pub fn new(brokers: &str, topic: &str) -> anyhow::Result<Self> {
        let producer = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("client.id", "rastro-capture")
            .set("enable.idempotence", "true")
            .set("acks", "all")
            .set("message.max.bytes", PRODUCER_MAX_MESSAGE_BYTES)
            .set(
                "message.timeout.ms",
                DELIVERY_TIMEOUT.as_millis().to_string(),
            )
            .create()
            .context("creating the Kafka producer of the capture")?;
        Ok(Self {
            producer,
            topic: topic.to_owned(),
        })
    }
}

fn produce_error(error: &KafkaError) -> ProduceError {
    match error.rdkafka_error_code() {
        Some(RDKafkaErrorCode::MessageSizeTooLarge) => ProduceError::TooLarge,
        _ => ProduceError::Unavailable(error.to_string()),
    }
}

impl Producer for KafkaProducer {
    fn produce(
        &self,
        records: Vec<Record>,
    ) -> impl Future<Output = Result<(), ProduceError>> + Send {
        // Every record is enqueued before the first ack is awaited, so librdkafka batches them.
        let mut deliveries = Vec::with_capacity(records.len());
        let mut enqueued = Ok(());
        for record in &records {
            let mut message =
                FutureRecord::<str, [u8]>::to(&self.topic).payload(record.payload.as_slice());
            if let Some(key) = &record.key {
                message = message.key(key.as_str());
            }
            match self.producer.send_result(message) {
                Ok(delivery) => deliveries.push(delivery),
                Err((error, _)) => {
                    enqueued = Err(produce_error(&error));
                    break;
                }
            }
        }
        async move {
            enqueued?;
            for delivery in deliveries {
                match delivery.await {
                    Ok(Ok(_)) => {}
                    Ok(Err((error, _))) => return Err(produce_error(&error)),
                    Err(_) => {
                        return Err(ProduceError::Unavailable(
                            "the delivery report was dropped".to_owned(),
                        ));
                    }
                }
            }
            Ok(())
        }
    }
}

/// The event of `POST /i/v0/e/`.
pub fn single_event(body: &[u8]) -> Result<Vec<Record>, BodyError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| BodyError::InvalidJson)?;
    Ok(vec![record(value)?])
}

/// The events of `POST /batch/`, in order. An empty list is valid and publishes nothing.
pub fn batch_events(body: &[u8]) -> Result<Vec<Record>, BodyError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| BodyError::InvalidJson)?;
    let Value::Object(mut envelope) = value else {
        return Err(BodyError::MissingBatch);
    };
    let Some(Value::Array(events)) = envelope.remove("batch") else {
        return Err(BodyError::MissingBatch);
    };
    events.into_iter().map(record).collect()
}

/// Checks that `value` is a `$exception` event, gives it a UUID v4 when it has none and encodes
/// it.
fn record(value: Value) -> Result<Record, BodyError> {
    let Value::Object(mut event) = value else {
        return Err(BodyError::NonException);
    };
    if event.get("event").and_then(Value::as_str) != Some("$exception") {
        return Err(BodyError::NonException);
    }
    if event.get("uuid").is_none_or(Value::is_null) {
        event.insert("uuid".to_owned(), Value::String(Uuid::new_v4().to_string()));
    }
    let key = distinct_id(&event);
    let payload = serde_json::to_vec(&event).map_err(|_| BodyError::InvalidJson)?;
    Ok(Record { key, payload })
}

/// `distinct_id` at the root or in `properties` (§3), as text.
pub(crate) fn distinct_id(event: &Map<String, Value>) -> Option<String> {
    let value = event
        .get("distinct_id")
        .filter(|v| !v.is_null())
        .or_else(|| {
            event
                .get("properties")
                .and_then(|p| p.get("distinct_id"))
                .filter(|v| !v.is_null())
        })?;
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(_) | Value::Bool(_) => Some(value.to_string()),
        _ => None,
    }
}

struct Capture<P> {
    producer: P,
    recorder: Arc<dyn Recorder>,
}

/// The router of the capture endpoints.
pub fn router<P: Producer>(producer: P, recorder: Arc<dyn Recorder>) -> Router {
    Router::new()
        .route("/i/v0/e/", post(capture_event::<P>))
        .route("/batch/", post(capture_batch::<P>))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(Arc::new(Capture { producer, recorder }))
}

// A body over the limit makes the `Bytes` extractor answer 413 before the handler runs.
async fn capture_event<P: Producer>(
    State(capture): State<Arc<Capture<P>>>,
    body: Bytes,
) -> Response {
    publish(&capture, single_event(&body)).await
}

async fn capture_batch<P: Producer>(
    State(capture): State<Arc<Capture<P>>>,
    body: Bytes,
) -> Response {
    publish(&capture, batch_events(&body)).await
}

async fn publish<P: Producer>(
    capture: &Capture<P>,
    records: Result<Vec<Record>, BodyError>,
) -> Response {
    let records = match records {
        Ok(records) => records,
        Err(error) => return failure(StatusCode::BAD_REQUEST, error.message()),
    };
    let count = records.len() as u64;
    match capture.producer.produce(records).await {
        Ok(()) => {
            capture.recorder.events_received(count);
            (StatusCode::OK, axum::Json(json!({"status": 1}))).into_response()
        }
        Err(ProduceError::TooLarge) => failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "an event is larger than a Kafka message",
        ),
        Err(ProduceError::Unavailable(error)) => {
            tracing::warn!(error, "kafka did not acknowledge a capture body");
            failure(StatusCode::SERVICE_UNAVAILABLE, "kafka did not acknowledge")
        }
    }
}

fn failure(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({"status": 0, "error": message}))).into_response()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;
    use crate::serve::counters::NoopRecorder;

    /// Keeps the records it is given, or fails every body.
    #[derive(Clone, Default)]
    struct MemoryProducer {
        records: Arc<Mutex<Vec<Record>>>,
        fail: bool,
    }

    impl Producer for MemoryProducer {
        fn produce(
            &self,
            records: Vec<Record>,
        ) -> impl Future<Output = Result<(), ProduceError>> + Send {
            let result = if self.fail {
                Err(ProduceError::Unavailable("down".to_owned()))
            } else {
                self.records.lock().unwrap().extend(records);
                Ok(())
            };
            std::future::ready(result)
        }
    }

    impl MemoryProducer {
        fn events(&self) -> Vec<(Option<String>, Value)> {
            self.records
                .lock()
                .unwrap()
                .iter()
                .map(|r| (r.key.clone(), serde_json::from_slice(&r.payload).unwrap()))
                .collect()
        }
    }

    /// Serves `router` on an ephemeral port, sends one HTTP/1.1 `POST` and returns the status
    /// code and the body of the answer.
    async fn post(router: Router, path: &str, body: &[u8]) -> (u16, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let stream = TcpStream::connect(addr).await.unwrap();
        let (mut reader, mut writer) = stream.into_split();
        let head = format!(
            "POST {path} HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        let body = body.to_vec();
        // The server may answer 413 before reading the whole body; a failed write is expected
        // then.
        let sender = tokio::spawn(async move {
            let _ = writer.write_all(head.as_bytes()).await;
            let _ = writer.write_all(&body).await;
            writer
        });
        // Read until the server closes; a reset after the answer keeps what was read.
        let mut answer = Vec::new();
        let mut chunk = [0u8; 8192];
        while let Ok(read @ 1..) = reader.read(&mut chunk).await {
            answer.extend_from_slice(&chunk[..read]);
        }
        drop(sender.await);
        let answer = String::from_utf8_lossy(&answer).into_owned();
        let status = answer
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or_else(|| panic!("no status line in {answer:?}"));
        let body = answer
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.to_owned())
            .unwrap_or_default();
        (status, body)
    }

    fn app(producer: &MemoryProducer) -> Router {
        router(producer.clone(), Arc::new(NoopRecorder))
    }

    const EVENT: &str = r#"{"event":"$exception","distinct_id":"user-1","properties":{"$exception_list":[{"type":"TypeError","value":"x"}]}}"#;

    #[tokio::test]
    async fn single_event_is_published_with_a_new_uuid() {
        let producer = MemoryProducer::default();
        let (status, body) = post(app(&producer), "/i/v0/e/", EVENT.as_bytes()).await;
        assert_eq!(status, 200);
        assert!(body.contains(r#"{"status":1}"#), "{body}");
        let events = producer.events();
        assert_eq!(events.len(), 1);
        let (key, event) = &events[0];
        assert_eq!(key.as_deref(), Some("user-1"));
        let uuid = event["uuid"].as_str().unwrap();
        assert_eq!(Uuid::parse_str(uuid).unwrap().get_version_num(), 4);
        assert_eq!(
            event["properties"]["$exception_list"][0]["type"],
            "TypeError"
        );
    }

    #[tokio::test]
    async fn batch_keeps_order_existing_uuids_and_properties_distinct_id() {
        let producer = MemoryProducer::default();
        let batch = format!(
            r#"{{"api_key":"k","batch":[{EVENT},{{"event":"$exception","uuid":"0190a6c4-7d1e-7c3a-8f00-000000000001","properties":{{"distinct_id":"user-2"}}}}]}}"#
        );
        let (status, _) = post(app(&producer), "/batch/", batch.as_bytes()).await;
        assert_eq!(status, 200);
        let events = producer.events();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].0.as_deref(), Some("user-1"));
        assert_eq!(events[1].0.as_deref(), Some("user-2"));
        assert_eq!(events[1].1["uuid"], "0190a6c4-7d1e-7c3a-8f00-000000000001");
    }

    #[tokio::test]
    async fn invalid_json_is_400_and_publishes_nothing() {
        let producer = MemoryProducer::default();
        for path in ["/i/v0/e/", "/batch/"] {
            let (status, _) = post(app(&producer), path, b"{not json").await;
            assert_eq!(status, 400, "{path}");
        }
        let (status, _) = post(app(&producer), "/batch/", EVENT.as_bytes()).await;
        assert_eq!(status, 400, "a batch body without a batch list");
        assert!(producer.events().is_empty());
    }

    #[tokio::test]
    async fn an_event_that_is_not_exception_is_400_for_the_whole_body() {
        let producer = MemoryProducer::default();
        let pageview = r#"{"event":"$pageview","distinct_id":"u"}"#;
        let (status, _) = post(app(&producer), "/i/v0/e/", pageview.as_bytes()).await;
        assert_eq!(status, 400);
        let batch = format!(r#"{{"batch":[{EVENT},{pageview}]}}"#);
        let (status, body) = post(app(&producer), "/batch/", batch.as_bytes()).await;
        assert_eq!(status, 400);
        assert!(body.contains("$exception"), "{body}");
        let (status, _) = post(app(&producer), "/batch/", br#"{"batch":[1]}"#).await;
        assert_eq!(status, 400);
        assert!(producer.events().is_empty());
    }

    #[tokio::test]
    async fn a_body_over_4_mib_is_413_and_one_at_the_limit_is_not() {
        let producer = MemoryProducer::default();
        let over = vec![b' '; MAX_BODY_BYTES + 1];
        let (status, _) = post(app(&producer), "/i/v0/e/", &over).await;
        assert_eq!(status, 413);
        let (status, _) = post(app(&producer), "/batch/", &over).await;
        assert_eq!(status, 413);

        // JSON padded with spaces to exactly 4 MiB.
        let mut at_limit = EVENT.as_bytes().to_vec();
        at_limit.resize(MAX_BODY_BYTES, b' ');
        let (status, _) = post(app(&producer), "/i/v0/e/", &at_limit).await;
        assert_eq!(status, 200);
        assert_eq!(producer.events().len(), 1);
    }

    #[tokio::test]
    async fn kafka_without_ack_is_503() {
        let producer = MemoryProducer {
            fail: true,
            ..MemoryProducer::default()
        };
        let (status, _) = post(app(&producer), "/i/v0/e/", EVENT.as_bytes()).await;
        assert_eq!(status, 503);
    }

    #[test]
    fn body_validation_without_http() {
        assert_eq!(single_event(b"[]"), Err(BodyError::NonException));
        assert_eq!(single_event(b""), Err(BodyError::InvalidJson));
        assert_eq!(
            batch_events(br#"{"batch":{}}"#),
            Err(BodyError::MissingBatch)
        );
        assert_eq!(batch_events(br#"{"batch":[]}"#), Ok(Vec::new()));
        let records = single_event(br#"{"event":"$exception","distinct_id":42}"#).unwrap();
        assert_eq!(records[0].key.as_deref(), Some("42"));
        let records = single_event(br#"{"event":"$exception"}"#).unwrap();
        assert_eq!(records[0].key, None);
    }
}
