//! Symbolication of `$exception` events (contract §4): every raw stack trace becomes a resolved
//! one (§4.4). JavaScript frames resolve against the symbol store; JVM frames and every other
//! platform pass through unresolved with `unsupported_platform` until the R8 resolver exists.

pub mod js;
pub mod store;

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::event::{
    CustomFrame, ExceptionEvent, FrameLang, JavaFrame, JsFrame, RawFrame, ResolvedFrame, Stacktrace,
};
pub use store::{
    CacheStats, CorruptSymbolSet, DEFAULT_CACHE_BYTES, SymbolKey, SymbolSet, SymbolStore,
    filename_id,
};

/// `resolve_failure` when the symbol set of a frame is not in the store.
pub const MISSING_SYMBOL_SET: &str = "missing_symbol_set";
/// `resolve_failure` of frames of platforms rastro does not resolve (yet).
pub const UNSUPPORTED_PLATFORM: &str = "unsupported_platform";

/// Replaces every raw stack trace of `event` with its resolved frames. Stack traces that arrive
/// already resolved are kept.
///
/// An error means a symbol set is present but unusable: the whole event is dead with reason
/// `corrupt_symbol_set` and `event` must not be ingested (it may be partly rewritten).
pub fn symbolicate_event(
    event: &mut ExceptionEvent,
    store: &SymbolStore,
) -> Result<(), CorruptSymbolSet> {
    // One lookup per symbol set and event, even with the cache disabled.
    let mut sets: HashMap<String, Option<Arc<SymbolSet>>> = HashMap::new();
    for exception in &mut event.properties.exception_list {
        if let Some(Stacktrace::Raw { frames }) = &exception.stacktrace {
            let resolved = resolve_frames(frames, store, &mut sets)?;
            exception.stacktrace = Some(Stacktrace::Resolved { frames: resolved });
        }
    }
    Ok(())
}

/// Resolves raw frames in order; the output keeps the outermost→innermost order.
fn resolve_frames(
    frames: &[RawFrame],
    store: &SymbolStore,
    sets: &mut HashMap<String, Option<Arc<SymbolSet>>>,
) -> Result<Vec<ResolvedFrame>, CorruptSymbolSet> {
    let mut out = Vec::with_capacity(frames.len());
    for (raw_index, frame) in frames.iter().enumerate() {
        out.push(match frame {
            RawFrame::JavaScript(frame) => resolve_js(frame, raw_index, store, sets)?,
            RawFrame::Java(frame) => java_unresolved(frame, raw_index),
            RawFrame::Custom(frame) => custom_unresolved(frame, raw_index),
            RawFrame::Unknown(fields) => unknown_unresolved(fields, raw_index),
        });
    }
    Ok(out)
}

fn resolve_js(
    frame: &JsFrame,
    raw_index: usize,
    store: &SymbolStore,
    sets: &mut HashMap<String, Option<Arc<SymbolSet>>>,
) -> Result<ResolvedFrame, CorruptSymbolSet> {
    let id = match (&frame.chunk_id, &frame.filename) {
        (Some(chunk_id), _) => chunk_id.clone(),
        (None, Some(filename)) => filename_id(filename),
        (None, None) => return Ok(js::unresolved(frame, raw_index, MISSING_SYMBOL_SET)),
    };
    let set = match sets.get(&id) {
        Some(set) => set.clone(),
        None => {
            let set = store.js(&id)?;
            sets.insert(id, set.clone());
            set
        }
    };
    Ok(match set.as_deref() {
        Some(SymbolSet::Js(symbols)) => js::resolve(frame, raw_index, symbols),
        None => js::unresolved(frame, raw_index, MISSING_SYMBOL_SET),
    })
}

fn java_unresolved(frame: &JavaFrame, raw_index: usize) -> ResolvedFrame {
    ResolvedFrame {
        raw_index,
        lang: FrameLang::Java,
        resolved: false,
        resolve_failure: Some(UNSUPPORTED_PLATFORM.to_owned()),
        in_app: frame.in_app,
        mangled_name: frame.function.clone().unwrap_or_default(),
        resolved_name: None,
        source: frame.filename.clone(),
        line: frame.lineno,
        column: None,
        module: frame.module.clone(),
        context_line: None,
        synthetic: frame.synthetic,
    }
}

fn custom_unresolved(frame: &CustomFrame, raw_index: usize) -> ResolvedFrame {
    ResolvedFrame {
        raw_index,
        lang: FrameLang::Unknown,
        resolved: false,
        resolve_failure: Some(UNSUPPORTED_PLATFORM.to_owned()),
        in_app: frame.in_app,
        mangled_name: frame.function.clone().unwrap_or_default(),
        resolved_name: None,
        source: frame.filename.clone(),
        line: frame.lineno,
        column: frame.colno,
        module: frame.module.clone(),
        context_line: None,
        synthetic: frame.synthetic,
    }
}

/// A frame of an unrecognized platform: the documented fields are read when they have the
/// expected type and ignored otherwise.
fn unknown_unresolved(fields: &Map<String, Value>, raw_index: usize) -> ResolvedFrame {
    let string = |key: &str| fields.get(key).and_then(Value::as_str).map(str::to_owned);
    let number = |key: &str| {
        fields
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    let flag =
        |key: &str, default: bool| fields.get(key).and_then(Value::as_bool).unwrap_or(default);
    ResolvedFrame {
        raw_index,
        lang: FrameLang::Unknown,
        resolved: false,
        resolve_failure: Some(UNSUPPORTED_PLATFORM.to_owned()),
        in_app: flag("in_app", true),
        mangled_name: string("function").unwrap_or_default(),
        resolved_name: None,
        source: string("filename"),
        line: number("lineno"),
        column: number("colno"),
        module: string("module"),
        context_line: None,
        synthetic: flag("synthetic", false),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::event::parse_event;

    /// Hand-written map of `app.min.js` with two sources. `r` is `addItem` of `src/cart.js`
    /// and `n` is `noop` of `node_modules/lib/util.js`. Segments (generated column → source,
    /// original line:column, name): 11→0 0:7, 20→0 0:16 addItem, 27→0 1:2, 34→0 1:9 cart,
    /// 42→0 1:20 push, 53→1 0:7, 62→1 0:16 noop, 67→1 1:2, 74→1 1:9 x.
    const MAP: &str = r#"{"version":3,"file":"app.min.js",
        "sources":["src/cart.js","node_modules/lib/util.js"],
        "sourcesContent":["export function addItem(cart, item) {\n  return cart.items.push(item.id);\n}\n",
                          "export function noop(x) {\n  return x.y;\n}\n"],
        "names":["addItem","cart","push","noop","x"],
        "mappings":"WAAO,SAASA,OACd,OAAOC,QAAWC,WCDb,SAASC,KACd,OAAOC"}"#;

    /// `🔥` takes two UTF-16 units, so every column after it is one more than its char index.
    /// The `return` at column 27 also starts with `r`, which the name walk must skip.
    const MINIFIED: &str =
        "var s=\"🔥\";function r(t,e){return t.items.push(e.id)}function n(o){return o.y}";

    const CHUNK: &str = "5c2e4f9a-7b1d-4e3a-9c0f-1a2b3c4d5e6f";
    const URL: &str = "https://shop.example/assets/app.min.js";

    /// A fresh store directory under the system temp dir.
    fn store_dir(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rastro-symbols-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("js")).expect("create store dir");
        dir
    }

    fn put(dir: &Path, id: &str, map: &str, minified: &str) {
        std::fs::write(dir.join("js").join(format!("{id}.map")), map).expect("write map");
        std::fs::write(dir.join("js").join(format!("{id}.min.js")), minified).expect("write js");
    }

    /// An event with one exception whose frames are the given JSON objects.
    fn event(frames: &str) -> ExceptionEvent {
        let text = format!(
            r#"{{"event":"$exception","distinct_id":"u","uuid":"0193a1b0-0000-4000-8000-000000000001",
                "properties":{{"$rastro_seq":7,"$exception_list":[{{"type":"TypeError","value":"x",
                "stacktrace":{{"type":"raw","frames":[{frames}]}}}}]}}}}"#
        );
        parse_event(text.as_bytes()).expect("valid event")
    }

    fn frames(event: &ExceptionEvent) -> &[ResolvedFrame] {
        match &event.properties.exception_list[0].stacktrace {
            Some(Stacktrace::Resolved { frames }) => frames,
            other => panic!("expected resolved frames, got {other:?}"),
        }
    }

    fn js_frame(function: &str, colno: u32, id: Option<&str>) -> String {
        let chunk = id.map_or(String::new(), |id| format!(r#","chunk_id":"{id}""#));
        format!(
            r#"{{"platform":"web:javascript","filename":"{URL}?v=3","function":"{function}","lineno":1,"colno":{colno}{chunk}}}"#
        )
    }

    fn symbolicated(dir: &Path, frames_json: &str) -> ExceptionEvent {
        let store = SymbolStore::new(dir, DEFAULT_CACHE_BYTES);
        let mut e = event(frames_json);
        symbolicate_event(&mut e, &store).expect("no corrupt symbol set");
        e
    }

    #[test]
    fn resolves_line_column_function_and_context_by_chunk_id() {
        let dir = store_dir("chunk");
        put(&dir, CHUNK, MAP, MINIFIED);
        // Column 43 (base 1) is `push` at generated column 42.
        let e = symbolicated(&dir, &js_frame("Object.r", 43, Some(CHUNK)));
        let frame = &frames(&e)[0];
        assert_eq!(
            frame,
            &ResolvedFrame {
                raw_index: 0,
                lang: FrameLang::JavaScript,
                resolved: true,
                resolve_failure: None,
                in_app: true,
                mangled_name: "Object.r".into(),
                resolved_name: Some("addItem".into()),
                source: Some("src/cart.js".into()),
                line: Some(2),
                column: Some(21),
                module: None,
                context_line: Some("  return cart.items.push(item.id);".into()),
                synthetic: false,
            }
        );
        let json = serde_json::to_value(frame).expect("serializes");
        let mut keys: Vec<&str> = json
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        let mut expected = vec![
            "raw_index",
            "lang",
            "resolved",
            "resolve_failure",
            "in_app",
            "mangled_name",
            "resolved_name",
            "source",
            "line",
            "column",
            "module",
            "context_line",
            "synthetic",
        ];
        keys.sort_unstable();
        expected.sort_unstable();
        assert_eq!(keys, expected);
        assert_eq!(json["lang"], "javascript");
        assert_eq!(json["module"], Value::Null);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_by_filename_hash_without_chunk_id() {
        let dir = store_dir("filename");
        put(&dir, &filename_id(URL), MAP, MINIFIED);
        // Column 75 is `o` at generated column 74, inside `n`.
        let e = symbolicated(&dir, &js_frame("n", 75, None));
        let frame = &frames(&e)[0];
        assert!(frame.resolved);
        assert_eq!(frame.source.as_deref(), Some("node_modules/lib/util.js"));
        assert_eq!((frame.line, frame.column), (Some(2), Some(10)));
        assert_eq!(frame.resolved_name.as_deref(), Some("noop"));
        assert_eq!(frame.context_line.as_deref(), Some("  return x.y;"));
        assert!(!frame.in_app, "node_modules/ is never in app");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frames_keep_order_and_raw_index() {
        let dir = store_dir("order");
        put(&dir, CHUNK, MAP, MINIFIED);
        let e = symbolicated(
            &dir,
            &format!(
                "{},{},{}",
                js_frame("n", 75, Some(CHUNK)),
                r#"{"platform":"java","module":"a.b","function":"c","lineno":4}"#,
                js_frame("r", 43, Some(CHUNK)),
            ),
        );
        let out = frames(&e);
        assert_eq!(out.len(), 3);
        assert_eq!(
            out.iter().map(|f| f.raw_index).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert_eq!(out[0].resolved_name.as_deref(), Some("noop"));
        assert_eq!(out[1].lang, FrameLang::Java);
        assert!(!out[1].resolved);
        assert_eq!(
            out[1].resolve_failure.as_deref(),
            Some(UNSUPPORTED_PLATFORM)
        );
        assert_eq!(out[1].module.as_deref(), Some("a.b"));
        assert_eq!(out[1].column, None);
        assert_eq!(out[2].resolved_name.as_deref(), Some("addItem"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_symbol_set_leaves_the_frame_unresolved() {
        let dir = store_dir("missing");
        let e = symbolicated(&dir, &js_frame("r", 43, Some("absent")));
        let frame = &frames(&e)[0];
        assert!(!frame.resolved);
        assert_eq!(frame.resolve_failure.as_deref(), Some(MISSING_SYMBOL_SET));
        assert_eq!(frame.mangled_name, "r");
        assert_eq!(frame.resolved_name, None);
        assert_eq!(frame.context_line, None);
        // Measurement properties survive symbolication.
        assert_eq!(e.properties.extra["$rastro_seq"], 7);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_symbol_set_makes_the_event_dead() {
        let dir = store_dir("corrupt");
        put(&dir, CHUNK, r#"{"version":3,"sources":[]}"#, MINIFIED);
        let store = SymbolStore::new(&dir, DEFAULT_CACHE_BYTES);
        let mut e = event(&js_frame("r", 43, Some(CHUNK)));
        let error = symbolicate_event(&mut e, &store).expect_err("mappings is missing");
        assert!(
            matches!(error, CorruptSymbolSet::SourceMap { .. }),
            "{error}"
        );
        // Not cached: once fixed, the same store resolves it.
        put(&dir, CHUNK, MAP, MINIFIED);
        let mut e = event(&js_frame("r", 43, Some(CHUNK)));
        symbolicate_event(&mut e, &store).expect("fixed");
        assert!(frames(&e)[0].resolved);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ignore_list_clears_in_app() {
        let dir = store_dir("ignore");
        let map = MAP.replace(r#""file":"#, r#""ignoreList":[0],"file":"#);
        put(&dir, CHUNK, &map, MINIFIED);
        let e = symbolicated(&dir, &js_frame("r", 43, Some(CHUNK)));
        assert!(!frames(&e)[0].in_app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn name_falls_back_without_minified_file() {
        let dir = store_dir("nomin");
        std::fs::write(dir.join("js").join(format!("{CHUNK}.map")), MAP).expect("write map");
        let e = symbolicated(&dir, &js_frame("r", 43, Some(CHUNK)));
        let frame = &frames(&e)[0];
        assert!(frame.resolved);
        // Name of the mapping at the frame position.
        assert_eq!(frame.resolved_name.as_deref(), Some("push"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frames_without_position_are_unresolved() {
        let dir = store_dir("nopos");
        put(&dir, CHUNK, MAP, MINIFIED);
        let e = symbolicated(
            &dir,
            &format!(
                r#"{{"platform":"javascript","function":"r","lineno":0,"colno":3,"chunk_id":"{CHUNK}"}}"#
            ),
        );
        assert_eq!(
            frames(&e)[0].resolve_failure.as_deref(),
            Some(js::MISSING_POSITION)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_capacity_cache_retains_nothing() {
        let dir = store_dir("nocache");
        put(&dir, CHUNK, MAP, MINIFIED);
        let store = SymbolStore::new(&dir, 0);
        assert!(store.js(CHUNK).expect("readable").is_some());
        assert!(store.js("absent").expect("readable").is_none());
        let stats = store.stats();
        assert_eq!((stats.bytes, stats.entries), (0, 0));
        // Every query reads the disk again: a removed set and a new one are seen at once.
        std::fs::remove_file(dir.join("js").join(format!("{CHUNK}.map"))).expect("remove");
        put(&dir, "absent", MAP, MINIFIED);
        assert!(store.js(CHUNK).expect("readable").is_none());
        assert!(store.js("absent").expect("readable").is_some());
        let stats = store.stats();
        assert_eq!((stats.hits, stats.misses), (0, 4));
        assert_eq!((stats.bytes, stats.entries), (0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_counts_hits_and_remembers_absent_sets() {
        let dir = store_dir("cache");
        put(&dir, CHUNK, MAP, MINIFIED);
        let store = SymbolStore::new(&dir, DEFAULT_CACHE_BYTES);
        let first = store.js(CHUNK).expect("readable").expect("present");
        let again = store.js(CHUNK).expect("readable").expect("present");
        assert!(Arc::ptr_eq(&first, &again));
        assert!(store.js("absent").expect("readable").is_none());
        put(&dir, "absent", MAP, MINIFIED);
        // Still absent for the negative TTL.
        assert!(store.js("absent").expect("readable").is_none());
        let stats = store.stats();
        assert_eq!((stats.hits, stats.misses), (2, 2));
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.bytes, first.approx_bytes() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_respects_its_byte_capacity() {
        let dir = store_dir("capacity");
        put(&dir, "a", MAP, MINIFIED);
        put(&dir, "b", MAP, MINIFIED);
        let one = SymbolStore::new(&dir, DEFAULT_CACHE_BYTES)
            .js("a")
            .expect("readable")
            .expect("present")
            .approx_bytes() as u64;
        // Room for one parsed set, not for two.
        let store = SymbolStore::new(&dir, one + one / 2);
        for _ in 0..3 {
            store.js("a").expect("readable");
            store.js("b").expect("readable");
        }
        let stats = store.stats();
        assert!(stats.bytes <= one + one / 2, "{stats:?}");
        assert!(stats.entries <= 1, "{stats:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
