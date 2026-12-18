//! JSON metadata in R8 mapping comments (`# {"id":...}`).
//!
//! R8 writes strict JSON, but the format document writes its examples with single quotes,
//! unquoted keys and trailing commas, so the reader accepts both.

use std::fmt;

use serde_json::{Map, Number, Value};

/// Deepest nesting accepted in a metadata comment.
const MAX_DEPTH: usize = 32;

/// A mapping file version, `major.minor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MapVersion {
    pub major: u32,
    pub minor: u32,
}

impl MapVersion {
    /// Newest version rastro understands: the one R8 9.5.34 writes.
    pub const SUPPORTED: MapVersion = MapVersion { major: 2, minor: 2 };
    /// Stands for a version that cannot be read: newer than any known one.
    pub const UNKNOWN: MapVersion = MapVersion {
        major: u32::MAX,
        minor: u32::MAX,
    };

    /// `"2.2"` → 2.2, `"2"` → 2.0; parts after the minor are ignored.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = match parts.next() {
            Some(minor) => minor.parse().ok()?,
            None => 0,
        };
        Some(MapVersion { major, minor })
    }

    const fn new(major: u32, minor: u32) -> Self {
        MapVersion { major, minor }
    }
}

impl fmt::Display for MapVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// A `com.android.tools.r8.rewriteFrame` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteFrame {
    /// Qualified Java names from the `throws(<descriptor>)` conditions; all must hold.
    pub throws: Vec<String>,
    /// Counts of the `removeInnerFrames(<count>)` actions, applied left to right.
    pub remove_inner_frames: Vec<u32>,
}

impl RewriteFrame {
    /// True when the rule holds for an exception of qualified type `thrown`.
    pub fn applies_to(&self, thrown: &str) -> bool {
        self.throws.iter().all(|t| t == thrown)
    }

    /// `None` when a condition or an action is not understood: the whole rule is ignored.
    fn from_json(object: &Map<String, Value>) -> Option<Self> {
        let throws = string_list(object, "conditions")?
            .into_iter()
            .map(throws_condition)
            .collect::<Option<Vec<_>>>()?;
        let remove_inner_frames = string_list(object, "actions")?
            .into_iter()
            .map(remove_inner_frames)
            .collect::<Option<Vec<_>>>()?;
        Some(RewriteFrame {
            throws,
            remove_inner_frames,
        })
    }
}

/// A `com.android.tools.r8.outlineCallsite` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineCallsite {
    /// Position in the outline → position in this call site.
    pub positions: Vec<(u32, u32)>,
    /// Residual descriptor of the outline (version 2.2).
    pub outline: Option<String>,
}

impl OutlineCallsite {
    /// The call site position for `outline_position`, if the entry has it.
    pub fn map(&self, outline_position: u32) -> Option<u32> {
        self.positions
            .iter()
            .find(|&&(outline, _)| outline == outline_position)
            .map(|&(_, callsite)| callsite)
    }

    fn from_json(object: &Map<String, Value>) -> Option<Self> {
        let positions = object
            .get("positions")?
            .as_object()?
            .iter()
            .map(|(outline, callsite)| {
                Some((
                    outline.trim().parse::<u32>().ok()?,
                    u32::try_from(callsite.as_u64()?).ok()?,
                ))
            })
            .collect::<Option<Vec<_>>>()?;
        let outline = object
            .get("outline")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Some(OutlineCallsite { positions, outline })
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.positions.capacity() * size_of::<(u32, u32)>()
            + self.outline.as_ref().map_or(0, String::capacity)
    }
}

/// A metadata item rastro understands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Metadata {
    /// `com.android.tools.r8.mapping`, with the version as written.
    MapVersion(String),
    SourceFile(String),
    Synthesized,
    RewriteFrame(RewriteFrame),
    Outline,
    OutlineCallsite(OutlineCallsite),
    ResidualSignature(String),
}

impl Metadata {
    /// Version that introduced the item; `None` for those valid in any version.
    pub(super) fn since(&self) -> Option<MapVersion> {
        match self {
            Metadata::MapVersion(_) | Metadata::SourceFile(_) => None,
            Metadata::Synthesized => Some(MapVersion::new(1, 0)),
            Metadata::RewriteFrame(_) | Metadata::Outline | Metadata::OutlineCallsite(_) => {
                Some(MapVersion::new(2, 0))
            }
            Metadata::ResidualSignature(_) => Some(MapVersion::new(2, 2)),
        }
    }
}

/// Reads the text after `#` of a comment. `None` when it is not a JSON object, its `id` is
/// unknown or its fields are not understood: the comment is then a plain comment.
pub(super) fn parse(text: &str) -> Option<Metadata> {
    let value = parse_lenient(text)?;
    let object = value.as_object()?;
    let string = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(match object.get("id")?.as_str()? {
        "com.android.tools.r8.mapping" => Metadata::MapVersion(match object.get("version")? {
            Value::String(version) => version.clone(),
            Value::Number(version) => version.to_string(),
            _ => return None,
        }),
        "sourceFile" => Metadata::SourceFile(string("fileName")?),
        "com.android.tools.r8.synthesized" => Metadata::Synthesized,
        "com.android.tools.r8.rewriteFrame" => {
            Metadata::RewriteFrame(RewriteFrame::from_json(object)?)
        }
        "com.android.tools.r8.outline" => Metadata::Outline,
        "com.android.tools.r8.outlineCallsite" => {
            Metadata::OutlineCallsite(OutlineCallsite::from_json(object)?)
        }
        "com.android.tools.r8.residualsignature" => {
            Metadata::ResidualSignature(string("signature")?)
        }
        _ => return None,
    })
}

fn string_list<'a>(object: &'a Map<String, Value>, key: &str) -> Option<Vec<&'a str>> {
    object
        .get(key)?
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect()
}

/// `throws(Ljava/lang/NullPointerException;)` → `java.lang.NullPointerException`.
fn throws_condition(text: &str) -> Option<String> {
    let descriptor = text
        .trim()
        .strip_prefix("throws(")?
        .strip_suffix(')')?
        .trim();
    let name = descriptor.strip_prefix('L')?.strip_suffix(';')?;
    (!name.is_empty()).then(|| name.replace('/', "."))
}

/// `removeInnerFrames(1)` → 1.
fn remove_inner_frames(text: &str) -> Option<u32> {
    text.trim()
        .strip_prefix("removeInnerFrames(")?
        .strip_suffix(')')?
        .trim()
        .parse()
        .ok()
}

/// Parses `text` as one JSON value, also accepting single-quoted strings, unquoted keys and
/// trailing commas. `None` unless the whole text is one value.
pub(super) fn parse_lenient(text: &str) -> Option<Value> {
    let mut parser = Parser {
        text,
        bytes: text.as_bytes(),
        pos: 0,
    };
    let value = parser.value(0)?;
    parser.skip_ws();
    (parser.pos == parser.bytes.len()).then_some(value)
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// Skips whitespace and consumes `byte` if it comes next.
    fn eat(&mut self, byte: u8) -> bool {
        self.skip_ws();
        let found = self.peek() == Some(byte);
        if found {
            self.pos += 1;
        }
        found
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            quote @ (b'"' | b'\'') => self.string(quote).map(Value::String),
            b'-' | b'0'..=b'9' => self.number(),
            _ => match self.identifier()? {
                "true" => Some(Value::Bool(true)),
                "false" => Some(Value::Bool(false)),
                "null" => Some(Value::Null),
                _ => None,
            },
        }
    }

    fn object(&mut self, depth: usize) -> Option<Value> {
        self.pos += 1;
        let mut map = Map::new();
        loop {
            if self.eat(b'}') {
                return Some(Value::Object(map));
            }
            let key = match self.peek()? {
                quote @ (b'"' | b'\'') => self.string(quote)?,
                _ => self.identifier()?.to_owned(),
            };
            if !self.eat(b':') {
                return None;
            }
            let value = self.value(depth + 1)?;
            map.insert(key, value);
            if !self.eat(b',') {
                return self.eat(b'}').then_some(Value::Object(map));
            }
        }
    }

    fn array(&mut self, depth: usize) -> Option<Value> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            if self.eat(b']') {
                return Some(Value::Array(items));
            }
            items.push(self.value(depth + 1)?);
            if !self.eat(b',') {
                return self.eat(b']').then_some(Value::Array(items));
            }
        }
    }

    /// A bare word: ASCII letters, digits, `_`, `$` and `.`, not starting with a digit.
    fn identifier(&mut self) -> Option<&'a str> {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'.'))
        {
            self.pos += 1;
        }
        let text: &'a str = self.text;
        (self.pos > start && !self.bytes[start].is_ascii_digit()).then(|| &text[start..self.pos])
    }

    /// A string delimited by `quote`, with JSON escapes plus `\'`.
    fn string(&mut self, quote: u8) -> Option<String> {
        let quote = char::from(quote);
        let body = self.pos + 1;
        let mut out = String::new();
        let mut chars = self.text[body..].char_indices();
        while let Some((offset, c)) = chars.next() {
            if c == quote {
                self.pos = body + offset + c.len_utf8();
                return Some(out);
            }
            if c != '\\' {
                out.push(c);
                continue;
            }
            let (_, escaped) = chars.next()?;
            out.push(match escaped {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'u' => {
                    let mut code = 0u32;
                    for _ in 0..4 {
                        code = code * 16 + chars.next()?.1.to_digit(16)?;
                    }
                    char::from_u32(code)?
                }
                other => other,
            });
        }
        None
    }

    fn number(&mut self) -> Option<Value> {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'e' | b'E'))
        {
            self.pos += 1;
        }
        serde_json::from_str::<Number>(&self.text[start..self.pos])
            .ok()
            .map(Value::Number)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn lenient_json_accepts_strict_and_relaxed_forms() {
        assert_eq!(
            parse_lenient(r#"{"id":"sourceFile","fileName":"Main.java"}"#),
            Some(json!({"id": "sourceFile", "fileName": "Main.java"}))
        );
        assert_eq!(
            parse_lenient(
                "{ id: 'a.b', positions: { '1': 4, \"2\": -5, }, list: [1.5, true, null,], }"
            ),
            Some(json!({"id": "a.b", "positions": {"1": 4, "2": -5}, "list": [1.5, true, null]}))
        );
        assert_eq!(
            parse_lenient(r#"{'s':'it\'s é\n'}"#),
            Some(json!({"s": "it's é\n"}))
        );
        for bad in [
            "", "{", "{a}", "{a:1} x", "[1 2]", "{1a:2}", "'open", "{a:nope}",
        ] {
            assert_eq!(parse_lenient(bad), None, "{bad:?}");
        }
        let deep = format!("{}{}", "[".repeat(40), "]".repeat(40));
        assert_eq!(parse_lenient(&deep), None);
    }

    #[test]
    fn versions_compare_by_major_then_minor() {
        assert_eq!(MapVersion::parse("2.2"), Some(MapVersion::new(2, 2)));
        assert_eq!(MapVersion::parse("3"), Some(MapVersion::new(3, 0)));
        assert_eq!(MapVersion::parse("2.10.1"), Some(MapVersion::new(2, 10)));
        assert_eq!(MapVersion::parse("x"), None);
        assert!(MapVersion::new(2, 10) > MapVersion::SUPPORTED);
        assert!(MapVersion::new(1, 0) < MapVersion::new(2, 0));
        assert_eq!(MapVersion::SUPPORTED.to_string(), "2.2");
    }

    #[test]
    fn rewrite_frame_rules() {
        let item = parse(
            "{ id: 'com.android.tools.r8.rewriteFrame', conditions: ['throws(Ljava/lang/NullPointerException;)'], actions: ['removeInnerFrames(1)'] }",
        );
        let Some(Metadata::RewriteFrame(rule)) = item.clone() else {
            panic!("expected a rewriteFrame rule, got {item:?}");
        };
        assert_eq!(rule.throws, vec!["java.lang.NullPointerException"]);
        assert_eq!(rule.remove_inner_frames, vec![1]);
        assert!(rule.applies_to("java.lang.NullPointerException"));
        assert!(!rule.applies_to("java.lang.IllegalStateException"));
        // An unknown condition or action makes the whole rule unknown.
        assert_eq!(
            parse(
                r#"{"id":"com.android.tools.r8.rewriteFrame","conditions":["isNull(1)"],"actions":["removeInnerFrames(1)"]}"#
            ),
            None
        );
        assert_eq!(
            parse(
                r#"{"id":"com.android.tools.r8.rewriteFrame","conditions":[],"actions":["dropAll()"]}"#
            ),
            None
        );
    }

    #[test]
    fn outline_callsite_positions() {
        let item = parse(
            r#"{"id":"com.android.tools.r8.outlineCallsite","positions":{"1":4,"2":5},"outline":"La;a()I"}"#,
        );
        let Some(Metadata::OutlineCallsite(callsite)) = item.clone() else {
            panic!("expected an outlineCallsite, got {item:?}");
        };
        assert_eq!(callsite.map(1), Some(4));
        assert_eq!(callsite.map(2), Some(5));
        assert_eq!(callsite.map(3), None);
        assert_eq!(callsite.outline.as_deref(), Some("La;a()I"));
    }

    #[test]
    fn known_ids_and_their_versions() {
        assert_eq!(
            parse(r#"{"id":"com.android.tools.r8.mapping","version":"2.2"}"#),
            Some(Metadata::MapVersion("2.2".into()))
        );
        assert_eq!(
            parse("{'id':'com.android.tools.r8.synthesized'}"),
            Some(Metadata::Synthesized)
        );
        assert_eq!(
            parse(r#"{"id":"com.android.tools.r8.residualsignature","signature":"(I)V"}"#),
            Some(Metadata::ResidualSignature("(I)V".into()))
        );
        assert_eq!(parse(r#"{"id":"com.example.future"}"#), None);
        assert_eq!(parse(r#"{"fileName":"Main.java"}"#), None);
        assert_eq!(Metadata::Synthesized.since(), Some(MapVersion::new(1, 0)));
        assert_eq!(Metadata::Outline.since(), Some(MapVersion::new(2, 0)));
        assert_eq!(
            Metadata::ResidualSignature(String::new()).since(),
            Some(MapVersion::new(2, 2))
        );
        assert_eq!(Metadata::SourceFile(String::new()).since(), None);
    }
}
