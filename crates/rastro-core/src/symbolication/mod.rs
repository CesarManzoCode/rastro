//! Symbolication of `$exception` events (contract §4): every raw stack trace becomes a resolved
//! one (§4.4). JavaScript frames resolve against their source map and JVM frames against their
//! R8 mapping, both from the symbol store; every other platform passes through unresolved with
//! `unsupported_platform`.

pub mod js;
mod scope;
pub mod store;

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::event::{
    CustomFrame, ExceptionEvent, FrameLang, JavaFrame, JsFrame, RawFrame, ResolvedFrame, Stacktrace,
};
use crate::r8::retrace::{self, FrameContext, Retraced};
pub use store::{
    CacheStats, CorruptSymbolSet, DEFAULT_CACHE_BYTES, SymbolKey, SymbolSet, SymbolStore,
    WarningSink, filename_id,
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
    let mut sets = Sets::new();
    for exception in &mut event.properties.exception_list {
        if let Some(Stacktrace::Raw { frames }) = &exception.stacktrace {
            let thrown = thrown_type(&exception.exception_type, exception.module.as_deref());
            let resolved = resolve_frames(frames, &thrown, store, &mut sets)?;
            exception.stacktrace = Some(Stacktrace::Resolved { frames: resolved });
        }
    }
    Ok(())
}

/// Symbol sets already looked up while symbolicating one event.
type Sets = HashMap<SymbolKey, Option<Arc<SymbolSet>>>;

/// Qualified name of the thrown type: `type` when it has a package, else `module.type`.
fn thrown_type(exception_type: &str, module: Option<&str>) -> String {
    match module {
        Some(module) if !module.is_empty() && !exception_type.contains('.') => {
            format!("{module}.{exception_type}")
        }
        _ => exception_type.to_owned(),
    }
}

/// Resolves the raw frames of one stack trace (outermost first) of an exception of qualified
/// type `thrown`. The output keeps the outermost→innermost order; a raw frame can give several
/// frames (inlining) or none (synthesized frames, outlines).
fn resolve_frames(
    frames: &[RawFrame],
    thrown: &str,
    store: &SymbolStore,
    sets: &mut Sets,
) -> Result<Vec<ResolvedFrame>, CorruptSymbolSet> {
    let mut resolved: Vec<Vec<ResolvedFrame>> = vec![Vec::new(); frames.len()];
    // Innermost first, so that an outline frame hands its position to its call site.
    let mut outline_position: Option<u32> = None;
    for (raw_index, frame) in frames.iter().enumerate().rev() {
        let carried = outline_position.take();
        resolved[raw_index] = match frame {
            RawFrame::JavaScript(frame) => vec![resolve_js(frame, raw_index, store, sets)?],
            RawFrame::Java(frame) => {
                let context = FrameContext {
                    thrown: (raw_index + 1 == frames.len()).then_some(thrown),
                    outline_position: carried,
                };
                let retraced = resolve_java(frame, raw_index, context, store, sets)?;
                outline_position = retraced.outline_position;
                retraced.frames
            }
            RawFrame::Custom(frame) => vec![custom_unresolved(frame, raw_index)],
            RawFrame::Unknown(fields) => vec![unknown_unresolved(fields, raw_index)],
        };
    }
    Ok(resolved.into_iter().flatten().collect())
}

/// The symbol set for `key`, looked up in the store once per event.
fn lookup(
    store: &SymbolStore,
    sets: &mut Sets,
    key: SymbolKey,
) -> Result<Option<Arc<SymbolSet>>, CorruptSymbolSet> {
    if let Some(set) = sets.get(&key) {
        return Ok(set.clone());
    }
    let set = store.get(&key)?;
    sets.insert(key, set.clone());
    Ok(set)
}

fn resolve_js(
    frame: &JsFrame,
    raw_index: usize,
    store: &SymbolStore,
    sets: &mut Sets,
) -> Result<ResolvedFrame, CorruptSymbolSet> {
    let id = match (&frame.chunk_id, &frame.filename) {
        (Some(chunk_id), _) => chunk_id.clone(),
        (None, Some(filename)) => filename_id(filename),
        (None, None) => return Ok(js::unresolved(frame, raw_index, MISSING_SYMBOL_SET)),
    };
    Ok(match lookup(store, sets, SymbolKey::js(id))?.as_deref() {
        Some(SymbolSet::Js(symbols)) => js::resolve(frame, raw_index, symbols),
        _ => js::unresolved(frame, raw_index, MISSING_SYMBOL_SET),
    })
}

/// A Java frame against the R8 mapping of its `map_id` (or `r8-map-id-<hex>` file name).
fn resolve_java(
    frame: &JavaFrame,
    raw_index: usize,
    context: FrameContext<'_>,
    store: &SymbolStore,
    sets: &mut Sets,
) -> Result<Retraced, CorruptSymbolSet> {
    let missing = || Retraced::single(retrace::unresolved(frame, raw_index, MISSING_SYMBOL_SET));
    let Some(map_id) = frame.effective_map_id() else {
        return Ok(missing());
    };
    Ok(
        match lookup(store, sets, SymbolKey::jvm(map_id))?.as_deref() {
            Some(SymbolSet::Jvm(mapping)) => retrace::retrace(frame, raw_index, mapping, context),
            _ => missing(),
        },
    )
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

    use std::sync::Mutex;

    use super::*;
    use crate::event::parse_event;
    use crate::r8::tests::{REAL_MAP_ID, REAL_MAPPING};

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
        // No `map_id` and no `r8-map-id-` file name: no mapping to look up.
        assert_eq!(out[1].resolve_failure.as_deref(), Some(MISSING_SYMBOL_SET));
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

    /// `run` keeps its name in the minified code, so its mapping (9→0 0:9) has no name;
    /// `q` (23→0 1:9) is the renamed callee `quote`.
    const KEPT_MAP: &str = r#"{"version":3,"sources":["src/a.js"],
        "sourcesContent":["function run(e) {\n  return quote(e);\n}\n"],
        "names":["quote"],"mappings":"SAAS,OACP,OAAOA"}"#;
    const KEPT_MINIFIED: &str = "function run(e){return q(e)}";

    #[test]
    fn kept_names_and_anonymous_functions() {
        let dir = store_dir("kept");
        put(&dir, CHUNK, KEPT_MAP, KEPT_MINIFIED);
        // Column 24 is the call to `q`: the walk finds `run` as written, not the callee.
        let e = symbolicated(&dir, &js_frame("Object.run", 24, Some(CHUNK)));
        assert_eq!(frames(&e)[0].resolved_name.as_deref(), Some("run"));
        // An `<anonymous>` frame takes the function around its original position in
        // `sourcesContent`, not the callee named by the mapping at the frame.
        let e = symbolicated(&dir, &js_frame("<anonymous>", 24, Some(CHUNK)));
        let frame = &frames(&e)[0];
        assert!(frame.resolved);
        assert_eq!(frame.resolved_name.as_deref(), Some("run"));
        assert_eq!((frame.line, frame.column), (Some(2), Some(10)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Terser names `pushChanges` and its parameter `store` both `s`. Segments: 9→0:9
    /// pushChanges, 15→0:36 store, 18→1:2, 25→1:9 store, 34→1:22 device.
    const SHADOW_MAP: &str = r#"{"version":3,"sources":["src/sync.js"],
        "sourcesContent":["function pushChanges(device, queue, store) {\n  return store.update(device);\n}\n"],
        "names":["pushChanges","store","device"],"mappings":"SAASA,MAA2BC,GAClC,OAAOA,SAAaC"}"#;
    const SHADOW_MINIFIED: &str = "function s(e,t,s){return s.update(e)}";

    #[test]
    fn name_walk_skips_parameters_with_the_function_name() {
        let dir = store_dir("shadow");
        put(&dir, CHUNK, SHADOW_MAP, SHADOW_MINIFIED);
        let e = symbolicated(&dir, &js_frame("s", 35, Some(CHUNK)));
        let frame = &frames(&e)[0];
        assert_eq!((frame.line, frame.column), (Some(2), Some(23)));
        assert_eq!(frame.resolved_name.as_deref(), Some("pushChanges"));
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

    fn put_jvm(dir: &Path, map_id: &str, mapping: &str) {
        let jvm = dir.join("jvm");
        std::fs::create_dir_all(&jvm).expect("create jvm dir");
        std::fs::write(jvm.join(format!("{map_id}.txt")), mapping).expect("write mapping");
    }

    fn java_frame(module: &str, function: &str, lineno: u32, map_id: &str) -> String {
        format!(
            r#"{{"platform":"java","module":"{module}","function":"{function}","filename":"r8-map-id-{map_id}","lineno":{lineno}}}"#
        )
    }

    /// An event whose exceptions are `(type, module, comma-separated frames)`.
    fn java_event(exceptions: &[(&str, Option<&str>, String)]) -> ExceptionEvent {
        let list: Vec<String> = exceptions
            .iter()
            .map(|(exception_type, module, frames)| {
                let module = module.map_or(String::new(), |m| format!(r#","module":"{m}""#));
                format!(
                    r#"{{"type":"{exception_type}","value":"x"{module},"stacktrace":{{"type":"raw","frames":[{frames}]}}}}"#
                )
            })
            .collect();
        let text = format!(
            r#"{{"event":"$exception","distinct_id":"u","uuid":"0193a1b0-0000-4000-8000-000000000002",
                "properties":{{"$exception_list":[{}]}}}}"#,
            list.join(",")
        );
        parse_event(text.as_bytes()).expect("valid event")
    }

    fn frames_at(event: &ExceptionEvent, index: usize) -> &[ResolvedFrame] {
        match &event.properties.exception_list[index].stacktrace {
            Some(Stacktrace::Resolved { frames }) => frames,
            other => panic!("expected resolved frames, got {other:?}"),
        }
    }

    /// `(raw_index, module, resolved_name, source, line)` of each frame.
    fn jvm_view(frames: &[ResolvedFrame]) -> Vec<(usize, &str, &str, &str, Option<u32>)> {
        frames
            .iter()
            .map(|f| {
                (
                    f.raw_index,
                    f.module.as_deref().unwrap_or_default(),
                    f.resolved_name.as_deref().unwrap_or_default(),
                    f.source.as_deref().unwrap_or_default(),
                    f.line,
                )
            })
            .collect()
    }

    #[test]
    fn real_r8_stack_retraces_with_inline_frames() {
        let dir = store_dir("r8-real");
        put_jvm(&dir, REAL_MAP_ID, REAL_MAPPING);
        // Outermost first: `main(:1)`, `a(:2)`, then `a(:1)` three times.
        let raw = [
            java_frame("app.Main", "main", 1, REAL_MAP_ID),
            java_frame("app.Main", "a", 2, REAL_MAP_ID),
            java_frame("app.Main", "a", 1, REAL_MAP_ID),
            java_frame("app.Main", "a", 1, REAL_MAP_ID),
            java_frame("app.Main", "a", 1, REAL_MAP_ID),
        ];
        let e = symbolicated(&dir, &raw.join(","));
        let out = frames(&e);
        assert_eq!(
            jvm_view(out),
            vec![
                (0, "app.Main", "main", "Main.java", Some(5)),
                (1, "app.Main", "lambda$main$0", "Main.java", Some(5)),
                (1, "app.Main", "helper", "Main.java", Some(4)),
                (2, "app.Main", "depth", "Main.java", Some(3)),
                (3, "app.Main", "depth", "Main.java", Some(3)),
                (4, "app.Main", "depth", "Main.java", Some(3)),
            ]
        );
        for frame in out {
            assert_eq!(frame.lang, FrameLang::Java);
            assert!(frame.resolved);
            assert_eq!(frame.resolve_failure, None);
            assert_eq!(frame.column, None);
            assert_eq!(frame.context_line, None);
        }
        assert_eq!(out[1].mangled_name, "a");
        let json = serde_json::to_value(&out[1]).expect("serializes");
        assert_eq!(json["lang"], "java");
        assert_eq!(json["column"], Value::Null);
        assert_eq!(json["module"], "app.Main");
        assert_eq!(json["source"], "Main.java");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn java_frames_use_map_id_or_report_a_missing_mapping() {
        let dir = store_dir("r8-map-id");
        put_jvm(&dir, REAL_MAP_ID, REAL_MAPPING);
        let e = symbolicated(
            &dir,
            &format!(
                r#"{{"platform":"java","module":"app.Main","function":"a","filename":"SourceFile","lineno":1,"map_id":"{REAL_MAP_ID}"}},
                   {}"#,
                java_frame("app.Main", "a", 1, "0abc")
            ),
        );
        let out = frames(&e);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].resolved_name.as_deref(), Some("depth"));
        assert!(!out[1].resolved);
        assert_eq!(out[1].resolve_failure.as_deref(), Some(MISSING_SYMBOL_SET));
        assert_eq!(out[1].module.as_deref(), Some("app.Main"));
        assert_eq!(out[1].source.as_deref(), Some("r8-map-id-0abc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_r8_mapping_makes_the_event_dead() {
        let dir = store_dir("r8-corrupt");
        put_jvm(
            &dir,
            "0bad",
            "app.Main -> app.Main:\n    1:x:void a() -> a\n",
        );
        let store = SymbolStore::new(&dir, DEFAULT_CACHE_BYTES);
        let mut e = java_event(&[(
            "java.lang.IllegalStateException",
            None,
            java_frame("app.Main", "a", 1, "0bad"),
        )]);
        let error = symbolicate_event(&mut e, &store).expect_err("the mapping is corrupt");
        assert!(matches!(error, CorruptSymbolSet::R8 { .. }), "{error}");
        // Not cached: once fixed, the same store resolves it.
        put_jvm(&dir, "0bad", REAL_MAPPING);
        let mut e = java_event(&[(
            "java.lang.IllegalStateException",
            None,
            java_frame("app.Main", "a", 1, "0bad"),
        )]);
        symbolicate_event(&mut e, &store).expect("fixed");
        assert!(frames_at(&e, 0)[0].resolved);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outlines_and_rewrite_frames_across_a_stack_trace() {
        let mapping = r#"# {"id":"com.android.tools.r8.mapping","version":"2.2"}
outline.Class -> a:
    1:2:int outline() -> a
# {"id":"com.android.tools.r8.outline"}
some.Class -> b:
    4:4:int outlineCaller(int):98:98 -> s
    27:27:int outlineCaller(int):0:0 -> s
# {"id":"com.android.tools.r8.outlineCallsite","positions":{"1":4},"outline":"La;a()I"}
    4:4:void other.Class.inlinee():23:23 -> t
    4:4:void caller(other.Class):7 -> t
# {"id":"com.android.tools.r8.rewriteFrame","conditions":["throws(Ljava/lang/NullPointerException;)"],"actions":["removeInnerFrames(1)"]}
"#;
        let dir = store_dir("r8-outline");
        put_jvm(&dir, "0c0de", mapping);
        let store = SymbolStore::new(&dir, DEFAULT_CACHE_BYTES);
        let frame = |module, function, line| java_frame(module, function, line, "0c0de");
        let mut e = java_event(&[
            (
                "java.lang.IllegalStateException",
                None,
                format!("{},{}", frame("b", "s", 27), frame("a", "a", 1)),
            ),
            // `type` without package plus `module` make the qualified type.
            (
                "NullPointerException",
                Some("java.lang"),
                format!("{},{}", frame("b", "s", 27), frame("b", "t", 4)),
            ),
        ]);
        symbolicate_event(&mut e, &store).expect("valid mapping");
        // The outline frame goes and its position 1 becomes line 4 of the call site.
        assert_eq!(
            jvm_view(frames_at(&e, 0)),
            vec![(0, "some.Class", "outlineCaller", "Class.java", Some(98))]
        );
        // The innermost frame of a NullPointerException loses its inlined frame.
        assert_eq!(
            jvm_view(frames_at(&e, 1)),
            vec![
                (0, "some.Class", "outlineCaller", "Class.java", Some(0)),
                (1, "some.Class", "caller", "Class.java", Some(7)),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn newer_mapping_version_resolves_and_warns() {
        let dir = store_dir("r8-version");
        let mapping = REAL_MAPPING.replace(r#""version":"2.2""#, r#""version":"3.0""#);
        put_jvm(&dir, REAL_MAP_ID, &mapping);
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&warnings);
        let store =
            SymbolStore::new(&dir, DEFAULT_CACHE_BYTES).with_warnings(move |path, warning| {
                sink.lock()
                    .expect("not poisoned")
                    .push(format!("{}: {warning}", path.display()));
            });
        for _ in 0..2 {
            let mut e = java_event(&[(
                "java.lang.IllegalStateException",
                None,
                java_frame("app.Main", "main", 1, REAL_MAP_ID),
            )]);
            symbolicate_event(&mut e, &store).expect("a newer version is not corrupt");
            assert_eq!(frames_at(&e, 0)[0].resolved_name.as_deref(), Some("main"));
        }
        // Read from disk once, so warned once.
        let warnings = warnings.lock().expect("not poisoned");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("3.0"), "{warnings:?}");
        assert!(
            warnings[0].contains(&format!("{REAL_MAP_ID}.txt")),
            "{warnings:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_weighs_r8_mappings() {
        let dir = store_dir("r8-cache");
        put_jvm(&dir, REAL_MAP_ID, REAL_MAPPING);
        let store = SymbolStore::new(&dir, DEFAULT_CACHE_BYTES);
        let set = store.jvm(REAL_MAP_ID).expect("readable").expect("present");
        assert!(matches!(*set, SymbolSet::Jvm(_)));
        assert!(store.jvm("0fff").expect("readable").is_none());
        let stats = store.stats();
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.bytes, set.approx_bytes() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thrown_type_is_qualified() {
        assert_eq!(
            thrown_type("NullPointerException", Some("java.lang")),
            "java.lang.NullPointerException"
        );
        assert_eq!(
            thrown_type("java.lang.IllegalStateException", Some("java.lang")),
            "java.lang.IllegalStateException"
        );
        assert_eq!(thrown_type("Boom", None), "Boom");
        assert_eq!(thrown_type("Boom", Some("")), "Boom");
    }
}
