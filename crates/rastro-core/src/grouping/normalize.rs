//! Normalizations of contract §5: exception messages, JavaScript source paths and context lines,
//! and Java class and method names. Every function is pure and deterministic.

use std::sync::LazyLock;

use regex::Regex;

/// A message normalization: what it matches and its placeholder.
struct Replacement {
    pattern: Regex,
    placeholder: &'static str,
}

fn replacement(pattern: &str, placeholder: &'static str) -> Replacement {
    Replacement {
        pattern: Regex::new(pattern).expect("valid built-in pattern"),
        placeholder,
    }
}

/// Message normalizations in the order they apply. URLs go before e-mail addresses so that a
/// `user@host` inside a URL stays part of the URL; ISO dates go before hexadecimal runs and
/// numbers, and numbers go last because every other value contains digits. Single quotes only
/// open a string after a non-word character, so the apostrophe of `can't` is not a quote.
static MESSAGE_REPLACEMENTS: LazyLock<Vec<Replacement>> = LazyLock::new(|| {
    vec![
        replacement(
            r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
            "<uuid>",
        ),
        replacement(r#"\b[a-zA-Z][a-zA-Z0-9+.-]*://[^\s"'<>`]+"#, "<url>"),
        replacement(
            r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+\b",
            "<email>",
        ),
        replacement(
            r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:[.,]\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?",
            "<date>",
        ),
        replacement(r#""[^"\n]*"|(?:^|\B)'[^'\n]*'|`[^`\n]*`"#, "<str>"),
        replacement(r"\b(?:0[xX][0-9a-fA-F]+|[0-9a-fA-F]{8,})\b", "<hex>"),
        replacement(r"\d+(?:\.\d+)*", "<n>"),
    ]
});

/// Hash segments of a file name: `-` or `.` followed by 8 or more lowercase hex digits, ending
/// at the next `-`, `.` or the end of the name.
static FILE_HASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[.-][0-9a-f]{8,}([.-]|$)").expect("valid built-in pattern"));

static WHITESPACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("valid built-in pattern"));

/// Numeric suffix of a Java lambda method: `lambda$foo$0` → `lambda$foo`.
static LAMBDA_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(lambda\$.*?)\$\d+$").expect("valid built-in pattern"));

/// Suffixes of classes the compiler or R8 synthesizes; everything from them on is dropped.
const SYNTHETIC_CLASS_MARKERS: [&str; 2] = ["$$ExternalSynthetic", "$$Lambda"];

/// Prefixes stripped from a JavaScript source before its URL origin.
const SOURCE_SCHEMES: [&str; 2] = ["webpack://", "file://"];

/// The exception message with variable parts replaced by placeholders (§5, step 4): UUID →
/// `<uuid>`, URL → `<url>`, e-mail → `<email>`, ISO date → `<date>`, quoted string → `<str>`,
/// `0x…` or 8+ hex digits → `<hex>`, number → `<n>`. Surrounding whitespace is trimmed.
pub fn message(value: &str) -> String {
    let mut text = value.trim().to_owned();
    for Replacement {
        pattern,
        placeholder,
    } in MESSAGE_REPLACEMENTS.iter()
    {
        if pattern.is_match(&text) {
            text = pattern.replace_all(&text, *placeholder).into_owned();
        }
    }
    text
}

/// A JavaScript source path or file name (§5, step 2): without query or fragment, without the
/// `webpack://` and `file://` prefixes or the URL origin (`scheme://host[:port]`), without `./`
/// segments and leading `/`, and with hash segments removed from the file name.
pub fn js_source(source: &str) -> String {
    let end = source.find(['?', '#']).unwrap_or(source.len());
    let mut path = &source[..end];
    if let Some(rest) = SOURCE_SCHEMES
        .iter()
        .find_map(|scheme| path.strip_prefix(scheme))
    {
        path = rest;
    } else if let Some(scheme_end) = path.find("://") {
        let is_scheme = path[..scheme_end]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
        if is_scheme && scheme_end > 0 {
            let after = &path[scheme_end + 3..];
            path = after.find('/').map_or("", |slash| &after[slash..]);
        }
    }
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect();
    let Some((file, dirs)) = segments.split_last() else {
        return String::new();
    };
    let mut normalized = dirs.join("/");
    if !normalized.is_empty() {
        normalized.push('/');
    }
    normalized.push_str(&strip_file_hashes(file));
    normalized
}

/// Removes every hash segment of a file name; consecutive segments share their separator, so
/// the removal repeats until nothing changes.
fn strip_file_hashes(file: &str) -> String {
    let mut name = file.to_owned();
    loop {
        let next = FILE_HASH.replace_all(&name, "$1").into_owned();
        if next == name {
            return name;
        }
        name = next;
    }
}

/// A context line with whitespace runs collapsed to one space and trimmed.
pub fn context_line(line: &str) -> String {
    WHITESPACE.replace_all(line.trim(), " ").into_owned()
}

/// A Java class without synthetic suffixes (§5, step 2): from `$$ExternalSynthetic…` or
/// `$$Lambda…` on everything is dropped, and `$<n>` segments of anonymous classes are removed
/// (`Ledger$1$Row` → `Ledger$Row`).
pub fn java_module(module: &str) -> String {
    let end = SYNTHETIC_CLASS_MARKERS
        .iter()
        .filter_map(|marker| module.find(marker))
        .min()
        .unwrap_or(module.len());
    module[..end]
        .split('$')
        .filter(|segment| segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()))
        .collect::<Vec<_>>()
        .join("$")
}

/// A Java method without the numeric suffix of lambdas: `lambda$foo$0` → `lambda$foo`.
pub fn java_function(function: &str) -> String {
    LAMBDA_SUFFIX.replace(function, "$1").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_replaces_uuids() {
        assert_eq!(
            message("order 0193a1b0-0000-4000-8000-00000000AB01 not found"),
            "order <uuid> not found"
        );
    }

    #[test]
    fn message_replaces_hex_values() {
        assert_eq!(message("bad pointer 0x7ffe12"), "bad pointer <hex>");
        assert_eq!(
            message("commit deadbeefcafe missing"),
            "commit <hex> missing"
        );
        // Fewer than 8 hex digits without `0x` is not a hex value.
        assert_eq!(message("token abcdef"), "token abcdef");
    }

    #[test]
    fn message_replaces_emails() {
        assert_eq!(
            message("no account for ana.perez+test@mail.example.com"),
            "no account for <email>"
        );
    }

    #[test]
    fn message_replaces_urls() {
        assert_eq!(
            message("fetch failed: https://api.example/v2/notes?id=7&x=y (offline)"),
            "fetch failed: <url> (offline)"
        );
        assert_eq!(
            message("cannot reach ftp://user@files.example/a"),
            "cannot reach <url>"
        );
    }

    #[test]
    fn message_replaces_iso_dates() {
        assert_eq!(
            message("expired at 2026-12-01T10:15:30.250Z"),
            "expired at <date>"
        );
        assert_eq!(message("due 2026-12-18"), "due <date>");
        assert_eq!(
            message("at 2026-12-01 10:15:30+01:00 sharp"),
            "at <date> sharp"
        );
    }

    #[test]
    fn message_replaces_quoted_strings() {
        assert_eq!(
            message(r#"Cannot read properties of undefined (reading 'items')"#),
            "Cannot read properties of undefined (reading <str>)"
        );
        assert_eq!(message(r#"unknown key "total""#), "unknown key <str>");
        assert_eq!(message("bad `cart.id`"), "bad <str>");
        // An apostrophe inside a word does not open a string.
        assert_eq!(message("can't parse it"), "can't parse it");
    }

    #[test]
    fn message_replaces_numbers() {
        assert_eq!(
            message("failed to render note 42 after 3.5 s"),
            "failed to render note <n> after <n> s"
        );
        assert_eq!(message("  Invalid array length  "), "Invalid array length");
    }

    #[test]
    fn message_variants_collapse() {
        let a = message("account 12 of ana@x.example: balance -30 below 0 at 2026-01-02");
        let b = message("account 977 of bo@y.example: balance -1 below 0 at 2027-11-30");
        assert_eq!(a, b);
    }

    #[test]
    fn js_source_strips_origin_query_and_prefixes() {
        assert_eq!(
            js_source("https://shop.example:8443/assets/app.min.js?v=3#top"),
            "assets/app.min.js"
        );
        assert_eq!(js_source("webpack:///./src/cart.js"), "src/cart.js");
        assert_eq!(
            js_source("webpack://shop/./src/cart.js"),
            "shop/src/cart.js"
        );
        assert_eq!(
            js_source("file:///home/ana/app/src/cart.js"),
            "home/ana/app/src/cart.js"
        );
        assert_eq!(js_source("./src/cart.js"), "src/cart.js");
        assert_eq!(js_source("src/cart.js"), "src/cart.js");
        assert_eq!(js_source(""), "");
    }

    #[test]
    fn js_source_removes_hash_segments_from_the_file_name() {
        assert_eq!(
            js_source("https://notes.example/assets/index-8d1e0b7c.js"),
            "assets/index.js"
        );
        assert_eq!(
            js_source("static/js/main.3f2a9b1c4d.chunk.js"),
            "static/js/main.chunk.js"
        );
        assert_eq!(js_source("app-aaaaaaaa-bbbbbbbb.js"), "app.js");
        // Short or non-hex segments stay, and directories are not touched.
        assert_eq!(js_source("app-1234.js"), "app-1234.js");
        assert_eq!(js_source("v-deadbeef12/app.js"), "v-deadbeef12/app.js");
    }

    #[test]
    fn context_line_collapses_whitespace() {
        assert_eq!(
            context_line("\t  return   cart.items\t.push(item.id);  "),
            "return cart.items .push(item.id);"
        );
    }

    #[test]
    fn java_module_drops_synthetic_suffixes() {
        assert_eq!(
            java_module("dev.rastro.ledger.Ledger$$ExternalSyntheticLambda0"),
            "dev.rastro.ledger.Ledger"
        );
        assert_eq!(
            java_module("dev.rastro.ledger.Ledger$$Lambda$14/0x0000000800c03000"),
            "dev.rastro.ledger.Ledger"
        );
        assert_eq!(
            java_module("dev.rastro.ledger.Audit$1"),
            "dev.rastro.ledger.Audit"
        );
        assert_eq!(
            java_module("dev.rastro.ledger.Audit$2$Row"),
            "dev.rastro.ledger.Audit$Row"
        );
        assert_eq!(
            java_module("dev.rastro.ledger.Ledger$Entry"),
            "dev.rastro.ledger.Ledger$Entry"
        );
    }

    #[test]
    fn java_function_drops_lambda_suffixes() {
        assert_eq!(java_function("lambda$transfer$0"), "lambda$transfer");
        assert_eq!(java_function("lambda$static$12"), "lambda$static");
        assert_eq!(java_function("transfer"), "transfer");
        assert_eq!(java_function("access$000"), "access$000");
    }
}
