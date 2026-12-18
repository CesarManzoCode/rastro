//! R8 mapping files (contract §4.3): an own parser of the ProGuard/R8 text format with R8's JSON
//! metadata in comments, and the retracing of JVM frames against it ([`retrace`]).
//!
//! A class line is `original -> obfuscated:`. A member line is
//! `[a:b:]type name[(args)][:c[:d]] -> obfuscated`, where `a:b` is the minified line range and
//! `c[:d]` the original lines; `name` may be qualified (`other.Class.method`) when the method was
//! inlined from another class. Consecutive method lines with the same minified range and the same
//! obfuscated name form an inline stack, innermost first.

mod metadata;
pub mod retrace;

use std::collections::HashMap;
use std::collections::hash_map::Entry;

pub use metadata::{MapVersion, OutlineCallsite, RewriteFrame};

use metadata::Metadata;

/// Why a mapping file cannot be used; the event becomes `corrupt_symbol_set`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum R8Error {
    #[error("mapping is not valid UTF-8")]
    NotUtf8,
    #[error("line {line}: {message}")]
    Syntax { line: usize, message: &'static str },
    #[error("mapping has no class lines")]
    NoClasses,
}

/// A minified line range `a:b`, both ends included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    pub start: u32,
    pub end: u32,
}

impl LineRange {
    pub fn contains(self, line: u32) -> bool {
        (self.start..=self.end).contains(&line)
    }
}

/// Original lines of a method: `:c` (`end` is `None`) or `:c:d`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OriginalLines {
    pub start: u32,
    pub end: Option<u32>,
}

/// One method line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodMapping {
    pub minified: Option<LineRange>,
    pub return_type: String,
    /// Original class of the method when the line qualifies it (code inlined from another class).
    pub class: Option<String>,
    pub name: String,
    /// Argument types as written, comma separated.
    pub arguments: String,
    pub original: Option<OriginalLines>,
    pub obfuscated: String,
    pub synthesized: bool,
    pub outline: bool,
    pub outline_callsite: Option<OutlineCallsite>,
    pub rewrite_frame: Vec<RewriteFrame>,
    pub residual_signature: Option<String>,
}

impl MethodMapping {
    fn heap_bytes(&self) -> usize {
        self.return_type.capacity()
            + opt_bytes(&self.class)
            + self.name.capacity()
            + self.arguments.capacity()
            + self.obfuscated.capacity()
            + self
                .outline_callsite
                .as_ref()
                .map_or(0, OutlineCallsite::heap_bytes)
            + self.rewrite_frame.capacity() * size_of::<RewriteFrame>()
            + self
                .rewrite_frame
                .iter()
                .map(|rule| {
                    rule.throws.capacity() * size_of::<String>()
                        + rule.throws.iter().map(String::capacity).sum::<usize>()
                        + rule.remove_inner_frames.capacity() * size_of::<u32>()
                })
                .sum::<usize>()
            + opt_bytes(&self.residual_signature)
    }
}

/// One field line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldMapping {
    pub field_type: String,
    pub name: String,
    pub obfuscated: String,
    pub synthesized: bool,
    pub residual_signature: Option<String>,
}

impl FieldMapping {
    fn heap_bytes(&self) -> usize {
        self.field_type.capacity()
            + self.name.capacity()
            + self.obfuscated.capacity()
            + opt_bytes(&self.residual_signature)
    }
}

/// One class with its members in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassMapping {
    pub original: String,
    pub obfuscated: String,
    pub source_file: Option<String>,
    pub synthesized: bool,
    pub fields: Vec<FieldMapping>,
    pub methods: Vec<MethodMapping>,
    /// Inline stacks as `start..end` index ranges of `methods`, in file order.
    stacks: Vec<(usize, usize)>,
    /// Obfuscated method name → indices into `stacks`, in file order.
    by_name: HashMap<String, Vec<usize>>,
}

impl ClassMapping {
    fn new(original: &str, obfuscated: &str) -> Self {
        ClassMapping {
            original: original.to_owned(),
            obfuscated: obfuscated.to_owned(),
            source_file: None,
            synthesized: false,
            fields: Vec::new(),
            methods: Vec::new(),
            stacks: Vec::new(),
            by_name: HashMap::new(),
        }
    }

    /// Inline stacks of the methods renamed to `obfuscated`, in file order; each stack lists its
    /// frames innermost first, so its last line is the residual method.
    pub fn stacks_named(&self, obfuscated: &str) -> Vec<&[MethodMapping]> {
        self.by_name.get(obfuscated).map_or_else(Vec::new, |ids| {
            ids.iter()
                .filter_map(|&id| self.stacks.get(id))
                .filter_map(|&(start, end)| self.methods.get(start..end))
                .collect()
        })
    }

    /// Appends a method line; it joins the previous inline stack when `follows_method` (the
    /// previous member line was a method of this class) and it has the same minified range and
    /// obfuscated name as that method.
    fn push_method(&mut self, method: MethodMapping, follows_method: bool) {
        let index = self.methods.len();
        let joins = follows_method
            && method.minified.is_some()
            && self.methods.last().is_some_and(|previous| {
                previous.minified == method.minified && previous.obfuscated == method.obfuscated
            });
        if joins {
            if let Some(stack) = self.stacks.last_mut() {
                stack.1 = index + 1;
            }
        } else {
            let id = self.stacks.len();
            self.stacks.push((index, index + 1));
            self.by_name
                .entry(method.obfuscated.clone())
                .or_default()
                .push(id);
        }
        self.methods.push(method);
    }

    fn heap_bytes(&self) -> usize {
        self.original.capacity()
            + self.obfuscated.capacity()
            + opt_bytes(&self.source_file)
            + self.fields.capacity() * size_of::<FieldMapping>()
            + self
                .fields
                .iter()
                .map(FieldMapping::heap_bytes)
                .sum::<usize>()
            + self.methods.capacity() * size_of::<MethodMapping>()
            + self
                .methods
                .iter()
                .map(MethodMapping::heap_bytes)
                .sum::<usize>()
            + self.stacks.capacity() * size_of::<(usize, usize)>()
            + self.by_name.capacity() * (size_of::<(String, Vec<usize>)>() + 1)
            + self
                .by_name
                .iter()
                .map(|(name, ids)| name.capacity() + ids.capacity() * size_of::<usize>())
                .sum::<usize>()
    }
}

/// A parsed R8 mapping file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct R8Mapping {
    pub compiler: Option<String>,
    pub compiler_version: Option<String>,
    pub pg_map_id: Option<String>,
    pub pg_map_hash: Option<String>,
    /// First `com.android.tools.r8.mapping` version of the file, as written.
    pub version: Option<String>,
    /// Things the parser accepted but did not fully understand, such as a newer version.
    pub warnings: Vec<String>,
    classes: Vec<ClassMapping>,
    by_obfuscated: HashMap<String, usize>,
    by_original: HashMap<String, usize>,
}

impl R8Mapping {
    pub fn classes(&self) -> &[ClassMapping] {
        &self.classes
    }

    /// The class whose obfuscated name is `obfuscated` (the first one if it is mapped twice).
    pub fn class(&self, obfuscated: &str) -> Option<&ClassMapping> {
        self.classes.get(*self.by_obfuscated.get(obfuscated)?)
    }

    /// The class whose original name is `original`.
    pub fn class_by_original(&self, original: &str) -> Option<&ClassMapping> {
        self.classes.get(*self.by_original.get(original)?)
    }

    /// Estimated bytes of the parsed mapping, the weight of the symbol cache.
    pub fn approx_bytes(&self) -> usize {
        size_of::<Self>()
            + opt_bytes(&self.compiler)
            + opt_bytes(&self.compiler_version)
            + opt_bytes(&self.pg_map_id)
            + opt_bytes(&self.pg_map_hash)
            + opt_bytes(&self.version)
            + self.warnings.capacity() * size_of::<String>()
            + self.warnings.iter().map(String::capacity).sum::<usize>()
            + self.classes.capacity() * size_of::<ClassMapping>()
            + self
                .classes
                .iter()
                .map(ClassMapping::heap_bytes)
                .sum::<usize>()
            + index_bytes(&self.by_obfuscated)
            + index_bytes(&self.by_original)
    }
}

fn opt_bytes(text: &Option<String>) -> usize {
    text.as_ref().map_or(0, String::capacity)
}

/// Table plus keys of a name index; one control byte per bucket.
fn index_bytes(index: &HashMap<String, usize>) -> usize {
    index.capacity() * (size_of::<(String, usize)>() + 1)
        + index.keys().map(String::capacity).sum::<usize>()
}

/// Parses an R8 mapping file.
pub fn parse(bytes: &[u8]) -> Result<R8Mapping, R8Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| R8Error::NotUtf8)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut builder = Builder::default();
    for (index, line) in text.lines().enumerate() {
        builder.line(line, index + 1)?;
    }
    if builder.mapping.classes.is_empty() {
        return Err(R8Error::NoClasses);
    }
    Ok(builder.mapping)
}

/// The kind of the last class or member line, which metadata comments below it refer to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Last {
    #[default]
    None,
    Class,
    Field,
    Method,
}

#[derive(Default)]
struct Builder {
    mapping: R8Mapping,
    /// Version in force; `None` is version 0, which only knows `sourceFile`.
    version: Option<MapVersion>,
    last: Last,
}

impl Builder {
    fn line(&mut self, line: &str, number: usize) -> Result<(), R8Error> {
        let line = line.trim();
        if line.is_empty() {
            return Ok(());
        }
        if let Some(comment) = line.strip_prefix('#') {
            self.comment(comment.trim(), number);
            return Ok(());
        }
        // A member line never ends with `:`; a class line always does.
        match line.strip_suffix(':') {
            Some(class) => self.class(class, number),
            None => self.member(line, number),
        }
    }

    fn comment(&mut self, text: &str, number: usize) {
        if text.starts_with('{') {
            // Unknown or malformed metadata is a plain comment.
            if let Some(item) = metadata::parse(text) {
                self.metadata(item, number);
            }
            return;
        }
        if !self.mapping.classes.is_empty() {
            return;
        }
        if let Some((key, value)) = text.split_once(':') {
            let value = Some(value.trim().to_owned());
            match key.trim() {
                "compiler" => self.mapping.compiler = value,
                "compiler_version" => self.mapping.compiler_version = value,
                "pg_map_id" => self.mapping.pg_map_id = value,
                "pg_map_hash" => self.mapping.pg_map_hash = value,
                _ => {}
            }
        }
    }

    fn metadata(&mut self, item: Metadata, number: usize) {
        if let Metadata::MapVersion(text) = item {
            let version = MapVersion::parse(&text);
            if version.is_none_or(|version| version > MapVersion::SUPPORTED) {
                self.mapping.warnings.push(format!(
                    "line {number}: mapping version {text} is newer than the supported {}; \
                     information it adds is ignored",
                    MapVersion::SUPPORTED
                ));
            }
            self.version = Some(version.unwrap_or(MapVersion::UNKNOWN));
            if self.mapping.version.is_none() {
                self.mapping.version = Some(text);
            }
            return;
        }
        // Information from a later version than the one in force is a plain comment.
        if item
            .since()
            .is_some_and(|since| self.version.is_none_or(|version| version < since))
        {
            return;
        }
        let Some(class) = self.mapping.classes.last_mut() else {
            return;
        };
        // Metadata that does not fit the line above it is ignored, like any comment.
        match self.last {
            Last::None => {}
            Last::Class => match item {
                Metadata::SourceFile(file) => class.source_file = Some(file),
                Metadata::Synthesized => class.synthesized = true,
                _ => {}
            },
            Last::Field => {
                if let Some(field) = class.fields.last_mut() {
                    match item {
                        Metadata::Synthesized => field.synthesized = true,
                        Metadata::ResidualSignature(signature) => {
                            field.residual_signature = Some(signature);
                        }
                        _ => {}
                    }
                }
            }
            Last::Method => {
                if let Some(method) = class.methods.last_mut() {
                    match item {
                        Metadata::Synthesized => method.synthesized = true,
                        Metadata::Outline => method.outline = true,
                        Metadata::OutlineCallsite(callsite) => {
                            method.outline_callsite = Some(callsite);
                        }
                        Metadata::RewriteFrame(rule) => method.rewrite_frame.push(rule),
                        Metadata::ResidualSignature(signature) => {
                            method.residual_signature = Some(signature);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn class(&mut self, text: &str, number: usize) -> Result<(), R8Error> {
        let (original, obfuscated) =
            split_arrow(text).ok_or_else(|| syntax(number, "class line without ` -> `"))?;
        if !is_name(original) || !is_name(obfuscated) {
            return Err(syntax(number, "invalid class name"));
        }
        let index = self.mapping.classes.len();
        match self.mapping.by_obfuscated.entry(obfuscated.to_owned()) {
            Entry::Occupied(_) => self.mapping.warnings.push(format!(
                "line {number}: class {obfuscated} is mapped twice; the first mapping is used"
            )),
            Entry::Vacant(slot) => {
                slot.insert(index);
            }
        }
        self.mapping
            .by_original
            .entry(original.to_owned())
            .or_insert(index);
        self.mapping
            .classes
            .push(ClassMapping::new(original, obfuscated));
        self.last = Last::Class;
        Ok(())
    }

    fn member(&mut self, text: &str, number: usize) -> Result<(), R8Error> {
        let follows_method = self.last == Last::Method;
        let Some(class) = self.mapping.classes.last_mut() else {
            return Err(syntax(number, "member line before any class line"));
        };
        let (signature, obfuscated) =
            split_arrow(text).ok_or_else(|| syntax(number, "member line without ` -> `"))?;
        if !is_name(obfuscated) {
            return Err(syntax(number, "invalid obfuscated member name"));
        }
        match parse_member(signature, obfuscated)
            .ok_or_else(|| syntax(number, "invalid member line"))?
        {
            Member::Field(field) => {
                class.fields.push(field);
                self.last = Last::Field;
            }
            Member::Method(method) => {
                class.push_method(*method, follows_method);
                self.last = Last::Method;
            }
        }
        Ok(())
    }
}

fn syntax(line: usize, message: &'static str) -> R8Error {
    R8Error::Syntax { line, message }
}

/// `left -> right` with both sides trimmed and non-empty.
fn split_arrow(text: &str) -> Option<(&str, &str)> {
    let (left, right) = text.split_once(" -> ")?;
    let (left, right) = (left.trim(), right.trim());
    (!left.is_empty() && !right.is_empty()).then_some((left, right))
}

/// A class, type or member name: non-empty, without whitespace, parentheses, `:` or `,`.
fn is_name(text: &str) -> bool {
    !text.is_empty()
        && !text
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | ':' | ','))
}

enum Member {
    Field(FieldMapping),
    Method(Box<MethodMapping>),
}

/// The part of a member line before ` -> `.
fn parse_member(signature: &str, obfuscated: &str) -> Option<Member> {
    let (minified, rest) = if signature.starts_with(|c: char| c.is_ascii_digit()) {
        let (start, rest) = signature.split_once(':')?;
        let (end, rest) = rest.split_once(':')?;
        let range = LineRange {
            start: parse_line(start)?,
            end: parse_line(end)?,
        };
        if range.start > range.end {
            return None;
        }
        (Some(range), rest)
    } else {
        (None, signature)
    };
    let (member_type, rest) = rest.split_once(' ')?;
    let rest = rest.trim_start();
    if !is_name(member_type) {
        return None;
    }
    let Some((qualified, after)) = rest.split_once('(') else {
        // A field: no line information.
        return (minified.is_none() && is_name(rest)).then(|| {
            Member::Field(FieldMapping {
                field_type: member_type.to_owned(),
                name: rest.to_owned(),
                obfuscated: obfuscated.to_owned(),
                synthesized: false,
                residual_signature: None,
            })
        });
    };
    let (arguments, lines) = after.split_once(')')?;
    if !is_name(qualified) || arguments.contains('(') {
        return None;
    }
    let original = match lines {
        "" => None,
        lines => {
            let lines = lines.strip_prefix(':')?;
            let (start, end) = match lines.split_once(':') {
                Some((start, end)) => (start, Some(parse_line(end)?)),
                None => (lines, None),
            };
            Some(OriginalLines {
                start: parse_line(start)?,
                end,
            })
        }
    };
    let (class, name) = match qualified.rsplit_once('.') {
        Some((class, name)) if !class.is_empty() && !name.is_empty() => {
            (Some(class.to_owned()), name)
        }
        Some(_) => return None,
        None => (None, qualified),
    };
    Some(Member::Method(Box::new(MethodMapping {
        minified,
        return_type: member_type.to_owned(),
        class,
        name: name.to_owned(),
        arguments: arguments.to_owned(),
        original,
        obfuscated: obfuscated.to_owned(),
        synthesized: false,
        outline: false,
        outline_callsite: None,
        rewrite_frame: Vec::new(),
        residual_signature: None,
    })))
}

/// A line number: ASCII digits only.
fn parse_line(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Mapping written by R8 9.5.34 with JDK 17 for a small `app.Main`; the stack trace
    /// `a(:1)` ×3, `a(:2)`, `main(:1)` retraces to `depth(Main.java:3)` ×3,
    /// `helper(Main.java:4)`, `lambda$main$0(Main.java:5)`, `main(Main.java:5)`.
    pub(crate) const REAL_MAPPING: &str = "\
# compiler: R8
# compiler_version: 9.5.34
# common_typos_disable
# {\"id\":\"com.android.tools.r8.mapping\",\"version\":\"2.2\"}
# pg_map_id: 8e3a1d84c586fc00d5926217c1f935c339db041cde7998d2355acec03c726f1b
# pg_map_hash: SHA-256 8e3a1d84c586fc00d5926217c1f935c339db041cde7998d2355acec03c726f1b
app.Main -> app.Main:
# {\"id\":\"sourceFile\",\"fileName\":\"Main.java\"}
    1:1:int depth(int):3:3 -> a
    2:2:void helper():4:4 -> a
    2:2:void lambda$main$0():5 -> a
    1:1:void main(java.lang.String[]):5:5 -> main
";

    pub(crate) const REAL_MAP_ID: &str =
        "8e3a1d84c586fc00d5926217c1f935c339db041cde7998d2355acec03c726f1b";

    fn names(stack: &[MethodMapping]) -> Vec<&str> {
        stack.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn parses_the_real_r8_mapping() {
        let mapping = parse(REAL_MAPPING.as_bytes()).expect("valid mapping");
        assert_eq!(mapping.compiler.as_deref(), Some("R8"));
        assert_eq!(mapping.compiler_version.as_deref(), Some("9.5.34"));
        assert_eq!(mapping.pg_map_id.as_deref(), Some(REAL_MAP_ID));
        assert_eq!(
            mapping.pg_map_hash.as_deref(),
            Some(format!("SHA-256 {REAL_MAP_ID}").as_str())
        );
        assert_eq!(mapping.version.as_deref(), Some("2.2"));
        assert!(mapping.warnings.is_empty(), "{:?}", mapping.warnings);
        assert_eq!(mapping.classes().len(), 1);
        let class = mapping.class("app.Main").expect("class is mapped");
        assert_eq!(class.original, "app.Main");
        assert_eq!(class.source_file.as_deref(), Some("Main.java"));
        assert_eq!(class.methods.len(), 4);
        // Two stacks for `a`: `depth` alone, and `helper` inlined into `lambda$main$0`.
        let stacks = class.stacks_named("a");
        assert_eq!(stacks.len(), 2);
        assert_eq!(names(stacks[0]), vec!["depth"]);
        assert_eq!(names(stacks[1]), vec!["helper", "lambda$main$0"]);
        assert_eq!(names(class.stacks_named("main")[0]), vec!["main"]);
        assert!(class.stacks_named("b").is_empty());
        let depth = &stacks[0][0];
        assert_eq!(depth.minified, Some(LineRange { start: 1, end: 1 }));
        assert_eq!(depth.return_type, "int");
        assert_eq!(depth.arguments, "int");
        assert_eq!(
            depth.original,
            Some(OriginalLines {
                start: 3,
                end: Some(3)
            })
        );
        assert_eq!(
            stacks[1][1].original,
            Some(OriginalLines {
                start: 5,
                end: None
            })
        );
        assert!(mapping.approx_bytes() > REAL_MAPPING.len() / 2);
    }

    #[test]
    fn parses_every_member_form() {
        let text = "\
# {'id':'com.android.tools.r8.mapping','version':'2.2'}
com.example.Shop -> a.b:
    int count -> a
    # {\"id\":\"com.android.tools.r8.residualsignature\",\"signature\":\"I\"}
    java.lang.String[] names -> b
    void reset() -> c
    void <init>(int,java.lang.String) -> <init>
    1:3:void open():10:12 -> d
    4:4:int com.example.Util.max(int,int):7 -> d
    4:4:void open():13 -> d
    5:9:void close() -> e
    0:65535:void tick():33:33 -> f
    # {\"id\":\"com.android.tools.r8.residualsignature\",\"signature\":\"()V\"}
com.example.Empty -> a.c:
";
        let mapping = parse(text.as_bytes()).expect("valid mapping");
        let class = mapping.class("a.b").expect("class");
        assert_eq!(
            mapping
                .class_by_original("com.example.Empty")
                .map(|c| c.obfuscated.as_str()),
            Some("a.c")
        );
        assert_eq!(class.fields.len(), 2);
        assert_eq!(class.fields[0].field_type, "int");
        assert_eq!(class.fields[0].residual_signature.as_deref(), Some("I"));
        assert_eq!(class.fields[1].field_type, "java.lang.String[]");
        let reset = class.stacks_named("c")[0][0].clone();
        assert_eq!((reset.minified, reset.original), (None, None));
        assert_eq!(
            class.stacks_named("<init>")[0][0].arguments,
            "int,java.lang.String"
        );
        let open = class.stacks_named("d");
        assert_eq!(open.len(), 2);
        assert_eq!(names(open[0]), vec!["open"]);
        assert_eq!(names(open[1]), vec!["max", "open"]);
        assert_eq!(open[1][0].class.as_deref(), Some("com.example.Util"));
        assert_eq!(open[1][1].class, None);
        let close = &class.stacks_named("e")[0][0];
        assert_eq!(close.minified, Some(LineRange { start: 5, end: 9 }));
        assert_eq!(close.original, None);
        let tick = &class.stacks_named("f")[0][0];
        assert!(
            tick.minified
                .is_some_and(|r| r.contains(0) && r.contains(65_535))
        );
        assert_eq!(tick.residual_signature.as_deref(), Some("()V"));
    }

    #[test]
    fn metadata_attaches_to_the_line_above() {
        let text = "\
# {\"id\":\"com.android.tools.r8.mapping\",\"version\":\"2.2\"}
app.Main$$ExternalSyntheticLambda0 -> app.a:
# {\"id\":\"sourceFile\",\"fileName\":\"R8$$SyntheticClass\"}
# {\"id\":\"com.android.tools.r8.synthesized\"}
    void run() -> run
      # {\"id\":\"com.android.tools.r8.synthesized\"}
outline.Class -> b:
    1:2:int outline() -> a
# {\"id\":\"com.android.tools.r8.outline\"}
some.Class -> c:
    27:27:int outlineCaller(int):0:0 -> s
# {\"id\":\"com.android.tools.r8.outlineCallsite\",\"positions\":{\"1\":4,\"2\":5},\"outline\":\"Lb;a()I\"}
    4:4:void other.Class.inlinee():23:23 -> a
    4:4:void caller(other.Class):7 -> a
    # { id: 'com.android.tools.r8.rewriteFrame', conditions: ['throws(Ljava/lang/NullPointerException;)'], actions: ['removeInnerFrames(1)'] }
";
        let mapping = parse(text.as_bytes()).expect("valid mapping");
        let lambda = mapping.class("app.a").expect("class");
        assert!(lambda.synthesized);
        assert_eq!(lambda.source_file.as_deref(), Some("R8$$SyntheticClass"));
        assert!(lambda.methods[0].synthesized);
        assert!(mapping.class("b").expect("class").methods[0].outline);
        let caller = mapping.class("c").expect("class");
        let callsite = caller.methods[0]
            .outline_callsite
            .as_ref()
            .expect("callsite");
        assert_eq!(callsite.map(1), Some(4));
        let stack = caller.stacks_named("a");
        assert_eq!(names(stack[0]), vec!["inlinee", "caller"]);
        assert!(stack[0][0].rewrite_frame.is_empty());
        assert_eq!(stack[0][1].rewrite_frame.len(), 1);
        assert_eq!(stack[0][1].rewrite_frame[0].remove_inner_frames, vec![1]);
    }

    #[test]
    fn newer_version_is_accepted_with_a_warning() {
        let text = "\
# {\"id\":\"com.android.tools.r8.mapping\",\"version\":\"3.0\"}
app.Gen -> a:
# {\"id\":\"com.android.tools.r8.synthesized\"}
# {\"id\":\"com.android.tools.r8.someFutureThing\",\"value\":1}
    1:1:void run():5:5 -> a
";
        let mapping = parse(text.as_bytes()).expect("a newer version is not corrupt");
        assert_eq!(mapping.version.as_deref(), Some("3.0"));
        assert_eq!(mapping.warnings.len(), 1);
        assert!(
            mapping.warnings[0].contains("3.0"),
            "{:?}",
            mapping.warnings
        );
        assert!(
            mapping.warnings[0].contains("2.2"),
            "{:?}",
            mapping.warnings
        );
        // What it knows still applies; what it does not know is a comment.
        let class = mapping.class("a").expect("class");
        assert!(class.synthesized);
        assert_eq!(class.methods.len(), 1);
    }

    #[test]
    fn metadata_of_a_later_version_than_in_force_is_a_comment() {
        // No version entry: version 0 knows only `sourceFile`.
        let text = "\
app.Gen -> a:
# {\"id\":\"sourceFile\",\"fileName\":\"Gen.kt\"}
# {\"id\":\"com.android.tools.r8.synthesized\"}
    1:1:void run():5:5 -> a
# {\"id\":\"com.android.tools.r8.mapping\",\"version\":\"1.0\"}
    2:2:void stop():6:6 -> b
# {\"id\":\"com.android.tools.r8.synthesized\"}
# {\"id\":\"com.android.tools.r8.outline\"}
";
        let mapping = parse(text.as_bytes()).expect("valid mapping");
        assert!(mapping.warnings.is_empty());
        let class = mapping.class("a").expect("class");
        assert_eq!(class.source_file.as_deref(), Some("Gen.kt"));
        assert!(!class.synthesized);
        assert!(class.methods[1].synthesized);
        assert!(!class.methods[1].outline, "outline needs version 2.0");
    }

    #[test]
    fn duplicate_obfuscated_class_keeps_the_first() {
        let text = "a.One -> x:\na.Two -> x:\n";
        let mapping = parse(text.as_bytes()).expect("valid mapping");
        assert_eq!(
            mapping.class("x").map(|c| c.original.as_str()),
            Some("a.One")
        );
        assert_eq!(mapping.warnings.len(), 1);
    }

    #[test]
    fn corrupt_mappings_are_errors() {
        let cases: [(&[u8], R8Error); 9] = [
            (b"", R8Error::NoClasses),
            (b"# compiler: R8\n", R8Error::NoClasses),
            (b"app.Main -> a:\n\xff\n", R8Error::NotUtf8),
            (
                b"    1:1:void a() -> b\n",
                syntax(1, "member line before any class line"),
            ),
            (b"app.Main a:\n", syntax(1, "class line without ` -> `")),
            (b"app Main -> a:\n", syntax(1, "invalid class name")),
            (
                b"app.Main -> a:\n    x:1:void a() -> b\n",
                syntax(2, "invalid member line"),
            ),
            (
                b"app.Main -> a:\n    3:1:void a():1:2 -> b\n",
                syntax(2, "invalid member line"),
            ),
            (
                b"app.Main -> a:\n    1:1:void a():x -> b\n",
                syntax(2, "invalid member line"),
            ),
        ];
        for (bytes, expected) in cases {
            assert_eq!(
                parse(bytes),
                Err(expected),
                "{:?}",
                String::from_utf8_lossy(bytes)
            );
        }
        for bad in [
            "app.Main -> a:\n    void a() ->\n",
            "app.Main -> a:\n    1:1:int count -> a\n",
            "app.Main -> a:\n    void (int) -> a\n",
            "app.Main -> a:\n    void a(int -> b\n",
            "app.Main -> a:\n    void .a() -> b\n",
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }
}
