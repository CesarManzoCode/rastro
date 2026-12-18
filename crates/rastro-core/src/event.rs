//! Typed model of the PostHog-compatible `$exception` event and its validation.
//!
//! Fields the model does not name are kept in `extra` maps so an event can be re-emitted
//! without losing anything it carried (for example the `$rastro_*` measurement properties).

use serde::de::{Deserializer, Error as _};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

/// Largest accepted payload; anything bigger is dead with reason `oversized`.
pub const MAX_EVENT_BYTES: usize = 1024 * 1024;

/// The only accepted value of the envelope's `event` field.
pub const EXCEPTION_EVENT: &str = "$exception";

const R8_MAP_ID_PREFIX: &str = "r8-map-id-";

/// Reason an event goes to the dead letter queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeadReason {
    InvalidJson,
    InvalidSchema,
    Oversized,
    CorruptSymbolSet,
}

impl DeadReason {
    pub fn as_str(self) -> &'static str {
        match self {
            DeadReason::InvalidJson => "invalid_json",
            DeadReason::InvalidSchema => "invalid_schema",
            DeadReason::Oversized => "oversized",
            DeadReason::CorruptSymbolSet => "corrupt_symbol_set",
        }
    }
}

/// Why a payload could not become an [`ExceptionEvent`].
#[derive(Debug, thiserror::Error)]
pub enum InvalidEvent {
    #[error("payload of {size} bytes exceeds the {MAX_EVENT_BYTES} byte limit")]
    Oversized { size: usize },
    #[error("payload is not JSON: {0}")]
    InvalidJson(#[source] serde_json::Error),
    #[error("payload does not match the $exception schema: {0}")]
    InvalidSchema(String),
}

impl InvalidEvent {
    pub fn reason(&self) -> DeadReason {
        match self {
            InvalidEvent::Oversized { .. } => DeadReason::Oversized,
            InvalidEvent::InvalidJson(_) => DeadReason::InvalidJson,
            InvalidEvent::InvalidSchema(_) => DeadReason::InvalidSchema,
        }
    }
}

/// Parses and validates one payload.
///
/// Dead when it is bigger than [`MAX_EVENT_BYTES`], is not JSON, is not an object whose `event`
/// is `$exception`, lacks a non-empty `properties.$exception_list`, has an exception without
/// `type`, or has a field of the documented shape with the wrong JSON type.
pub fn parse_event(payload: &[u8]) -> Result<ExceptionEvent, InvalidEvent> {
    if payload.len() > MAX_EVENT_BYTES {
        return Err(InvalidEvent::Oversized {
            size: payload.len(),
        });
    }
    let value: Value = serde_json::from_slice(payload).map_err(InvalidEvent::InvalidJson)?;
    let Value::Object(root) = &value else {
        return Err(schema("the event is not a JSON object"));
    };
    match root.get("event") {
        Some(Value::String(name)) if name == EXCEPTION_EVENT => {}
        Some(other) => return Err(schema(format!("`event` is {other}, not \"$exception\""))),
        None => return Err(schema("missing field `event`")),
    }
    let event: ExceptionEvent = serde_json::from_value(value).map_err(|e| schema(e.to_string()))?;
    if event.properties.exception_list.is_empty() {
        return Err(schema("`$exception_list` is empty"));
    }
    Ok(event)
}

fn schema(detail: impl Into<String>) -> InvalidEvent {
    InvalidEvent::InvalidSchema(detail.into())
}

/// The event envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExceptionEvent {
    pub event: String,
    #[serde(
        default,
        deserialize_with = "string_or_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub distinct_id: Option<String>,
    pub properties: Properties,
    /// ISO 8601 timestamp as sent by the client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<Uuid>,
    /// Other envelope fields, including the ignored `api_key` and `token`.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ExceptionEvent {
    /// `distinct_id` from the root, or else from `properties`.
    pub fn distinct_id(&self) -> Option<&str> {
        self.distinct_id
            .as_deref()
            .or(self.properties.distinct_id.as_deref())
    }

    /// The client fingerprint with lists joined by `:`; `None` when absent or empty.
    pub fn client_fingerprint(&self) -> Option<String> {
        self.properties
            .fingerprint
            .as_ref()
            .map(ClientFingerprint::joined)
            .filter(|f| !f.is_empty())
    }

    /// `$exception_handled`: `mechanism.handled` of the first exception.
    pub fn exception_handled(&self) -> Option<bool> {
        self.properties
            .exception_list
            .first()
            .and_then(|e| e.mechanism.as_ref())
            .and_then(|m| m.handled)
    }
}

/// The event `properties`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Properties {
    /// Exception chain in the order received.
    #[serde(rename = "$exception_list")]
    pub exception_list: Vec<Exception>,
    #[serde(
        rename = "$exception_fingerprint",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub fingerprint: Option<ClientFingerprint>,
    #[serde(
        rename = "$exception_level",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub level: Option<String>,
    #[serde(
        default,
        deserialize_with = "string_or_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub distinct_id: Option<String>,
    /// Other properties, kept uninterpreted (`$issue_name`, `$rastro_run_id`, ...).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `$exception_fingerprint`: a string, or a list of strings joined with `:`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ClientFingerprint {
    Single(String),
    Parts(Vec<String>),
}

impl ClientFingerprint {
    pub fn joined(&self) -> String {
        match self {
            ClientFingerprint::Single(s) => s.clone(),
            ClientFingerprint::Parts(parts) => parts.join(":"),
        }
    }
}

/// One exception of `$exception_list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Exception {
    #[serde(rename = "type")]
    pub exception_type: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mechanism: Option<Mechanism>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// Integer or string, as the SDK sends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stacktrace: Option<Stacktrace>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mechanism {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthetic: Option<bool>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub mechanism_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exception_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A stack trace; frames go from outermost to innermost (the last one threw).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Stacktrace {
    Raw { frames: Vec<RawFrame> },
    Resolved { frames: Vec<ResolvedFrame> },
}

/// A frame as the SDK sent it, selected by its `platform`.
#[derive(Debug, Clone, PartialEq)]
pub enum RawFrame {
    JavaScript(JsFrame),
    Java(JavaFrame),
    Custom(CustomFrame),
    /// Any other platform (or none): kept as received, `platform` included.
    Unknown(Map<String, Value>),
}

impl RawFrame {
    /// The frame's `platform`, if it has one.
    pub fn platform(&self) -> Option<&str> {
        match self {
            RawFrame::JavaScript(f) => Some(f.platform.as_str()),
            RawFrame::Java(_) => Some("java"),
            RawFrame::Custom(_) => Some("custom"),
            RawFrame::Unknown(fields) => fields.get("platform").and_then(Value::as_str),
        }
    }
}

impl<'de> Deserialize<'de> for RawFrame {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut fields = Map::<String, Value>::deserialize(deserializer)?;
        let platform = fields.get("platform").and_then(Value::as_str);
        let frame = match platform {
            Some(p) if JsPlatform::from_name(p).is_some() => {
                serde_json::from_value(Value::Object(fields)).map(RawFrame::JavaScript)
            }
            Some("java") => {
                fields.remove("platform");
                serde_json::from_value(Value::Object(fields)).map(RawFrame::Java)
            }
            Some("custom") => {
                fields.remove("platform");
                serde_json::from_value(Value::Object(fields)).map(RawFrame::Custom)
            }
            _ => return Ok(RawFrame::Unknown(fields)),
        };
        frame.map_err(D::Error::custom)
    }
}

impl Serialize for RawFrame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Tagged<'a, T> {
            platform: &'static str,
            #[serde(flatten)]
            frame: &'a T,
        }
        match self {
            RawFrame::JavaScript(f) => f.serialize(serializer),
            RawFrame::Java(frame) => Tagged {
                platform: "java",
                frame,
            }
            .serialize(serializer),
            RawFrame::Custom(frame) => Tagged {
                platform: "custom",
                frame,
            }
            .serialize(serializer),
            RawFrame::Unknown(fields) => fields.serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JsPlatform {
    #[serde(rename = "web:javascript")]
    Web,
    #[serde(rename = "node:javascript")]
    Node,
    #[serde(rename = "javascript")]
    Plain,
}

impl JsPlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            JsPlatform::Web => "web:javascript",
            JsPlatform::Node => "node:javascript",
            JsPlatform::Plain => "javascript",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [JsPlatform::Web, JsPlatform::Node, JsPlatform::Plain]
            .into_iter()
            .find(|p| p.as_str() == name)
    }
}

/// A JavaScript frame. `lineno` and `colno` are 1-based; columns count UTF-16 code units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsFrame {
    pub platform: JsPlatform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineno: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colno: Option<u32>,
    #[serde(default, alias = "chunkId", skip_serializing_if = "Option::is_none")]
    pub chunk_id: Option<String>,
    #[serde(default = "default_true")]
    pub in_app: bool,
    #[serde(default)]
    pub synthetic: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A JVM frame; `module` is the (possibly obfuscated) class and `function` the method.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JavaFrame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineno: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_id: Option<String>,
    #[serde(default)]
    pub method_synthetic: bool,
    #[serde(default = "default_true")]
    pub in_app: bool,
    #[serde(default)]
    pub synthetic: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl JavaFrame {
    /// The explicit `map_id`, or else the hex of a `filename` of the form `r8-map-id-<hex>`.
    pub fn effective_map_id(&self) -> Option<&str> {
        self.map_id
            .as_deref()
            .or_else(|| self.filename.as_deref().and_then(map_id_from_filename))
    }
}

/// Extracts `<hex>` from the `r8-map-id-<hex>` source file name that R8 writes.
pub fn map_id_from_filename(filename: &str) -> Option<&str> {
    let hex = filename.strip_prefix(R8_MAP_ID_PREFIX)?;
    (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

/// A `custom` frame: passes through without symbolication.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomFrame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineno: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colno: Option<u32>,
    #[serde(default = "default_true")]
    pub in_app: bool,
    #[serde(default)]
    pub synthetic: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Language of a resolved frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameLang {
    JavaScript,
    Java,
    Unknown,
}

/// A resolved frame, the output shape of symbolication. Every key is always emitted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedFrame {
    /// Index of the raw frame this one comes from; inline expansions repeat it.
    pub raw_index: usize,
    pub lang: FrameLang,
    pub resolved: bool,
    pub resolve_failure: Option<String>,
    pub in_app: bool,
    pub mangled_name: String,
    pub resolved_name: Option<String>,
    pub source: Option<String>,
    pub line: Option<u32>,
    /// 1-based for JavaScript, null for Java.
    pub column: Option<u32>,
    pub module: Option<String>,
    pub context_line: Option<String>,
    pub synthetic: bool,
}

fn default_true() -> bool {
    true
}

/// Accepts a string or a number (PostHog accepts both for `distinct_id`).
fn string_or_number<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    match Option::<Value>::deserialize(deserializer)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(Value::Number(n)) => Ok(Some(n.to_string())),
        Some(other) => Err(D::Error::custom(format!(
            "distinct_id must be a string or a number, got {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> ExceptionEvent {
        parse_event(text.as_bytes()).expect("fixture should be valid")
    }

    fn raw_frames(exception: &Exception) -> &[RawFrame] {
        match &exception.stacktrace {
            Some(Stacktrace::Raw { frames }) => frames,
            other => panic!("expected a raw stacktrace, got {other:?}"),
        }
    }

    fn js(frame: &RawFrame) -> &JsFrame {
        match frame {
            RawFrame::JavaScript(f) => f,
            other => panic!("expected a JavaScript frame, got {other:?}"),
        }
    }

    fn java(frame: &RawFrame) -> &JavaFrame {
        match frame {
            RawFrame::Java(f) => f,
            other => panic!("expected a Java frame, got {other:?}"),
        }
    }

    fn uuid(event: &ExceptionEvent) -> String {
        event.uuid.expect("fixture has a uuid").to_string()
    }

    #[test]
    fn js_simple() {
        let e = parse(include_str!("../../../fixtures/events/js_simple.json"));
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-000000000001");
        assert_eq!(e.distinct_id(), Some("user-1"));
        let list = &e.properties.exception_list;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].exception_type, "TypeError");
        assert_eq!(
            list[0].value,
            "Cannot read properties of undefined (reading 'id')"
        );
        assert_eq!(e.exception_handled(), Some(false));
        let frames = raw_frames(&list[0]);
        assert_eq!(frames.len(), 2);
        let last = js(&frames[1]);
        assert_eq!(last.platform, JsPlatform::Web);
        assert_eq!(
            last.filename.as_deref(),
            Some("https://shop.example/assets/main-3f2a9c1d.js")
        );
        assert_eq!(last.function.as_deref(), Some("t"));
        assert_eq!((last.lineno, last.colno), (Some(1), Some(1834)));
        assert_eq!(
            last.chunk_id.as_deref(),
            Some("5c2e4f9a-7b1d-4e3a-9c0f-1a2b3c4d5e6f")
        );
        assert!(last.in_app);
        assert!(!last.synthetic);
        assert_eq!(e.client_fingerprint(), None);
    }

    #[test]
    fn js_without_chunk_id() {
        let e = parse(include_str!("../../../fixtures/events/js_no_chunk_id.json"));
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-000000000002");
        let frames = raw_frames(&e.properties.exception_list[0]);
        let f = js(&frames[0]);
        assert_eq!(f.platform, JsPlatform::Plain);
        assert_eq!(f.chunk_id, None);
        assert!(!js(&frames[1]).in_app);
    }

    #[test]
    fn js_chained() {
        let e = parse(include_str!("../../../fixtures/events/js_chained.json"));
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-000000000003");
        let list = &e.properties.exception_list;
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].exception_type, "Error");
        assert_eq!(list[1].exception_type, "RangeError");
        let m0 = list[0].mechanism.as_ref().unwrap();
        let m1 = list[1].mechanism.as_ref().unwrap();
        assert_eq!((m0.exception_id, m0.parent_id), (Some(0), None));
        assert_eq!((m1.exception_id, m1.parent_id), (Some(1), Some(0)));
        assert_eq!(m1.source.as_deref(), Some("cause"));
        assert_eq!(e.exception_handled(), Some(true));
        // `chunkId` is accepted as an alias of `chunk_id`.
        let f = js(&raw_frames(&list[1])[0]);
        assert_eq!(
            f.chunk_id.as_deref(),
            Some("8d1e0b7c-2f3a-4b5c-8d6e-7f8091a2b3c4")
        );
    }

    #[test]
    fn java_with_map_id() {
        let e = parse(include_str!("../../../fixtures/events/java_map_id.json"));
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-000000000004");
        let list = &e.properties.exception_list;
        assert_eq!(list[0].exception_type, "java.lang.IllegalStateException");
        let frames = raw_frames(&list[0]);
        assert_eq!(frames.len(), 2);
        let f = java(&frames[1]);
        assert_eq!(f.module.as_deref(), Some("a.b"));
        assert_eq!(f.function.as_deref(), Some("a"));
        assert_eq!(f.lineno, Some(12));
        assert_eq!(f.effective_map_id(), Some("4a1f0c9e2b"));
        assert!(java(&frames[0]).method_synthetic);
    }

    #[test]
    fn java_map_id_from_filename() {
        let e = parse(include_str!(
            "../../../fixtures/events/java_filename_map_id.json"
        ));
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-000000000005");
        let frames = raw_frames(&e.properties.exception_list[0]);
        let obfuscated = java(&frames[1]);
        assert_eq!(obfuscated.map_id, None);
        assert_eq!(
            obfuscated.filename.as_deref(),
            Some("r8-map-id-7c3d9e2fa1b04e58")
        );
        assert_eq!(obfuscated.effective_map_id(), Some("7c3d9e2fa1b04e58"));
        let plain = java(&frames[0]);
        assert_eq!(plain.filename.as_deref(), Some("Thread.java"));
        assert_eq!(plain.effective_map_id(), None);
        assert!(!plain.in_app);
    }

    #[test]
    fn map_id_filename_form() {
        assert_eq!(map_id_from_filename("r8-map-id-00ff"), Some("00ff"));
        assert_eq!(map_id_from_filename("r8-map-id-"), None);
        assert_eq!(map_id_from_filename("r8-map-id-xyz"), None);
        assert_eq!(map_id_from_filename("Main.java"), None);
    }

    #[test]
    fn fingerprint_string() {
        let e = parse(include_str!(
            "../../../fixtures/events/fingerprint_string.json"
        ));
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-000000000006");
        assert_eq!(e.client_fingerprint().as_deref(), Some("checkout-timeout"));
        assert_eq!(e.properties.level.as_deref(), Some("error"));
    }

    #[test]
    fn fingerprint_list() {
        let e = parse(include_str!(
            "../../../fixtures/events/fingerprint_list.json"
        ));
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-000000000007");
        assert_eq!(
            e.client_fingerprint().as_deref(),
            Some("payments:stripe:declined")
        );
    }

    #[test]
    fn node_javascript() {
        let e = parse(include_str!("../../../fixtures/events/node.json"));
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-000000000008");
        // `distinct_id` only in `properties`.
        assert_eq!(e.distinct_id, None);
        assert_eq!(e.distinct_id(), Some("worker-7"));
        let frames = raw_frames(&e.properties.exception_list[0]);
        assert!(
            frames
                .iter()
                .all(|f| f.platform() == Some("node:javascript"))
        );
        assert_eq!(js(&frames[2]).function.as_deref(), Some("processJob"));
        // Measurement properties are kept uninterpreted.
        assert_eq!(e.properties.extra["$rastro_run_id"], "run-fixture");
        assert_eq!(e.properties.extra["$rastro_seq"], 7);
    }

    #[test]
    fn custom_platform() {
        let e = parse(include_str!("../../../fixtures/events/custom.json"));
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-000000000009");
        let frames = raw_frames(&e.properties.exception_list[0]);
        match &frames[0] {
            RawFrame::Custom(f) => {
                assert_eq!(f.function.as_deref(), Some("handle_request"));
                assert_eq!(f.lineno, Some(88));
                assert!(f.in_app);
            }
            other => panic!("expected a custom frame, got {other:?}"),
        }
        let out = serde_json::to_value(&frames[0]).unwrap();
        assert_eq!(out["platform"], "custom");
    }

    #[test]
    fn unknown_platform_keeps_fields() {
        let text = include_str!("../../../fixtures/events/unknown_platform.json");
        let e = parse(text);
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-00000000000a");
        let frames = raw_frames(&e.properties.exception_list[0]);
        let RawFrame::Unknown(fields) = &frames[0] else {
            panic!("expected an unknown frame, got {:?}", frames[0]);
        };
        assert_eq!(frames[0].platform(), Some("python"));
        assert_eq!(fields["abs_path"], "/srv/app/jobs.py");
        assert_eq!(fields["vars"]["attempt"], 3);
        // Round trip keeps every field of the frame.
        let original: Value = serde_json::from_str(text).unwrap();
        let again = serde_json::to_value(&e).unwrap();
        assert_eq!(
            again["properties"]["$exception_list"][0]["stacktrace"]["frames"][0],
            original["properties"]["$exception_list"][0]["stacktrace"]["frames"][0]
        );
    }

    #[test]
    fn issue_name_and_defaults() {
        let e = parse(include_str!("../../../fixtures/events/issue_name.json"));
        assert_eq!(uuid(&e), "0193a1b0-0000-4000-8000-00000000000b");
        assert_eq!(
            e.properties.extra["$issue_name"],
            "Ledger rejects negative balance"
        );
        let ex = &e.properties.exception_list[0];
        assert_eq!(ex.exception_type, "LedgerError");
        assert_eq!(ex.value, "");
        assert_eq!(ex.stacktrace, None);
        assert_eq!(e.timestamp.as_deref(), Some("2026-12-01T10:15:30.250Z"));
    }

    #[test]
    fn known_frames_round_trip() {
        for text in [
            include_str!("../../../fixtures/events/js_simple.json"),
            include_str!("../../../fixtures/events/java_map_id.json"),
            include_str!("../../../fixtures/events/custom.json"),
        ] {
            let e = parse(text);
            let again: ExceptionEvent =
                serde_json::from_value(serde_json::to_value(&e).unwrap()).unwrap();
            assert_eq!(again, e);
        }
    }

    fn reason(payload: &[u8]) -> DeadReason {
        parse_event(payload)
            .expect_err("fixture should be invalid")
            .reason()
    }

    #[test]
    fn invalid_fixtures() {
        let cases: [(&str, DeadReason); 4] = [
            (
                include_str!("../../../fixtures/events/invalid/not_json.json"),
                DeadReason::InvalidJson,
            ),
            (
                include_str!("../../../fixtures/events/invalid/wrong_event.json"),
                DeadReason::InvalidSchema,
            ),
            (
                include_str!("../../../fixtures/events/invalid/empty_exception_list.json"),
                DeadReason::InvalidSchema,
            ),
            (
                include_str!("../../../fixtures/events/invalid/exception_without_type.json"),
                DeadReason::InvalidSchema,
            ),
        ];
        for (text, want) in cases {
            assert_eq!(reason(text.as_bytes()), want, "payload: {text}");
        }
    }

    #[test]
    fn oversized_payload() {
        let payload = vec![b' '; MAX_EVENT_BYTES + 1];
        assert_eq!(reason(&payload), DeadReason::Oversized);
        assert_eq!(DeadReason::Oversized.as_str(), "oversized");
    }

    #[test]
    fn exactly_one_mebibyte_is_accepted() {
        let mut payload = include_str!("../../../fixtures/events/js_simple.json")
            .as_bytes()
            .to_vec();
        payload.resize(MAX_EVENT_BYTES, b' ');
        assert!(parse_event(&payload).is_ok());
    }
}
