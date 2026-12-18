//! Resolution of one JavaScript frame against its source map (contract §4.2).

use crate::event::{FrameLang, JsFrame, ResolvedFrame};
use crate::sourcemap::{Mapping, text};

use super::store::{JsSymbols, MinifiedSource};

/// `resolve_failure` of a frame without `lineno` or `colno` (or with either at 0).
pub const MISSING_POSITION: &str = "missing_position";
/// `resolve_failure` of a frame whose position has no original position in the map.
pub const NO_MAPPING: &str = "no_mapping";

/// Prefixes V8 puts before a function name that the minified text does not have.
const NAME_PREFIXES: [&str; 2] = ["async ", "new "];

/// The frame as received, with `resolved: false` and the given failure. `source`, `line` and
/// `column` keep the raw `filename`, `lineno` and `colno`.
pub fn unresolved(frame: &JsFrame, raw_index: usize, failure: &str) -> ResolvedFrame {
    ResolvedFrame {
        raw_index,
        lang: FrameLang::JavaScript,
        resolved: false,
        resolve_failure: Some(failure.to_owned()),
        in_app: frame.in_app,
        mangled_name: frame.function.clone().unwrap_or_default(),
        resolved_name: None,
        source: frame.filename.clone(),
        line: frame.lineno,
        column: frame.colno,
        module: None,
        context_line: None,
        synthetic: frame.synthetic,
    }
}

/// Resolves `frame` with `symbols`: (`lineno`−1, `colno`−1) is looked up in the map.
pub fn resolve(frame: &JsFrame, raw_index: usize, symbols: &JsSymbols) -> ResolvedFrame {
    let (Some(lineno @ 1..), Some(colno @ 1..)) = (frame.lineno, frame.colno) else {
        return unresolved(frame, raw_index, MISSING_POSITION);
    };
    let (line, column) = (lineno - 1, colno - 1);
    let Some(mapping) = symbols.map.lookup(line, column) else {
        return unresolved(frame, raw_index, NO_MAPPING);
    };
    let Some(original) = mapping.original else {
        return unresolved(frame, raw_index, NO_MAPPING);
    };
    let source = original.source.url.clone();
    let node_modules = source
        .as_deref()
        .is_some_and(|s| s.contains("node_modules/"));
    let mangled_name = frame.function.clone().unwrap_or_default();
    let resolved_name = original_function_name(symbols, &mangled_name, line, column, &mapping);
    let context_line = original
        .source
        .content
        .as_deref()
        .and_then(|content| text::line(content, original.line as usize))
        .map(str::to_owned);
    ResolvedFrame {
        raw_index,
        lang: FrameLang::JavaScript,
        resolved: true,
        resolve_failure: None,
        in_app: frame.in_app && !node_modules && !original.source.ignored,
        mangled_name,
        resolved_name,
        source,
        line: Some(original.line + 1),
        column: Some(original.column + 1),
        module: None,
        context_line,
        synthetic: frame.synthetic,
    }
}

/// The original function name, by rastro's own method (§4.2): walk the mappings at or before
/// the frame position backwards until the first one whose minified text is the frame's
/// function name (without V8 prefixes) and take its original name; failing that, the name of
/// the mapping at the frame position; failing that, the minified name.
fn original_function_name(
    symbols: &JsSymbols,
    mangled: &str,
    line: u32,
    column: u32,
    at_frame: &Mapping<'_>,
) -> Option<String> {
    let minified_name = bare_name(mangled);
    if let (Some(minified), true) = (&symbols.minified, is_identifier(minified_name)) {
        let found = symbols
            .map
            .mappings_before(line, column)
            .find(|m| names_at(minified, m, minified_name));
        if let Some(name) = found.and_then(|m| m.name) {
            return Some(name.to_owned());
        }
    }
    if let Some(name) = at_frame.name {
        return Some(name.to_owned());
    }
    (!mangled.is_empty()).then(|| mangled.to_owned())
}

/// The name the minified code has for a V8 function name: without `async `/`new ` prefixes,
/// without a ` [as alias]` suffix, and without the receiver (`Object.r` → `r`).
fn bare_name(mangled: &str) -> &str {
    let mut name = mangled.trim();
    while let Some(rest) = NAME_PREFIXES.iter().find_map(|p| name.strip_prefix(p)) {
        name = rest.trim_start();
    }
    if let Some(at) = name.find(" [as ") {
        name = &name[..at];
    }
    name.rsplit('.').next().unwrap_or(name)
}

/// True when the minified text at the mapping's generated position is the identifier `name`
/// (followed by a character that cannot continue an identifier).
fn names_at(minified: &MinifiedSource, mapping: &Mapping<'_>, name: &str) -> bool {
    let Some(tail) = minified
        .line(mapping.generated_line)
        .and_then(|line| text::utf16_tail(line, mapping.generated_column))
    else {
        return false;
    };
    tail.strip_prefix(name)
        .is_some_and(|rest| !rest.chars().next().is_some_and(is_identifier_part))
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c == '$' || c == '_' || c.is_alphabetic())
        && chars.all(is_identifier_part)
}

/// IdentifierPart of ECMA-262, approximated with Unicode alphanumerics.
fn is_identifier_part(c: char) -> bool {
    c == '$' || c == '_' || c == '\u{200C}' || c == '\u{200D}' || c.is_alphanumeric()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_names_drop_v8_decorations() {
        assert_eq!(bare_name("r"), "r");
        assert_eq!(bare_name("Object.r"), "r");
        assert_eq!(bare_name("async r"), "r");
        assert_eq!(bare_name("new Foo"), "Foo");
        assert_eq!(bare_name("async Object.r"), "r");
        assert_eq!(bare_name("Foo.bar [as baz]"), "bar");
        assert_eq!(bare_name("Object.<anonymous>"), "<anonymous>");
    }

    #[test]
    fn identifiers() {
        assert!(is_identifier("r"));
        assert!(is_identifier("$_a1"));
        assert!(is_identifier("ñandú"));
        assert!(!is_identifier(""));
        assert!(!is_identifier("1a"));
        assert!(!is_identifier("<anonymous>"));
    }
}
