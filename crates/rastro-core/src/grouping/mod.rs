//! Grouping of `$exception` events into issues (contract §5, decision D04).
//!
//! The fingerprint of an event comes, in priority order, from the client
//! (`$exception_fingerprint`), from the first matching rule (`rule:<id>`) or is generated
//! (`v1:<sha256 hex>`). The issue is the UUID v5 of the fingerprint. Grouping reads the event
//! after symbolication: generated fingerprints hash resolved frames.

pub mod normalize;
pub mod rules;

use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::event::{Exception, ExceptionEvent, FrameLang, RawFrame, ResolvedFrame, Stacktrace};
pub use rules::{Rule, Rules, RulesError};

/// Namespace of issue ids: `6ba7b811-9dad-11d1-80b4-00c04fd430c8`.
pub const ISSUE_NAMESPACE: Uuid = Uuid::from_u128(0x6ba7b811_9dad_11d1_80b4_00c04fd430c8);

/// Version prefix of generated fingerprints.
const GENERATED_PREFIX: &str = "v1:";

/// Where the fingerprint of an event comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FingerprintSource {
    Client,
    Rule,
    Generated,
}

impl FingerprintSource {
    pub fn as_str(self) -> &'static str {
        match self {
            FingerprintSource::Client => "client",
            FingerprintSource::Rule => "rule",
            FingerprintSource::Generated => "generated",
        }
    }
}

/// The issue an event belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grouping {
    pub fingerprint: String,
    pub source: FingerprintSource,
    pub issue_id: Uuid,
}

/// Groups a symbolicated event: client fingerprint, then the first matching rule, then the
/// generated fingerprint.
pub fn group_event(event: &ExceptionEvent, rules: &Rules) -> Grouping {
    let (fingerprint, source) = if let Some(client) = event.client_fingerprint() {
        (client, FingerprintSource::Client)
    } else if let Some(rule) = rules.first_match(event) {
        (format!("rule:{}", rule.id), FingerprintSource::Rule)
    } else {
        (generated_fingerprint(event), FingerprintSource::Generated)
    };
    Grouping {
        issue_id: issue_id(&fingerprint),
        fingerprint,
        source,
    }
}

/// UUID v5 of `fingerprint` in [`ISSUE_NAMESPACE`].
pub fn issue_id(fingerprint: &str) -> Uuid {
    Uuid::new_v5(&ISSUE_NAMESPACE, fingerprint.as_bytes())
}

/// `v1:<sha256 hex>` over the components of every exception of the chain, in order (§5): the
/// type, then the innermost in-app resolved frame, or else the innermost unresolved frame, or
/// else, without frames, the normalized message. Line and column numbers never enter.
pub fn generated_fingerprint(event: &ExceptionEvent) -> String {
    let mut hasher = Hasher::default();
    for exception in &event.properties.exception_list {
        hasher.exception(exception);
    }
    let digest = hasher.0.finalize();
    let mut fingerprint = String::with_capacity(GENERATED_PREFIX.len() + digest.len() * 2);
    fingerprint.push_str(GENERATED_PREFIX);
    for byte in digest {
        fingerprint.push_str(&format!("{byte:02x}"));
    }
    fingerprint
}

/// SHA-256 fed with tagged, NUL-terminated components, so that no two different component lists
/// produce the same byte stream.
#[derive(Default)]
struct Hasher(Sha256);

impl Hasher {
    fn part(&mut self, text: &str) {
        self.0.update(text.as_bytes());
        self.0.update([0]);
    }

    fn exception(&mut self, exception: &Exception) {
        self.part("exception");
        self.part(&exception.exception_type);
        match &exception.stacktrace {
            Some(Stacktrace::Resolved { frames }) if !frames.is_empty() => {
                self.resolved_frames(frames)
            }
            Some(Stacktrace::Raw { frames }) if !frames.is_empty() => self.raw_frames(frames),
            _ => {
                self.part("message");
                self.part(&normalize::message(&exception.value));
            }
        }
    }

    fn resolved_frames(&mut self, frames: &[ResolvedFrame]) {
        if let Some(frame) = frames.iter().rev().find(|f| f.resolved && f.in_app) {
            self.in_app_frame(frame);
            return;
        }
        // No in-app resolved frame: the innermost unresolved one. When every frame is resolved
        // but none is in app (all in libraries), the innermost frame takes its place.
        let frame = frames
            .iter()
            .rev()
            .find(|f| !f.resolved)
            .unwrap_or(&frames[frames.len() - 1]);
        self.unresolved_frame(frame.source.as_deref(), Some(&frame.mangled_name));
    }

    fn in_app_frame(&mut self, frame: &ResolvedFrame) {
        let name = frame.resolved_name.as_deref().unwrap_or_default();
        match frame.lang {
            FrameLang::Java => {
                self.part("java");
                self.part(&normalize::java_module(
                    frame.module.as_deref().unwrap_or_default(),
                ));
                self.part(&normalize::java_function(name));
            }
            FrameLang::JavaScript | FrameLang::Unknown => {
                self.part("js");
                self.part(&normalize::js_source(
                    frame.source.as_deref().unwrap_or_default(),
                ));
                self.part(name);
                self.part(&normalize::context_line(
                    frame.context_line.as_deref().unwrap_or_default(),
                ));
            }
        }
    }

    /// A stack trace that was not symbolicated: its innermost frame counts as unresolved.
    fn raw_frames(&mut self, frames: &[RawFrame]) {
        let (filename, function) = match &frames[frames.len() - 1] {
            RawFrame::JavaScript(f) => (f.filename.as_deref(), f.function.as_deref()),
            RawFrame::Java(f) => (f.filename.as_deref(), f.function.as_deref()),
            RawFrame::Custom(f) => (f.filename.as_deref(), f.function.as_deref()),
            RawFrame::Unknown(fields) => (
                fields.get("filename").and_then(|v| v.as_str()),
                fields.get("function").and_then(|v| v.as_str()),
            ),
        };
        self.unresolved_frame(filename, function);
    }

    fn unresolved_frame(&mut self, filename: Option<&str>, function: Option<&str>) {
        self.part("unresolved");
        self.part(&normalize::js_source(filename.unwrap_or_default()));
        self.part(function.unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::event::parse_event;

    fn event_with(exceptions: Value, extra_properties: Value) -> ExceptionEvent {
        let mut properties = json!({"$exception_list": exceptions});
        if let (Some(target), Value::Object(extra)) = (properties.as_object_mut(), extra_properties)
        {
            target.extend(extra);
        }
        let event = json!({"event": "$exception", "properties": properties});
        parse_event(event.to_string().as_bytes()).expect("valid event")
    }

    fn event(exceptions: Value) -> ExceptionEvent {
        event_with(exceptions, json!({}))
    }

    fn resolved(frames: Vec<Value>) -> Value {
        json!({"type": "resolved", "frames": frames})
    }

    /// A resolved in-app JavaScript frame.
    fn js(source: &str, name: &str, context: &str, line: u32, column: u32) -> Value {
        json!({"raw_index": 0, "lang": "javascript", "resolved": true, "in_app": true,
               "mangled_name": "r", "resolved_name": name, "source": source, "line": line,
               "column": column, "context_line": context, "synthetic": false})
    }

    /// A resolved in-app Java frame.
    fn java(module: &str, name: &str, line: u32) -> Value {
        json!({"raw_index": 0, "lang": "java", "resolved": true, "in_app": true,
               "mangled_name": "a", "resolved_name": name, "source": "Ledger.java",
               "line": line, "module": module, "synthetic": false})
    }

    /// An unresolved JavaScript frame.
    fn unresolved(filename: &str, function: &str, line: u32) -> Value {
        json!({"raw_index": 0, "lang": "javascript", "resolved": false,
               "resolve_failure": "missing_symbol_set", "in_app": true, "mangled_name": function,
               "source": filename, "line": line, "column": 7, "synthetic": false})
    }

    fn exception(kind: &str, value: &str, frames: Vec<Value>) -> Value {
        json!({"type": kind, "value": value, "stacktrace": resolved(frames)})
    }

    fn generated(exceptions: Value) -> String {
        generated_fingerprint(&event(exceptions))
    }

    #[test]
    fn generated_fingerprints_are_v1_sha256_hex() {
        let fingerprint = generated(json!([{"type": "Error", "value": "boom"}]));
        let hex = fingerprint.strip_prefix("v1:").expect("v1 prefix");
        assert_eq!(hex.len(), 64);
        assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    }

    #[test]
    fn line_and_column_changes_keep_the_fingerprint() {
        let a = generated(json!([exception(
            "TypeError",
            "x",
            vec![js(
                "src/cart.js",
                "addItem",
                "  return cart.items.push(item.id);",
                2,
                21
            )]
        )]));
        let b = generated(json!([exception(
            "TypeError",
            "x",
            vec![js(
                "src/cart.js",
                "addItem",
                "return  cart.items.push(item.id);",
                40,
                3
            )]
        )]));
        assert_eq!(a, b);
        let unresolved_a = generated(json!([exception(
            "TypeError",
            "x",
            vec![unresolved(
                "https://shop.example/app-1a2b3c4d.js?v=1",
                "r",
                1
            )]
        )]));
        let unresolved_b = generated(json!([exception(
            "TypeError",
            "x",
            vec![unresolved("https://cdn.example/app-9f8e7d6c.js", "r", 9)]
        )]));
        assert_eq!(unresolved_a, unresolved_b);
        let java_a = generated(json!([exception(
            "IllegalStateException",
            "",
            vec![java("dev.rastro.ledger.Ledger", "post", 10)]
        )]));
        let java_b = generated(json!([exception(
            "IllegalStateException",
            "",
            vec![java("dev.rastro.ledger.Ledger", "post", 99)]
        )]));
        assert_eq!(java_a, java_b);
    }

    #[test]
    fn the_innermost_in_app_resolved_frame_counts() {
        let library = json!({"raw_index": 2, "lang": "javascript", "resolved": true, "in_app": false,
            "mangled_name": "n", "resolved_name": "noop", "source": "node_modules/lib/util.js",
            "synthetic": false});
        let outer = js("src/main.js", "main", "run();", 1, 1);
        let inner = js("src/cart.js", "addItem", "push(item.id);", 2, 21);
        let with_outer = generated(json!([exception(
            "TypeError",
            "x",
            vec![outer.clone(), inner.clone(), library.clone()]
        )]));
        let other_route = generated(json!([exception(
            "TypeError",
            "x",
            vec![
                js("src/other.js", "other", "go();", 5, 5),
                inner.clone(),
                library
            ]
        )]));
        assert_eq!(with_outer, other_route);
        let other_site = generated(json!([exception(
            "TypeError",
            "x",
            vec![outer, inner.clone()]
        )]));
        assert_eq!(with_outer, other_site);
        let other_function = generated(json!([exception(
            "TypeError",
            "x",
            vec![js("src/cart.js", "removeItem", "push(item.id);", 2, 21)]
        )]));
        assert_ne!(with_outer, other_function);
        let other_context = generated(json!([exception(
            "TypeError",
            "x",
            vec![js("src/cart.js", "addItem", "pop(item.id);", 2, 21)]
        )]));
        assert_ne!(with_outer, other_context);
    }

    #[test]
    fn js_sources_are_normalized() {
        let a = generated(json!([exception(
            "TypeError",
            "x",
            vec![js(
                "webpack:///./src/cart-3f2a9b1c.js?x=1",
                "addItem",
                "c",
                1,
                1
            )]
        )]));
        let b = generated(json!([exception(
            "TypeError",
            "x",
            vec![js("src/cart.js", "addItem", "c", 1, 1)]
        )]));
        assert_eq!(a, b);
    }

    #[test]
    fn java_lambdas_and_synthetic_classes_are_normalized() {
        let a = generated(json!([exception(
            "IllegalArgumentException",
            "",
            vec![java(
                "dev.rastro.ledger.Ledger$$ExternalSyntheticLambda0",
                "lambda$post$0",
                1
            )]
        )]));
        let b = generated(json!([exception(
            "IllegalArgumentException",
            "",
            vec![java("dev.rastro.ledger.Ledger", "lambda$post$3", 1)]
        )]));
        assert_eq!(a, b);
        let anonymous = generated(json!([exception(
            "IllegalArgumentException",
            "",
            vec![java("dev.rastro.ledger.Audit$1", "check", 1)]
        )]));
        let named = generated(json!([exception(
            "IllegalArgumentException",
            "",
            vec![java("dev.rastro.ledger.Audit", "check", 1)]
        )]));
        assert_eq!(anonymous, named);
        assert_ne!(a, named);
    }

    #[test]
    fn without_in_app_frames_the_innermost_unresolved_frame_counts() {
        let a = generated(json!([exception(
            "TypeError",
            "x",
            vec![
                unresolved("vendor.js", "outer", 1),
                unresolved("app.js", "t", 1)
            ]
        )]));
        let b = generated(json!([exception(
            "TypeError",
            "other message",
            vec![unresolved("app.js", "t", 3)]
        )]));
        assert_eq!(a, b);
        let c = generated(json!([exception(
            "TypeError",
            "x",
            vec![unresolved("app.js", "u", 1)]
        )]));
        assert_ne!(a, c);
    }

    #[test]
    fn without_frames_the_normalized_message_counts() {
        let a = generated(json!([{"type": "Error", "value": "note 42 not found"}]));
        let b = generated(json!([{"type": "Error", "value": "note 977 not found"}]));
        let c = generated(json!([{"type": "Error", "value": "user 42 not found"}]));
        let d = generated(json!([exception("Error", "note 42 not found", vec![])]));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a, d);
        // Same message, other type.
        assert_ne!(
            a,
            generated(json!([{"type": "RangeError", "value": "note 1 not found"}]))
        );
    }

    #[test]
    fn every_exception_of_a_chain_counts() {
        let outer = || exception("Error", "wrapped", vec![js("src/a.js", "a", "a();", 1, 1)]);
        let inner = || exception("RangeError", "bad", vec![js("src/b.js", "b", "b();", 1, 1)]);
        let chain = generated(json!([outer(), inner()]));
        assert_eq!(chain, generated(json!([outer(), inner()])));
        assert_ne!(chain, generated(json!([outer()])));
        assert_ne!(chain, generated(json!([inner(), outer()])));
        let other_outer = exception("Error", "wrapped", vec![js("src/c.js", "c", "c();", 1, 1)]);
        assert_ne!(chain, generated(json!([other_outer, inner()])));
        let other_inner = exception("TypeError", "bad", vec![js("src/b.js", "b", "b();", 1, 1)]);
        assert_ne!(chain, generated(json!([outer(), other_inner])));
        let other_message = json!([outer(), {"type": "RangeError", "value": "bad"}]);
        assert_ne!(chain, generated(other_message));
    }

    #[test]
    fn priority_is_client_then_rule_then_generated() {
        let rules = Rules::from_json(
            r#"{"rules":[{"id":"type-errors","filters":{"exception_types":["TypeError"]}}]}"#,
        )
        .expect("valid rules");
        let exceptions = json!([{"type": "TypeError", "value": "x"}]);

        let client = group_event(
            &event_with(
                exceptions.clone(),
                json!({"$exception_fingerprint": ["cart", "push"]}),
            ),
            &rules,
        );
        assert_eq!(client.source, FingerprintSource::Client);
        assert_eq!(client.fingerprint, "cart:push");
        assert_eq!(client.issue_id, issue_id("cart:push"));

        let string = group_event(
            &event_with(
                exceptions.clone(),
                json!({"$exception_fingerprint": "my-fp"}),
            ),
            &rules,
        );
        assert_eq!(
            (string.source, string.fingerprint.as_str()),
            (FingerprintSource::Client, "my-fp")
        );

        let rule = group_event(&event(exceptions.clone()), &rules);
        assert_eq!(rule.source, FingerprintSource::Rule);
        assert_eq!(rule.fingerprint, "rule:type-errors");
        assert_eq!(rule.issue_id, issue_id("rule:type-errors"));

        let generated = group_event(&event(exceptions.clone()), &Rules::empty());
        assert_eq!(generated.source, FingerprintSource::Generated);
        assert!(generated.fingerprint.starts_with("v1:"));
        assert_eq!(
            generated.fingerprint,
            generated_fingerprint(&event(exceptions))
        );
        assert_eq!(generated.source.as_str(), "generated");
        assert_eq!(FingerprintSource::Client.as_str(), "client");
        assert_eq!(FingerprintSource::Rule.as_str(), "rule");
    }

    #[test]
    fn an_empty_client_fingerprint_falls_through() {
        let grouping = group_event(
            &event_with(
                json!([{"type": "TypeError", "value": "x"}]),
                json!({"$exception_fingerprint": ""}),
            ),
            &Rules::empty(),
        );
        assert_eq!(grouping.source, FingerprintSource::Generated);
    }

    #[test]
    fn issue_ids_are_deterministic_uuid_v5() {
        assert_eq!(ISSUE_NAMESPACE, Uuid::NAMESPACE_URL);
        assert_eq!(
            ISSUE_NAMESPACE.to_string(),
            "6ba7b811-9dad-11d1-80b4-00c04fd430c8"
        );
        let id = issue_id("rule:checkout");
        assert_eq!(id, issue_id("rule:checkout"));
        assert_eq!(id, Uuid::new_v5(&Uuid::NAMESPACE_URL, b"rule:checkout"));
        assert_eq!(id.get_version_num(), 5);
        assert_ne!(id, issue_id("rule:checkout2"));
    }
}
