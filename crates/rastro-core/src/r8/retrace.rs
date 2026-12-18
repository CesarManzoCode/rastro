//! Retracing of one raw JVM frame against an R8 mapping (contract §4.3) into resolved frames
//! (§4.4): `module` is the original class, `source` the file name and `column` is null.
//!
//! The members renamed to the frame's method whose minified range holds its line are chosen
//! (members without range if none does) and the inline stack is expanded outermost→innermost.
//! When several stacks remain the first of the file is used and its frames are marked
//! `ambiguous`. Synthesized frames are dropped as retrace does, `rewriteFrame` rules apply to the
//! innermost frame of a stack trace, and an outline frame hands its position to its call site.

use crate::event::{FrameLang, JavaFrame, ResolvedFrame};
use crate::symbolication::js::NO_MAPPING;

use super::{ClassMapping, LineRange, MethodMapping, R8Mapping};

/// `resolve_failure` of the frames of a stack chosen among several alternatives.
pub const AMBIGUOUS: &str = "ambiguous";

/// What the frames inside this one tell about it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameContext<'a> {
    /// Qualified type of the thrown exception, only for the innermost frame of a stack trace:
    /// `rewriteFrame` applies only right below the exception line.
    pub thrown: Option<&'a str>,
    /// Minified position of an outline frame right inside this one.
    pub outline_position: Option<u32>,
}

/// The resolved frames of one raw frame, outermost first; possibly none (synthesized frames,
/// outlines, `removeInnerFrames`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Retraced {
    pub frames: Vec<ResolvedFrame>,
    /// Set when the frame is an outline: its position, for the call site in the next outer frame.
    pub outline_position: Option<u32>,
}

impl Retraced {
    pub fn single(frame: ResolvedFrame) -> Self {
        Retraced {
            frames: vec![frame],
            outline_position: None,
        }
    }
}

/// The frame as received, with `resolved: false` and the given failure; `module`, `source` and
/// `line` keep the raw `module`, `filename` and `lineno`.
pub fn unresolved(frame: &JavaFrame, raw_index: usize, failure: &str) -> ResolvedFrame {
    ResolvedFrame {
        raw_index,
        lang: FrameLang::Java,
        resolved: false,
        resolve_failure: Some(failure.to_owned()),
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

/// Retraces `frame` with `mapping`.
pub fn retrace(
    frame: &JavaFrame,
    raw_index: usize,
    mapping: &R8Mapping,
    context: FrameContext<'_>,
) -> Retraced {
    let class = frame.module.as_deref().and_then(|name| mapping.class(name));
    let (Some(class), Some(function)) = (class, frame.function.as_deref()) else {
        return Retraced::single(unresolved(frame, raw_index, NO_MAPPING));
    };
    let stacks = class.stacks_named(function);
    if stacks.is_empty() {
        // The class is in the mapping but this method is not: only the class is renamed.
        return Retraced::single(ResolvedFrame {
            resolved: true,
            resolve_failure: None,
            resolved_name: Some(function.to_owned()),
            source: Some(source_file(
                mapping,
                &class.original,
                frame.filename.as_deref(),
            )),
            module: Some(class.original.clone()),
            ..unresolved(frame, raw_index, NO_MAPPING)
        });
    }
    let line = frame.lineno.map(|line| match context.outline_position {
        Some(position) => callsite_position(&stacks, line, position).unwrap_or(line),
        None => line,
    });
    let (candidates, exact) = select(&stacks, line);
    let expansions: Vec<Vec<Expanded<'_>>> = candidates
        .iter()
        .map(|&stack| expand(stack, line, exact))
        .collect();
    let (Some(&chosen), Some(first)) = (candidates.first(), expansions.first()) else {
        return Retraced::single(unresolved(frame, raw_index, NO_MAPPING));
    };
    if let (Some(position), true) = (frame.lineno, chosen.iter().any(|m| m.outline)) {
        return Retraced {
            frames: Vec::new(),
            outline_position: Some(position),
        };
    }
    let ambiguous = expansions[1..]
        .iter()
        .any(|other| !same_frames(first, other));
    let mut expanded = first.clone();
    if let Some(thrown) = context.thrown {
        let rules = chosen.iter().flat_map(|m| &m.rewrite_frame);
        for rule in rules.filter(|rule| rule.applies_to(thrown)) {
            for &count in &rule.remove_inner_frames {
                let keep = expanded
                    .len()
                    .saturating_sub(usize::try_from(count).unwrap_or(usize::MAX));
                expanded.truncate(keep);
            }
        }
    }
    let flags: Vec<bool> = expanded
        .iter()
        .map(|e| is_synthesized(mapping, class, e.method))
        .collect();
    let any_real = flags.iter().any(|synthesized| !synthesized);
    let mut frames = Vec::with_capacity(expanded.len());
    for (e, synthesized) in expanded.iter().zip(flags) {
        // A synthesized frame is kept only when it is all there is and it has a line.
        if synthesized && (any_real || e.line.is_none() || !e.method.has_line_info()) {
            continue;
        }
        let module = e
            .method
            .class
            .clone()
            .unwrap_or_else(|| class.original.clone());
        frames.push(ResolvedFrame {
            raw_index,
            lang: FrameLang::Java,
            resolved: true,
            resolve_failure: ambiguous.then(|| AMBIGUOUS.to_owned()),
            in_app: frame.in_app,
            mangled_name: function.to_owned(),
            resolved_name: Some(e.method.name.clone()),
            source: Some(source_file(mapping, &module, frame.filename.as_deref())),
            line: e.line,
            column: None,
            module: Some(module),
            context_line: None,
            synthetic: frame.synthetic || synthesized,
        });
    }
    Retraced {
        frames,
        outline_position: None,
    }
}

/// One frame of an expansion.
#[derive(Debug, Clone, Copy)]
struct Expanded<'m> {
    method: &'m MethodMapping,
    line: Option<u32>,
}

impl MethodMapping {
    /// True when the line gives a minified range or original lines.
    fn has_line_info(&self) -> bool {
        self.minified.is_some() || self.original.is_some()
    }
}

/// Candidate stacks for `line`, in file order, and whether the line selected them: stacks whose
/// minified range holds the line; else stacks without range; else every stack, inexact.
fn select<'m>(
    stacks: &[&'m [MethodMapping]],
    line: Option<u32>,
) -> (Vec<&'m [MethodMapping]>, bool) {
    if let Some(line) = line {
        let hits: Vec<_> = stacks
            .iter()
            .filter(|stack| first_range(stack).is_some_and(|r| r.contains(line)))
            .copied()
            .collect();
        if !hits.is_empty() {
            return (hits, true);
        }
    }
    let unranged: Vec<_> = stacks
        .iter()
        .filter(|stack| first_range(stack).is_none())
        .copied()
        .collect();
    if !unranged.is_empty() {
        return (unranged, true);
    }
    (stacks.to_vec(), false)
}

/// Minified range of a stack: every line of a stack has the same one.
fn first_range(stack: &[MethodMapping]) -> Option<LineRange> {
    stack.first().and_then(|m| m.minified)
}

/// The frames of `stack` outermost first with their original lines. Inexact: only the residual
/// method (the outermost frame) is known, without line.
fn expand<'m>(stack: &'m [MethodMapping], line: Option<u32>, exact: bool) -> Vec<Expanded<'m>> {
    if !exact {
        return stack
            .last()
            .map(|method| Expanded { method, line: None })
            .into_iter()
            .collect();
    }
    stack
        .iter()
        .rev()
        .map(|method| Expanded {
            method,
            line: original_line(method, line),
        })
        .collect()
}

/// Original line of minified `line` in `method`: a single original line is used as is; an
/// original range is offset by the position in the minified range; without original lines the
/// minified line is the original one.
fn original_line(method: &MethodMapping, line: Option<u32>) -> Option<u32> {
    match (method.original, method.minified, line) {
        (Some(original), _, _) if original.end.is_none_or(|end| end == original.start) => {
            Some(original.start)
        }
        (Some(original), Some(minified), Some(line)) => Some(if minified.start == minified.end {
            original.start
        } else {
            original
                .start
                .saturating_add(line.saturating_sub(minified.start))
        }),
        (Some(original), None, _) => Some(original.start),
        (Some(_), Some(_), None) => None,
        (None, _, line) => line,
    }
}

/// Same frames as seen in the output: class, method name and line.
fn same_frames(a: &[Expanded<'_>], b: &[Expanded<'_>]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.method.class == y.method.class && x.method.name == y.method.name && x.line == y.line
        })
}

/// The call site position for an outline at `position`, from the `outlineCallsite` of a stack
/// whose minified range holds `line`.
fn callsite_position(stacks: &[&[MethodMapping]], line: u32, position: u32) -> Option<u32> {
    stacks
        .iter()
        .filter(|stack| first_range(stack).is_some_and(|r| r.contains(line)))
        .flat_map(|stack| stack.iter())
        .find_map(|m| m.outline_callsite.as_ref()?.map(position))
}

/// A frame is synthesized when its method or its class is.
fn is_synthesized(mapping: &R8Mapping, class: &ClassMapping, method: &MethodMapping) -> bool {
    method.synthesized
        || match &method.class {
            Some(owner) => mapping
                .class_by_original(owner)
                .is_some_and(|owner| owner.synthesized),
            None => class.synthesized,
        }
}

/// The `sourceFile` of `class_name` (or of its outermost class); else derived from the name:
/// the outermost simple name with `.java`, or `.kt` when the raw file name is a Kotlin one.
fn source_file(mapping: &R8Mapping, class_name: &str, raw_filename: Option<&str>) -> String {
    let outer_class = class_name.split('$').next().unwrap_or(class_name);
    let declared = [class_name, outer_class].into_iter().find_map(|name| {
        mapping
            .class_by_original(name)
            .and_then(|c| c.source_file.as_deref())
    });
    if let Some(file) = declared {
        return file.to_owned();
    }
    let simple = outer_class.rsplit('.').next().unwrap_or(outer_class);
    let extension = if raw_filename.is_some_and(|f| f.ends_with(".kt")) {
        "kt"
    } else {
        "java"
    };
    format!("{simple}.{extension}")
}

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::*;
    use crate::r8::parse;
    use crate::r8::tests::{REAL_MAP_ID, REAL_MAPPING};

    fn frame(module: &str, function: &str, line: Option<u32>) -> JavaFrame {
        JavaFrame {
            module: Some(module.into()),
            function: Some(function.into()),
            filename: Some(format!("r8-map-id-{REAL_MAP_ID}")),
            lineno: line,
            map_id: None,
            method_synthetic: false,
            in_app: true,
            synthetic: false,
            extra: Map::new(),
        }
    }

    fn mapping(text: &str) -> R8Mapping {
        parse(text.as_bytes()).expect("valid mapping")
    }

    /// `(module, resolved_name, source, line)` of each frame.
    fn view(retraced: &Retraced) -> Vec<(String, String, String, Option<u32>)> {
        retraced
            .frames
            .iter()
            .map(|f| {
                (
                    f.module.clone().unwrap_or_default(),
                    f.resolved_name.clone().unwrap_or_default(),
                    f.source.clone().unwrap_or_default(),
                    f.line,
                )
            })
            .collect()
    }

    fn row(
        module: &str,
        name: &str,
        source: &str,
        line: Option<u32>,
    ) -> (String, String, String, Option<u32>) {
        (module.into(), name.into(), source.into(), line)
    }

    fn run(map: &R8Mapping, module: &str, function: &str, line: Option<u32>) -> Retraced {
        retrace(
            &frame(module, function, line),
            0,
            map,
            FrameContext::default(),
        )
    }

    #[test]
    fn real_mapping_expands_inline_frames_outermost_first() {
        let map = mapping(REAL_MAPPING);
        let inlined = run(&map, "app.Main", "a", Some(2));
        assert_eq!(
            view(&inlined),
            vec![
                row("app.Main", "lambda$main$0", "Main.java", Some(5)),
                row("app.Main", "helper", "Main.java", Some(4)),
            ]
        );
        for f in &inlined.frames {
            assert!(f.resolved);
            assert_eq!(f.resolve_failure, None);
            assert_eq!(f.raw_index, 0);
            assert_eq!(f.mangled_name, "a");
            assert_eq!(f.column, None);
            assert_eq!(f.lang, FrameLang::Java);
        }
        assert_eq!(
            view(&run(&map, "app.Main", "a", Some(1))),
            vec![row("app.Main", "depth", "Main.java", Some(3))]
        );
        assert_eq!(
            view(&run(&map, "app.Main", "main", Some(1))),
            vec![row("app.Main", "main", "Main.java", Some(5))]
        );
    }

    #[test]
    fn unknown_class_stays_raw_and_unmapped_method_keeps_its_name() {
        let map = mapping(REAL_MAPPING);
        let thread = run(&map, "java.lang.Thread", "run", Some(840));
        assert_eq!(thread.frames.len(), 1);
        let f = &thread.frames[0];
        assert!(!f.resolved);
        assert_eq!(f.resolve_failure.as_deref(), Some(NO_MAPPING));
        assert_eq!(f.module.as_deref(), Some("java.lang.Thread"));
        assert_eq!(f.line, Some(840));
        let other = run(&map, "app.Main", "toString", Some(9));
        assert_eq!(
            view(&other),
            vec![row("app.Main", "toString", "Main.java", Some(9))]
        );
        assert!(other.frames[0].resolved);
    }

    #[test]
    fn line_forms_and_qualified_inline_frames() {
        let map = mapping(
            "\
com.example.Shop -> a.b:
    1:3:void open():10:12 -> d
    4:4:int com.example.Util$Math.max(int,int):7 -> d
    4:4:void open():13 -> d
    5:9:void close() -> e
    0:65535:void tick():33:33 -> f
    void reset() -> g
    void stop():40 -> h
",
        );
        assert_eq!(
            view(&run(&map, "a.b", "d", Some(3))),
            vec![row("com.example.Shop", "open", "Shop.java", Some(12))]
        );
        assert_eq!(
            view(&run(&map, "a.b", "d", Some(4))),
            vec![
                row("com.example.Shop", "open", "Shop.java", Some(13)),
                row("com.example.Util$Math", "max", "Util.java", Some(7)),
            ]
        );
        // Without original lines the minified lines are the original ones.
        assert_eq!(
            view(&run(&map, "a.b", "e", Some(7))),
            vec![row("com.example.Shop", "close", "Shop.java", Some(7))]
        );
        assert_eq!(
            view(&run(&map, "a.b", "f", Some(1234))),
            vec![row("com.example.Shop", "tick", "Shop.java", Some(33))]
        );
        assert_eq!(
            view(&run(&map, "a.b", "g", Some(8))),
            vec![row("com.example.Shop", "reset", "Shop.java", Some(8))]
        );
        assert_eq!(
            view(&run(&map, "a.b", "h", Some(2))),
            vec![row("com.example.Shop", "stop", "Shop.java", Some(40))]
        );
    }

    #[test]
    fn synthesized_frames_are_dropped() {
        let map = mapping(
            "\
# {\"id\":\"com.android.tools.r8.mapping\",\"version\":\"2.2\"}
app.Main -> app.Main:
# {\"id\":\"sourceFile\",\"fileName\":\"Main.java\"}
    4:4:void app.Main.lambda$main$0():225 -> a
    4:4:void run(app.Main):2 -> a
    # {\"id\":\"com.android.tools.r8.synthesized\"}
app.Main$$ExternalSyntheticLambda0 -> app.b:
# {\"id\":\"sourceFile\",\"fileName\":\"R8$$SyntheticClass\"}
# {\"id\":\"com.android.tools.r8.synthesized\"}
    void run() -> run
      # {\"id\":\"com.android.tools.r8.synthesized\"}
",
        );
        // The synthesized outer frame of an inline stack goes; the inlined lambda stays.
        assert_eq!(
            view(&run(&map, "app.Main", "a", Some(4))),
            vec![row("app.Main", "lambda$main$0", "Main.java", Some(225))]
        );
        // A frame of a synthesized class without original line goes entirely.
        for line in [None, Some(0), Some(3)] {
            let lambda = run(&map, "app.b", "run", line);
            assert!(lambda.frames.is_empty(), "{line:?}: {lambda:?}");
            assert_eq!(lambda.outline_position, None);
        }
    }

    const REWRITE: &str = "\
# {\"id\":\"com.android.tools.r8.mapping\",\"version\":\"2.2\"}
some.Class -> a:
    4:4:void other.Class.inlinee():23:23 -> a
    4:4:void caller(other.Class):7 -> a
    # {\"id\":\"com.android.tools.r8.rewriteFrame\",\"conditions\":[\"throws(Ljava/lang/NullPointerException;)\"],\"actions\":[\"removeInnerFrames(1)\"]}
";

    #[test]
    fn rewrite_frame_removes_inner_frames_for_the_thrown_type() {
        let map = mapping(REWRITE);
        let raw = frame("a", "a", Some(4));
        let with = |thrown| {
            let context = FrameContext {
                thrown,
                outline_position: None,
            };
            view(&retrace(&raw, 0, &map, context))
        };
        let caller = row("some.Class", "caller", "Class.java", Some(7));
        let inlinee = row("other.Class", "inlinee", "Class.java", Some(23));
        assert_eq!(
            with(Some("java.lang.NullPointerException")),
            vec![caller.clone()]
        );
        assert_eq!(
            with(Some("java.lang.IllegalStateException")),
            vec![caller.clone(), inlinee.clone()]
        );
        // Not the innermost frame of the stack trace: no rewrite.
        assert_eq!(with(None), vec![caller, inlinee]);
    }

    const OUTLINE: &str = "\
# {\"id\":\"com.android.tools.r8.mapping\",\"version\":\"2.2\"}
outline.Class -> a:
    1:2:int outline() -> a
# {\"id\":\"com.android.tools.r8.outline\"}
some.Class -> b:
    1:1:void foo.bar.Baz.qux():42:42 -> s
    4:4:int outlineCaller(int):98:98 -> s
    5:5:int outlineCaller(int):100:100 -> s
    27:27:int outlineCaller(int):0:0 -> s
# {\"id\":\"com.android.tools.r8.outlineCallsite\",\"positions\":{\"1\":4,\"2\":5},\"outline\":\"La;a()I\"}
";

    #[test]
    fn outline_position_is_mapped_at_its_call_site() {
        let map = mapping(OUTLINE);
        let outline = run(&map, "a", "a", Some(1));
        assert!(outline.frames.is_empty());
        assert_eq!(outline.outline_position, Some(1));
        for (position, line) in [(1, 98), (2, 100)] {
            let context = FrameContext {
                thrown: None,
                outline_position: Some(position),
            };
            let caller = retrace(&frame("b", "s", Some(27)), 1, &map, context);
            assert_eq!(
                view(&caller),
                vec![row("some.Class", "outlineCaller", "Class.java", Some(line))]
            );
            assert_eq!(caller.frames[0].raw_index, 1);
        }
        // Without an outline inside, position 27 is the call site line itself.
        assert_eq!(
            view(&run(&map, "b", "s", Some(27))),
            vec![row("some.Class", "outlineCaller", "Class.java", Some(0))]
        );
    }

    const AMBIGUOUS_MAP: &str = "\
app.Util -> a.b:
# {\"id\":\"sourceFile\",\"fileName\":\"Util.java\"}
    void first(int) -> a
    void second() -> a
    1:3:void open(int):10:12 -> c
    void other() -> d
    1:3:void shut(int):20:22 -> c
    1:1:void same():5:5 -> e
    2:2:void none():6:6 -> e
    void same() -> f
    void same(int) -> f
";

    #[test]
    fn ambiguous_alternatives_take_the_first_and_are_marked() {
        let map = mapping(AMBIGUOUS_MAP);
        let check = |function: &str, line: Option<u32>, expected: (&str, Option<u32>)| {
            let retraced = run(&map, "a.b", function, line);
            assert_eq!(
                view(&retraced),
                vec![row("app.Util", expected.0, "Util.java", expected.1)],
                "{function}:{line:?}"
            );
            assert_eq!(
                retraced.frames[0].resolve_failure.as_deref(),
                Some(AMBIGUOUS),
                "{function}:{line:?}"
            );
            assert!(retraced.frames[0].resolved);
        };
        // Two methods without range renamed to `a`.
        check("a", Some(7), ("first", Some(7)));
        // Two separate stacks whose range holds line 2.
        check("c", Some(2), ("open", Some(11)));
        // No range holds line 9: every method, without line.
        check("c", Some(9), ("open", None));
        check("e", None, ("same", None));
        // Overloads that print the same frame are not ambiguous.
        let overloads = run(&map, "a.b", "f", Some(3));
        assert_eq!(
            view(&overloads),
            vec![row("app.Util", "same", "Util.java", Some(3))]
        );
        assert_eq!(overloads.frames[0].resolve_failure, None);
        // A line one range holds is not ambiguous.
        let one = run(&map, "a.b", "e", Some(2));
        assert_eq!(
            view(&one),
            vec![row("app.Util", "none", "Util.java", Some(6))]
        );
        assert_eq!(one.frames[0].resolve_failure, None);
    }

    #[test]
    fn kotlin_file_names_derive_kotlin_sources() {
        let map = mapping("app.Cart$Line -> a:\n    1:1:void add():3:3 -> a\n");
        let mut raw = frame("a", "a", Some(1));
        raw.filename = Some("SourceFile.kt".into());
        let retraced = retrace(&raw, 0, &map, FrameContext::default());
        assert_eq!(retraced.frames[0].source.as_deref(), Some("Cart.kt"));
        assert_eq!(
            view(&run(&map, "a", "a", Some(1))),
            vec![row("app.Cart$Line", "add", "Cart.java", Some(3))]
        );
    }
}
