//! Resolution of one JavaScript frame against its source map (contract §4.2).

use crate::event::{FrameLang, JsFrame, ResolvedFrame};
use crate::sourcemap::{Mapping, text};

use super::scope;
use super::store::{JsSymbols, MinifiedSource};

/// `resolve_failure` of a frame without `lineno` or `colno` (or with either at 0).
pub const MISSING_POSITION: &str = "missing_position";
/// `resolve_failure` of a frame whose position has no original position in the map.
pub const NO_MAPPING: &str = "no_mapping";

/// Prefixes V8 puts before a function name that the minified text does not have.
const NAME_PREFIXES: [&str; 2] = ["async ", "new "];

/// What V8 prints for a function without a name.
const ANONYMOUS: &str = "<anonymous>";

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
///
/// Minifiers reuse a short name for a parameter or local inside the function that has it (terser
/// gives `function s(e,t,s)` to `pushChanges(device, queue, store)`), so the walk prefers the
/// first match where the identifier names a function ([`declares_function`]) and keeps the
/// first plain match as the fallback. A matching mapping without a name kept the identifier as
/// written (minifiers only emit a name when they rename), so its original name is the minified
/// text itself. A frame V8 prints as `<anonymous>` ran a function without a name in the minified
/// code, where the mapping at the frame position names a callee, not the function: its name is
/// the one of the function around the original position in `sourcesContent` (none for a
/// callback), since a minifier can turn a named function into an anonymous expression.
fn original_function_name(
    symbols: &JsSymbols,
    mangled: &str,
    line: u32,
    column: u32,
    at_frame: &Mapping<'_>,
) -> Option<String> {
    let minified_name = bare_name(mangled);
    if minified_name == ANONYMOUS {
        let original = at_frame.original?;
        let content = original.source.content.as_deref()?;
        return scope::enclosing_function_name(content, original.line, original.column);
    }
    if let (Some(minified), true) = (&symbols.minified, is_identifier(minified_name)) {
        let mut first_match = None;
        let mut declaration = None;
        for mapping in symbols.map.mappings_before(line, column) {
            let Some(rest) = text_after_name(minified, &mapping, minified_name) else {
                continue;
            };
            if declares_function(rest) {
                declaration = Some(mapping);
                break;
            }
            first_match.get_or_insert(mapping);
        }
        if let Some(found) = declaration.or(first_match) {
            return Some(found.name.unwrap_or(minified_name).to_owned());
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

/// The minified text after the identifier `name` when the text at the mapping's generated
/// position is that identifier (followed by a character that cannot continue an identifier).
fn text_after_name<'a>(
    minified: &'a MinifiedSource,
    mapping: &Mapping<'_>,
    name: &str,
) -> Option<&'a str> {
    let tail = minified
        .line(mapping.generated_line)
        .and_then(|line| text::utf16_tail(line, mapping.generated_column))?;
    tail.strip_prefix(name)
        .filter(|rest| !rest.chars().next().is_some_and(is_identifier_part))
}

/// Characters scanned for the `)` that closes an arrow function's parameters.
const ARROW_SCAN: usize = 4096;

/// True when `rest`, the text after an identifier, makes the identifier a function's name: a
/// following `(` (declarations `function f(`, methods `f(){`), or `=` or `:` followed by
/// `function`, `async`, `class` or an arrow function (`x=>`, `(…)=>`). A parameter (followed by
/// `,`, `)` or `=>`), a property access or a plain variable is not.
fn declares_function(rest: &str) -> bool {
    let rest = rest.trim_start();
    if rest.starts_with('(') {
        return true;
    }
    let value = match rest.strip_prefix(['=', ':']) {
        Some(value) if !value.starts_with(['=', '>']) => value.trim_start(),
        _ => return false,
    };
    ["function", "async", "class"]
        .iter()
        .any(|word| starts_with_word(value, word))
        || is_arrow(value)
}

fn starts_with_word(text: &str, word: &str) -> bool {
    text.strip_prefix(word)
        .is_some_and(|rest| !rest.chars().next().is_some_and(is_identifier_part))
}

/// True when `text` starts with an arrow function: one identifier or a parenthesized parameter
/// list (matched within [`ARROW_SCAN`] characters), then `=>`.
fn is_arrow(text: &str) -> bool {
    let after_params = if let Some(inner) = text.strip_prefix('(') {
        let mut depth = 1usize;
        let mut close = None;
        for (at, c) in inner.char_indices().take(ARROW_SCAN) {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(at);
                        break;
                    }
                }
                _ => {}
            }
        }
        match close {
            Some(at) => &inner[at + 1..],
            None => return false,
        }
    } else {
        let end = text
            .char_indices()
            .find(|&(_, c)| !is_identifier_part(c))
            .map_or(text.len(), |(at, _)| at);
        if end == 0 {
            return false;
        }
        &text[end..]
    };
    after_params.trim_start().starts_with("=>")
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
    fn function_names_against_parameters_and_variables() {
        // After `s` in `function s(e,t,s){`, `run(e){`, `o=t=>`, `o=(t,n)=>`, `f:function`.
        assert!(declares_function("(e,t,s){"));
        assert!(declares_function("(e){return q(e)}"));
        assert!(declares_function("=t=>{t.x()}"));
        assert!(declares_function("= (t, n) => t + n"));
        assert!(declares_function(":function(){}"));
        assert!(declares_function("=async()=>{}"));
        assert!(declares_function("=class{}"));
        // Parameters, variables, comparisons and property accesses.
        assert!(!declares_function("){return s.update()}"));
        assert!(!declares_function(",t){}"));
        assert!(!declares_function("=>s+1"));
        assert!(!declares_function("=r(e)+1;"));
        assert!(!declares_function("==1"));
        assert!(!declares_function(".update(e)"));
        assert!(!declares_function("=functional"));
        assert!(!declares_function("=(a+b)*2"));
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
