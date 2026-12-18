//! Own decoder for ECMA-426 source maps (contract §4.2): regular and index maps, base64 VLQ
//! mappings, `sourceRoot`, `sourcesContent`, `ignoreList`, and lookups by generated position.
//!
//! Problems come in the two levels of the draft. A [`SourceMapError`] is a thrown error: the map
//! cannot be used. An [`OptionalError`] is one the draft lets an implementation report while
//! decoding goes on; [`decode`] collects them next to the map and the caller decides (the
//! conformance runner treats any of them as an invalid map, symbolication uses the map anyway).
//!
//! Sources are not URL-resolved against a base URL: a source is `sourceRoot` (with a trailing `/`
//! added if missing; an empty `sourceRoot` adds nothing) followed by the `sources` entry, as a
//! string.

mod mappings;
pub mod text;

use std::fmt;

use serde_json::{Map, Value};

pub use mappings::SyntaxIssue;
use mappings::{Columns, NONE};

/// Optional errors kept per decode; the rest are only counted in [`Decoded::omitted_errors`].
pub const MAX_REPORTED_ERRORS: usize = 64;

/// A thrown error of the draft: the source map cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceMapError {
    #[error("source map is not valid JSON: {0}")]
    InvalidJson(String),
    #[error("source map is not a JSON object")]
    NotAnObject,
    #[error("`mappings` is missing or not a string")]
    MappingsNotString,
    #[error("`sources` is missing or not an array")]
    SourcesNotArray,
    #[error("`sections` is not an array")]
    SectionsNotArray,
    #[error("section {section}: `offset` is missing or not an object")]
    OffsetNotObject { section: usize },
    #[error("section {section}: `map` is missing or not an object")]
    SectionMapNotObject { section: usize },
    #[error("`mappings` has a VLQ beyond 32 bits at byte {offset}")]
    VlqOutOfRange { offset: usize },
}

/// An optional error of the draft; decoding went on as the draft describes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OptionalErrorKind {
    #[error("`version` is not 3")]
    VersionNot3,
    #[error("`file` is not a string")]
    FileNotString,
    #[error("`sourceRoot` is not a string")]
    SourceRootNotString,
    #[error("`{field}` is not an array")]
    NotAnArray { field: &'static str },
    #[error("`{field}[{index}]` has the wrong type")]
    InvalidEntry { field: &'static str, index: usize },
    #[error("`{field}[{index}]` is {value}, but there are {sources} sources")]
    IgnoreListOutOfRange {
        field: &'static str,
        index: usize,
        value: u64,
        sources: usize,
    },
    #[error("`mappings` does not match the grammar at byte {offset}: {issue}")]
    MappingsSyntax { offset: usize, issue: SyntaxIssue },
    #[error("negative generated column on generated line {line}")]
    NegativeGeneratedColumn { line: u64 },
    #[error("generated position beyond 32 bits on generated line {line}")]
    GeneratedPositionTooLarge { line: u64 },
    #[error("source index {index} out of range at generated {line}:{column}")]
    SourceIndexOutOfRange { line: u64, column: i64, index: i64 },
    #[error("original line {value} out of range at generated {line}:{column}")]
    OriginalLineOutOfRange { line: u64, column: i64, value: i64 },
    #[error("original column {value} out of range at generated {line}:{column}")]
    OriginalColumnOutOfRange { line: u64, column: i64, value: i64 },
    #[error("name index {index} out of range at generated {line}:{column}")]
    NameIndexOutOfRange { line: u64, column: i64, index: i64 },
    /// Not an error in the draft's algorithm, but tc39/source-map-tests marks an index map with
    /// `mappings` as invalid (`indexMapInvalidBaseMappings`); the field is ignored.
    #[error("index map has a `mappings` field")]
    IndexMapWithMappings,
    #[error("section is not an object")]
    SectionNotObject,
    #[error("`offset.line` is not a non-negative 32-bit integer")]
    OffsetLineInvalid,
    #[error("`offset.column` is not a non-negative 32-bit integer")]
    OffsetColumnInvalid,
    #[error("section starts before the previous section")]
    SectionsUnordered,
    #[error("section starts at or before the last mapping of the previous section")]
    SectionsOverlap,
    #[error("section map is itself an index map")]
    NestedIndexMap,
    #[error("section map cannot be decoded: {0}")]
    SectionUnusable(SourceMapError),
}

/// An optional error and the index map section it comes from, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionalError {
    pub section: Option<usize>,
    pub kind: OptionalErrorKind,
}

impl fmt::Display for OptionalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.section {
            Some(section) => write!(f, "section {section}: {}", self.kind),
            None => write!(f, "{}", self.kind),
        }
    }
}

impl std::error::Error for OptionalError {}

#[derive(Debug, Default)]
struct ErrorSink {
    errors: Vec<OptionalError>,
    omitted: usize,
    section: Option<usize>,
}

impl ErrorSink {
    fn push(&mut self, kind: OptionalErrorKind) {
        if self.errors.len() < MAX_REPORTED_ERRORS {
            self.errors.push(OptionalError {
                section: self.section,
                kind,
            });
        } else {
            self.omitted += 1;
        }
    }
}

/// Result of [`decode`]: the usable map and the optional errors found while decoding it.
#[derive(Debug)]
pub struct Decoded {
    pub map: SourceMap,
    /// The first [`MAX_REPORTED_ERRORS`] optional errors, in the order they were found.
    pub errors: Vec<OptionalError>,
    /// Optional errors found beyond [`MAX_REPORTED_ERRORS`].
    pub omitted_errors: usize,
}

impl Decoded {
    /// True when the draft reports no error at all for this map.
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty() && self.omitted_errors == 0
    }
}

/// A Decoded Source Record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// `sourceRoot` plus the `sources` entry; `None` when the entry is null or not a string.
    pub url: Option<String>,
    /// The `sourcesContent` entry at the same index, if any.
    pub content: Option<String>,
    /// Listed in `ignoreList` (or in `x_google_ignoreList` when `ignoreList` is absent).
    pub ignored: bool,
}

/// Original side of a mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OriginalPosition<'a> {
    /// Index into [`SourceMap::sources`].
    pub source_index: u32,
    pub source: &'a Source,
    /// Base 0.
    pub line: u32,
    /// Base 0, UTF-16 code units.
    pub column: u32,
}

/// A Decoded Mapping Record, borrowed from its [`SourceMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapping<'a> {
    /// Base 0, absolute in the generated file (index map offsets already applied).
    pub generated_line: u32,
    /// Base 0, UTF-16 code units, absolute in the generated file.
    pub generated_column: u32,
    /// `None` for 1-field segments and when the source index or original line or column was
    /// invalid.
    pub original: Option<OriginalPosition<'a>>,
    pub name: Option<&'a str>,
}

/// Range of mappings decoded from one section; a regular map has one section at (0, 0).
#[derive(Debug, Clone, Copy)]
struct Section {
    offset: (u32, u32),
    start: usize,
    end: usize,
}

/// A decoded source map in compact form.
///
/// Mappings live in flat columns with absolute generated positions, grouped by section in list
/// order and sorted by (line, column) within each section. Sources and names of every section
/// are concatenated, and each mapping's indices point into those concatenated lists.
#[derive(Debug)]
pub struct SourceMap {
    file: Option<String>,
    index_map: bool,
    sources: Vec<Source>,
    names: Vec<String>,
    sections: Vec<Section>,
    /// Section offsets never decrease, so sections can be binary searched by offset.
    sections_sorted: bool,
    gen_line: Vec<u32>,
    gen_col: Vec<u32>,
    source: Vec<u32>,
    orig_line: Vec<u32>,
    orig_col: Vec<u32>,
    name: Vec<u32>,
}

/// Decodes a source map (ParseSourceMap of the draft, without URL resolution).
///
/// An object with a `sections` key is an index map. In an index map, a section whose map fails
/// to decode, or is itself an index map, is skipped with an optional error, as the draft says.
pub fn decode(input: &[u8]) -> Result<Decoded, SourceMapError> {
    let json: Value =
        serde_json::from_slice(input).map_err(|e| SourceMapError::InvalidJson(e.to_string()))?;
    let Value::Object(mut root) = json else {
        return Err(SourceMapError::NotAnObject);
    };
    let mut sink = ErrorSink::default();
    let map = if root.contains_key("sections") {
        decode_index(root, &mut sink)?
    } else {
        let part = decode_regular(&mut root, &mut sink)?;
        let mut map = SourceMap::empty(part.file.clone(), false);
        map.append_section((0, 0), part, &mut sink);
        map.finish()
    };
    Ok(Decoded {
        map,
        errors: sink.errors,
        omitted_errors: sink.omitted,
    })
}

/// A regular map decoded with positions relative to itself.
struct Part {
    file: Option<String>,
    sources: Vec<Source>,
    names: Vec<String>,
    columns: Columns,
}

/// DecodeSourceMap (§9.1.2).
fn decode_regular(
    obj: &mut Map<String, Value>,
    sink: &mut ErrorSink,
) -> Result<Part, SourceMapError> {
    check_version(obj, sink);
    let Some(Value::String(raw)) = obj.remove("mappings") else {
        return Err(SourceMapError::MappingsNotString);
    };
    if !matches!(obj.get("sources"), Some(Value::Array(_))) {
        return Err(SourceMapError::SourcesNotArray);
    }
    let file = optional_string(obj, "file", OptionalErrorKind::FileNotString, sink);
    let source_root = optional_string(
        obj,
        "sourceRoot",
        OptionalErrorKind::SourceRootNotString,
        sink,
    );
    let sources = list_of_optional_strings(obj, "sources", sink);
    let contents = list_of_optional_strings(obj, "sourcesContent", sink);
    let ignored = ignore_list(obj, sources.len(), sink);
    let sources = decode_sources(source_root, sources, contents, &ignored);
    let names = list_of_strings(obj, "names", sink);
    let columns = mappings::decode(&raw, sources.len(), names.len(), sink)?;
    Ok(Part {
        file,
        sources,
        names,
        columns,
    })
}

/// DecodeIndexSourceMap (§10.1).
fn decode_index(
    mut root: Map<String, Value>,
    sink: &mut ErrorSink,
) -> Result<SourceMap, SourceMapError> {
    let Some(Value::Array(sections)) = root.remove("sections") else {
        return Err(SourceMapError::SectionsNotArray);
    };
    check_version(&root, sink);
    let file = optional_string(&mut root, "file", OptionalErrorKind::FileNotString, sink);
    if root.contains_key("mappings") {
        sink.push(OptionalErrorKind::IndexMapWithMappings);
    }

    let mut map = SourceMap::empty(file, true);
    let mut previous_offset: Option<(u32, u32)> = None;
    let mut previous_last: Option<(u32, u32)> = None;
    for (index, section) in sections.into_iter().enumerate() {
        sink.section = Some(index);
        let Value::Object(mut section) = section else {
            sink.push(OptionalErrorKind::SectionNotObject);
            continue;
        };
        let Some(Value::Object(offset)) = section.get("offset") else {
            return Err(SourceMapError::OffsetNotObject { section: index });
        };
        let line = offset_field(offset.get("line"));
        let column = offset_field(offset.get("column"));
        if line.is_none() {
            sink.push(OptionalErrorKind::OffsetLineInvalid);
        }
        if column.is_none() {
            sink.push(OptionalErrorKind::OffsetColumnInvalid);
        }
        let offset = (line.unwrap_or(0), column.unwrap_or(0));
        if previous_offset.is_some_and(|previous| offset < previous) {
            sink.push(OptionalErrorKind::SectionsUnordered);
        }
        // A section starting at the previous section's last mapping would give that generated
        // position two mappings: tc39/source-map-tests marks it invalid (`indexMapInvalidOverlap`).
        if previous_last.is_some_and(|previous| offset <= previous) {
            sink.push(OptionalErrorKind::SectionsOverlap);
        }
        let Some(Value::Object(mut section_map)) = section.remove("map") else {
            return Err(SourceMapError::SectionMapNotObject { section: index });
        };
        if section_map.contains_key("sections") {
            sink.push(OptionalErrorKind::NestedIndexMap);
        } else {
            match decode_regular(&mut section_map, sink) {
                Err(error) => sink.push(OptionalErrorKind::SectionUnusable(error)),
                Ok(part) => {
                    if let Some(last) = map.append_section(offset, part, sink) {
                        previous_last = Some(last);
                    }
                }
            }
        }
        previous_offset = Some(offset);
    }
    sink.section = None;
    Ok(map.finish())
}

fn check_version(obj: &Map<String, Value>, sink: &mut ErrorSink) {
    if obj.get("version").and_then(Value::as_f64) != Some(3.0) {
        sink.push(OptionalErrorKind::VersionNot3);
    }
}

/// A non-negative integral JSON number (1 and 1.0 alike), as the draft's array indexes.
fn array_index(value: &Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    let f = value.as_f64()?;
    (f >= 0.0 && f.fract() == 0.0 && f <= 9_007_199_254_740_991.0).then_some(f as u64)
}

/// An offset coordinate: the draft wants an integral number and Position Records are
/// non-negative; anything else (including values past 32 bits) is an optional error read as 0.
fn offset_field(value: Option<&Value>) -> Option<u32> {
    value
        .and_then(array_index)
        .and_then(|n| u32::try_from(n).ok())
}

/// GetOptionalString (§9.1.2.1).
fn optional_string(
    obj: &mut Map<String, Value>,
    key: &str,
    error: OptionalErrorKind,
    sink: &mut ErrorSink,
) -> Option<String> {
    match obj.remove(key) {
        None => None,
        Some(Value::String(s)) => Some(s),
        Some(_) => {
            sink.push(error);
            None
        }
    }
}

/// The array under `key`, or `None` when missing; a non-array is an optional error.
fn optional_array(
    obj: &mut Map<String, Value>,
    key: &'static str,
    sink: &mut ErrorSink,
) -> Option<Vec<Value>> {
    match obj.remove(key) {
        None => None,
        Some(Value::Array(items)) => Some(items),
        Some(_) => {
            sink.push(OptionalErrorKind::NotAnArray { field: key });
            None
        }
    }
}

/// GetOptionalListOfOptionalStrings (§9.1.2.3).
fn list_of_optional_strings(
    obj: &mut Map<String, Value>,
    key: &'static str,
    sink: &mut ErrorSink,
) -> Vec<Option<String>> {
    let items = optional_array(obj, key, sink).unwrap_or_default();
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| match item {
            Value::String(s) => Some(s),
            Value::Null => None,
            _ => {
                sink.push(OptionalErrorKind::InvalidEntry { field: key, index });
                None
            }
        })
        .collect()
}

/// GetOptionalListOfStrings (§9.1.2.2): a non-string entry becomes the empty string.
fn list_of_strings(
    obj: &mut Map<String, Value>,
    key: &'static str,
    sink: &mut ErrorSink,
) -> Vec<String> {
    let items = optional_array(obj, key, sink).unwrap_or_default();
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| match item {
            Value::String(s) => s,
            _ => {
                sink.push(OptionalErrorKind::InvalidEntry { field: key, index });
                String::new()
            }
        })
        .collect()
}

/// GetOptionalListOfArrayIndexes (§9.1.2.4) over `ignoreList`, or over `x_google_ignoreList`
/// when `ignoreList` is absent. Returns one flag per source.
///
/// An index past the last source is also reported as an optional error: tc39/source-map-tests
/// marks it invalid (`ignoreListOutOfBounds1`).
fn ignore_list(obj: &mut Map<String, Value>, sources: usize, sink: &mut ErrorSink) -> Vec<bool> {
    let field = if obj.contains_key("ignoreList") {
        "ignoreList"
    } else {
        "x_google_ignoreList"
    };
    let mut ignored = vec![false; sources];
    let Some(items) = optional_array(obj, field, sink) else {
        return ignored;
    };
    for (index, item) in items.iter().enumerate() {
        match array_index(item) {
            None => sink.push(OptionalErrorKind::InvalidEntry { field, index }),
            Some(value) => match usize::try_from(value).ok().and_then(|i| ignored.get_mut(i)) {
                Some(flag) => *flag = true,
                None => sink.push(OptionalErrorKind::IgnoreListOutOfRange {
                    field,
                    index,
                    value,
                    sources,
                }),
            },
        }
    }
    ignored
}

/// DecodeSourceMapSources (§9.3.1) without URL parsing.
fn decode_sources(
    source_root: Option<String>,
    sources: Vec<Option<String>>,
    contents: Vec<Option<String>>,
    ignored: &[bool],
) -> Vec<Source> {
    // An empty `sourceRoot` adds no prefix: tc39/source-map-tests expects `sourceRoot: ""` to
    // leave the sources as written (`transitiveMapping`), not to turn them into `/<source>`.
    let prefix = source_root.filter(|root| !root.is_empty()).map(|root| {
        if root.ends_with('/') {
            root
        } else {
            root + "/"
        }
    });
    let mut contents = contents.into_iter();
    sources
        .into_iter()
        .enumerate()
        .map(|(index, source)| Source {
            url: source.map(|s| match &prefix {
                Some(prefix) => format!("{prefix}{s}"),
                None => s,
            }),
            content: contents.next().flatten(),
            ignored: ignored.get(index).copied().unwrap_or(false),
        })
        .collect()
}

/// Index into the concatenated sources or names lists, or [`NONE`].
fn rebase(base: usize, index: u32) -> u32 {
    if index == NONE {
        return NONE;
    }
    base.checked_add(index as usize)
        .and_then(|i| u32::try_from(i).ok())
        .filter(|&i| i != NONE)
        .unwrap_or(NONE)
}

impl SourceMap {
    fn empty(file: Option<String>, index_map: bool) -> Self {
        SourceMap {
            file,
            index_map,
            sources: Vec::new(),
            names: Vec::new(),
            sections: Vec::new(),
            sections_sorted: true,
            gen_line: Vec::new(),
            gen_col: Vec::new(),
            source: Vec::new(),
            orig_line: Vec::new(),
            orig_col: Vec::new(),
            name: Vec::new(),
        }
    }

    /// Appends a decoded map at `offset`: the offset line applies to every mapping, the offset
    /// column only to the mappings on the map's first line. Returns the last appended position.
    fn append_section(
        &mut self,
        offset: (u32, u32),
        part: Part,
        sink: &mut ErrorSink,
    ) -> Option<(u32, u32)> {
        let source_base = self.sources.len();
        let name_base = self.names.len();
        let start = self.gen_line.len();
        let cols = &part.columns;
        let mut last = None;
        for i in 0..cols.len() {
            let local_line = cols.gen_line[i];
            let line = u64::from(offset.0) + u64::from(local_line);
            let column = if local_line == 0 {
                u64::from(offset.1) + u64::from(cols.gen_col[i])
            } else {
                u64::from(cols.gen_col[i])
            };
            let (Ok(line), Ok(column)) = (u32::try_from(line), u32::try_from(column)) else {
                sink.push(OptionalErrorKind::GeneratedPositionTooLarge { line });
                continue;
            };
            let source = rebase(source_base, cols.source[i]);
            self.gen_line.push(line);
            self.gen_col.push(column);
            self.source.push(source);
            self.orig_line
                .push(if source == NONE { 0 } else { cols.orig_line[i] });
            self.orig_col
                .push(if source == NONE { 0 } else { cols.orig_col[i] });
            self.name.push(rebase(name_base, cols.name[i]));
            last = Some((line, column));
        }
        self.sources.extend(part.sources);
        self.names.extend(part.names);
        if let Some(previous) = self.sections.last()
            && offset < previous.offset
        {
            self.sections_sorted = false;
        }
        self.sections.push(Section {
            offset,
            start,
            end: self.gen_line.len(),
        });
        last
    }

    fn finish(mut self) -> Self {
        self.sources.shrink_to_fit();
        self.names.shrink_to_fit();
        self.sections.shrink_to_fit();
        self.gen_line.shrink_to_fit();
        self.gen_col.shrink_to_fit();
        self.source.shrink_to_fit();
        self.orig_line.shrink_to_fit();
        self.orig_col.shrink_to_fit();
        self.name.shrink_to_fit();
        self
    }

    /// The `file` field, if it was a string.
    pub fn file(&self) -> Option<&str> {
        self.file.as_deref()
    }

    /// Whether the map was an index map (`sections`).
    pub fn is_index_map(&self) -> bool {
        self.index_map
    }

    /// Decoded sources of every section, concatenated in section order.
    pub fn sources(&self) -> &[Source] {
        &self.sources
    }

    pub fn source(&self, index: u32) -> Option<&Source> {
        self.sources.get(index as usize)
    }

    /// `names` of every section, concatenated in section order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Number of decoded sections; 1 for a regular map.
    pub fn section_count(&self) -> usize {
        self.sections.len()
    }

    pub fn mapping_count(&self) -> usize {
        self.gen_line.len()
    }

    /// Mapping `index` in storage order (sections in list order, each sorted by position).
    pub fn mapping(&self, index: usize) -> Option<Mapping<'_>> {
        (index < self.mapping_count()).then(|| self.view(index))
    }

    /// GetOriginalPositions (§12.1): finds the last mapping whose generated (line, column) is at
    /// or before the query, comparing line first and column second, and returns every mapping at
    /// exactly that generated position in list order. Line and column are base 0, the column in
    /// UTF-16 code units. Empty when no mapping is at or before the query.
    ///
    /// In an index map the search takes the last section whose offset is at or before the query
    /// and binary searches it; if it has no mapping at or before the query, the previous sections
    /// are tried, which matches the draft's reverse scan over the concatenated list.
    pub fn original_positions(&self, line: u32, column: u32) -> Vec<Mapping<'_>> {
        let Some(found) = self.last_at_or_before((line, column)) else {
            return Vec::new();
        };
        let position = self.position(found);
        let mut out = Vec::new();
        for section in &self.sections[..self.candidate_sections(position)] {
            if section.offset > position {
                continue;
            }
            let lo = self.partition(section.start, section.end, |p| p < position);
            let hi = self.partition(lo, section.end, |p| p <= position);
            out.extend((lo..hi).map(|i| self.view(i)));
        }
        out
    }

    /// The first of [`SourceMap::original_positions`], the one rastro uses.
    pub fn lookup(&self, line: u32, column: u32) -> Option<Mapping<'_>> {
        self.original_positions(line, column).into_iter().next()
    }

    /// Mappings whose generated position is at or before (`line`, `column`), base 0 and UTF-16,
    /// from the closest backwards. In a map with ordered, non-overlapping sections the order is
    /// strictly by descending position (ties in reverse list order); with overlapping sections it
    /// walks each section backwards, last section first.
    pub fn mappings_before(&self, line: u32, column: u32) -> MappingsBefore<'_> {
        let query = (line, column);
        MappingsBefore {
            map: self,
            query,
            sections_left: self.candidate_sections(query),
            next: 0,
            start: 0,
        }
    }

    /// Estimated heap and inline size in bytes, for the symbol cache's weigher.
    pub fn approx_bytes(&self) -> usize {
        let strings = |s: &Option<String>| s.as_ref().map_or(0, String::capacity);
        size_of::<Self>()
            + strings(&self.file)
            + self.sources.capacity() * size_of::<Source>()
            + self
                .sources
                .iter()
                .map(|s| strings(&s.url) + strings(&s.content))
                .sum::<usize>()
            + self.names.capacity() * size_of::<String>()
            + self.names.iter().map(String::capacity).sum::<usize>()
            + self.sections.capacity() * size_of::<Section>()
            + (self.gen_line.capacity()
                + self.gen_col.capacity()
                + self.source.capacity()
                + self.orig_line.capacity()
                + self.orig_col.capacity()
                + self.name.capacity())
                * size_of::<u32>()
    }

    fn position(&self, i: usize) -> (u32, u32) {
        (self.gen_line[i], self.gen_col[i])
    }

    /// First index in `[start, end)` where `pred` turns false; `pred` must be monotone there.
    fn partition(
        &self,
        mut start: usize,
        mut end: usize,
        pred: impl Fn((u32, u32)) -> bool,
    ) -> usize {
        while start < end {
            let mid = start + (end - start) / 2;
            if pred(self.position(mid)) {
                start = mid + 1;
            } else {
                end = mid;
            }
        }
        start
    }

    /// Number of leading sections that may hold a mapping at or before `query`.
    fn candidate_sections(&self, query: (u32, u32)) -> usize {
        if self.sections_sorted {
            self.sections.partition_point(|s| s.offset <= query)
        } else {
            self.sections.len()
        }
    }

    fn last_at_or_before(&self, query: (u32, u32)) -> Option<usize> {
        for section in self.sections[..self.candidate_sections(query)].iter().rev() {
            if section.offset > query {
                continue;
            }
            let upper = self.partition(section.start, section.end, |p| p <= query);
            if upper > section.start {
                return Some(upper - 1);
            }
        }
        None
    }

    fn view(&self, i: usize) -> Mapping<'_> {
        let source = self.source[i];
        let original = if source == NONE {
            None
        } else {
            self.sources
                .get(source as usize)
                .map(|src| OriginalPosition {
                    source_index: source,
                    source: src,
                    line: self.orig_line[i],
                    column: self.orig_col[i],
                })
        };
        let name = self.name[i];
        Mapping {
            generated_line: self.gen_line[i],
            generated_column: self.gen_col[i],
            original,
            name: if name == NONE {
                None
            } else {
                self.names.get(name as usize).map(String::as_str)
            },
        }
    }
}

/// Iterator returned by [`SourceMap::mappings_before`].
pub struct MappingsBefore<'a> {
    map: &'a SourceMap,
    query: (u32, u32),
    sections_left: usize,
    /// One past the next mapping to yield in the current section.
    next: usize,
    start: usize,
}

impl<'a> Iterator for MappingsBefore<'a> {
    type Item = Mapping<'a>;

    fn next(&mut self) -> Option<Mapping<'a>> {
        loop {
            if self.next > self.start {
                self.next -= 1;
                return Some(self.map.view(self.next));
            }
            if self.sections_left == 0 {
                return None;
            }
            self.sections_left -= 1;
            let section = self.map.sections[self.sections_left];
            if section.offset > self.query {
                continue;
            }
            let query = self.query;
            self.start = section.start;
            self.next = self
                .map
                .partition(section.start, section.end, |p| p <= query);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_str(text: &str) -> Decoded {
        decode(text.as_bytes()).expect("no mandatory error")
    }

    fn kinds(decoded: &Decoded) -> Vec<OptionalErrorKind> {
        decoded.errors.iter().map(|e| e.kind.clone()).collect()
    }

    /// (source url, line, column, name) of a lookup.
    fn resolve(
        map: &SourceMap,
        line: u32,
        column: u32,
    ) -> Option<(String, u32, u32, Option<String>)> {
        let mapping = map.lookup(line, column)?;
        let original = mapping.original?;
        Some((
            original.source.url.clone().unwrap_or_default(),
            original.line,
            original.column,
            mapping.name.map(str::to_owned),
        ))
    }

    fn at(
        source: &str,
        line: u32,
        column: u32,
        name: Option<&str>,
    ) -> Option<(String, u32, u32, Option<String>)> {
        Some((source.to_owned(), line, column, name.map(str::to_owned)))
    }

    #[test]
    fn decodes_a_regular_map() {
        let decoded = decode_str(
            r#"{"version":3,"file":"out.js","sources":["a.js"],"sourcesContent":["let x;"],
                "names":["x"],"mappings":"AAAA,IAAIA","unknown":true}"#,
        );
        assert!(decoded.is_clean(), "{:?}", decoded.errors);
        let map = &decoded.map;
        assert_eq!(map.file(), Some("out.js"));
        assert!(!map.is_index_map());
        assert_eq!(map.mapping_count(), 2);
        assert_eq!(map.sources()[0].content.as_deref(), Some("let x;"));
        assert_eq!(resolve(map, 0, 4), at("a.js", 0, 4, Some("x")));
        assert_eq!(resolve(map, 0, 2), at("a.js", 0, 0, None));
    }

    #[test]
    fn mandatory_errors() {
        let cases = [
            ("{", None),
            ("[]", Some(SourceMapError::NotAnObject)),
            (
                r#"{"version":3,"sources":[]}"#,
                Some(SourceMapError::MappingsNotString),
            ),
            (
                r#"{"version":3,"sources":[],"mappings":7}"#,
                Some(SourceMapError::MappingsNotString),
            ),
            (
                r#"{"version":3,"mappings":""}"#,
                Some(SourceMapError::SourcesNotArray),
            ),
            (
                r#"{"version":3,"sources":"a.js","mappings":""}"#,
                Some(SourceMapError::SourcesNotArray),
            ),
            (
                r#"{"version":3,"sections":{}}"#,
                Some(SourceMapError::SectionsNotArray),
            ),
            (
                r#"{"version":3,"sections":[{"map":{"version":3,"sources":[],"mappings":""}}]}"#,
                Some(SourceMapError::OffsetNotObject { section: 0 }),
            ),
            (
                r#"{"version":3,"sections":[{"offset":{"line":0,"column":0},"map":"x.map"}]}"#,
                Some(SourceMapError::SectionMapNotObject { section: 0 }),
            ),
            (
                r#"{"version":3,"sources":["a.js"],"mappings":"AAAA,ggggggE"}"#,
                Some(SourceMapError::VlqOutOfRange { offset: 5 }),
            ),
        ];
        for (text, expected) in cases {
            let error = decode(text.as_bytes()).expect_err(text);
            match expected {
                Some(expected) => assert_eq!(error, expected, "{text}"),
                None => assert!(matches!(error, SourceMapError::InvalidJson(_)), "{text}"),
            }
        }
    }

    #[test]
    fn version_other_than_3_is_optional() {
        for version in [r#""3""#, "2", "4", "null"] {
            let text = format!(r#"{{"version":{version},"sources":[],"mappings":""}}"#);
            assert_eq!(
                kinds(&decode_str(&text)),
                vec![OptionalErrorKind::VersionNot3]
            );
        }
        let missing = decode_str(r#"{"sources":[],"mappings":""}"#);
        assert_eq!(kinds(&missing), vec![OptionalErrorKind::VersionNot3]);
        assert!(decode_str(r#"{"version":3.0,"sources":[],"mappings":""}"#).is_clean());
    }

    #[test]
    fn segments_with_two_or_three_fields_make_the_mappings_empty() {
        for mappings in ["AA", "AAA"] {
            let text = format!(r#"{{"version":3,"sources":["a.js"],"mappings":"{mappings}"}}"#);
            let decoded = decode_str(&text);
            assert_eq!(decoded.map.mapping_count(), 0);
            assert!(matches!(
                kinds(&decoded).as_slice(),
                [OptionalErrorKind::MappingsSyntax {
                    issue: SyntaxIssue::FieldCount(_),
                    ..
                }]
            ));
        }
    }

    #[test]
    fn source_or_name_index_out_of_range_nulls_the_field() {
        let decoded =
            decode_str(r#"{"version":3,"sources":["a.js"],"names":["n"],"mappings":"ACAA,CDAAC"}"#);
        let map = &decoded.map;
        assert_eq!(map.mapping_count(), 2);
        let first = map.lookup(0, 0).expect("mapping at 0:0");
        assert_eq!(first.original, None);
        let second = map.lookup(0, 1).expect("mapping at 0:1");
        assert_eq!(second.original.map(|o| o.source_index), Some(0));
        assert_eq!(second.name, None);
        assert!(matches!(
            kinds(&decoded).as_slice(),
            [
                OptionalErrorKind::SourceIndexOutOfRange { index: 1, .. },
                OptionalErrorKind::NameIndexOutOfRange { index: 1, .. }
            ]
        ));
    }

    #[test]
    fn negative_generated_column_skips_the_segment() {
        let decoded = decode_str(r#"{"version":3,"sources":["a.js"],"mappings":"AAAA,DAAA"}"#);
        assert_eq!(decoded.map.mapping_count(), 1);
        assert_eq!(
            kinds(&decoded),
            vec![OptionalErrorKind::NegativeGeneratedColumn { line: 0 }]
        );
    }

    #[test]
    fn source_root_gets_a_slash_when_missing() {
        let url = |root: &str| {
            let text = format!(
                r#"{{"version":3,"sourceRoot":{root},"sources":["a.js",null],"mappings":""}}"#
            );
            let decoded = decode_str(&text);
            assert!(decoded.is_clean(), "{:?}", decoded.errors);
            assert_eq!(decoded.map.sources()[1].url, None);
            decoded.map.sources()[0].url.clone()
        };
        assert_eq!(url(r#""src""#), Some("src/a.js".to_owned()));
        assert_eq!(url(r#""src/""#), Some("src/a.js".to_owned()));
        assert_eq!(
            url(r#""https://example.com/app/""#),
            Some("https://example.com/app/a.js".to_owned())
        );
        // An empty root adds nothing, as tc39/source-map-tests expects (`transitiveMapping`).
        assert_eq!(url(r#""""#), Some("a.js".to_owned()));

        let no_root = decode_str(r#"{"version":3,"sources":["a.js"],"mappings":""}"#);
        assert_eq!(no_root.map.sources()[0].url.as_deref(), Some("a.js"));
        let bad_root =
            decode_str(r#"{"version":3,"sourceRoot":1,"sources":["a.js"],"mappings":""}"#);
        assert_eq!(
            kinds(&bad_root),
            vec![OptionalErrorKind::SourceRootNotString]
        );
        assert_eq!(bad_root.map.sources()[0].url.as_deref(), Some("a.js"));
    }

    #[test]
    fn sources_content_and_names_entries() {
        let decoded = decode_str(
            r#"{"version":3,"sources":["a.js",1,"c.js"],"sourcesContent":["A",null],
                "names":["x",2],"mappings":""}"#,
        );
        let sources = decoded.map.sources();
        assert_eq!(sources[0].content.as_deref(), Some("A"));
        assert_eq!(sources[1].url, None);
        assert_eq!(sources[1].content, None);
        assert_eq!(sources[2].content, None);
        assert_eq!(decoded.map.names(), ["x".to_owned(), String::new()]);
        assert_eq!(
            kinds(&decoded),
            vec![
                OptionalErrorKind::InvalidEntry {
                    field: "sources",
                    index: 1
                },
                OptionalErrorKind::InvalidEntry {
                    field: "names",
                    index: 1
                },
            ]
        );
    }

    #[test]
    fn ignore_list_marks_sources() {
        let ignored = |extra: &str| {
            let text = format!(r#"{{"version":3,"sources":["a.js","b.js"],"mappings":""{extra}}}"#);
            let decoded = decode_str(&text);
            let flags: Vec<bool> = decoded.map.sources().iter().map(|s| s.ignored).collect();
            (flags, kinds(&decoded))
        };
        assert_eq!(ignored(r#","ignoreList":[1]"#), (vec![false, true], vec![]));
        assert_eq!(ignored(r#","ignoreList":[]"#), (vec![false, false], vec![]));
        assert_eq!(
            ignored(r#","x_google_ignoreList":[0]"#),
            (vec![true, false], vec![])
        );
        assert_eq!(
            ignored(r#","ignoreList":[1],"x_google_ignoreList":[0]"#),
            (vec![false, true], vec![])
        );
        assert_eq!(
            ignored(r#","ignoreList":[2]"#),
            (
                vec![false, false],
                vec![OptionalErrorKind::IgnoreListOutOfRange {
                    field: "ignoreList",
                    index: 0,
                    value: 2,
                    sources: 2
                }]
            )
        );
        for bad in ["[-1]", r#"["0"]"#, "[0.5]", "[null]"] {
            let (flags, errors) = ignored(&format!(r#","ignoreList":{bad}"#));
            assert_eq!(flags, vec![false, false], "{bad}");
            assert_eq!(
                errors,
                vec![OptionalErrorKind::InvalidEntry {
                    field: "ignoreList",
                    index: 0
                }],
                "{bad}"
            );
        }
        assert_eq!(
            ignored(r#","ignoreList":0"#).1,
            vec![OptionalErrorKind::NotAnArray {
                field: "ignoreList"
            }]
        );
    }

    const TWO_SECTIONS: &str = r#"{
        "version": 3,
        "file": "bundle.js",
        "sections": [
            {"offset": {"line": 0, "column": 0},
             "map": {"version": 3, "sources": ["a.js"], "names": ["first"], "mappings": "AAAAA,KAAC"}},
            {"offset": {"line": 1, "column": 10},
             "map": {"version": 3, "sources": ["b.js"], "names": ["second"], "ignoreList": [0],
                     "mappings": "AAAAA;EACA"}}
        ]
    }"#;

    #[test]
    fn index_map_with_two_sections_and_a_column_offset() {
        let decoded = decode_str(TWO_SECTIONS);
        assert!(decoded.is_clean(), "{:?}", decoded.errors);
        let map = &decoded.map;
        assert!(map.is_index_map());
        assert_eq!(map.file(), Some("bundle.js"));
        assert_eq!(map.section_count(), 2);
        assert_eq!(map.mapping_count(), 4);
        assert_eq!(map.names(), ["first".to_owned(), "second".to_owned()]);
        assert!(!map.sources()[0].ignored);
        assert!(map.sources()[1].ignored);

        assert_eq!(resolve(map, 0, 3), at("a.js", 0, 0, Some("first")));
        assert_eq!(resolve(map, 0, 9), at("a.js", 0, 1, None));
        // Before the second section starts: still the last mapping of the first one.
        assert_eq!(resolve(map, 1, 5), at("a.js", 0, 1, None));
        // The offset column applies to the first line of the section only.
        assert_eq!(resolve(map, 1, 10), at("b.js", 0, 0, Some("second")));
        assert_eq!(resolve(map, 1, 40), at("b.js", 0, 0, Some("second")));
        assert_eq!(resolve(map, 2, 1), at("b.js", 0, 0, Some("second")));
        assert_eq!(resolve(map, 2, 2), at("b.js", 1, 0, None));
        let mapping = map.lookup(2, 2).expect("mapping");
        assert_eq!((mapping.generated_line, mapping.generated_column), (2, 2));
        assert_eq!(mapping.original.map(|o| o.source_index), Some(1));
    }

    #[test]
    fn nested_index_map_section_is_rejected_and_skipped() {
        let decoded = decode_str(
            r#"{"version":3,"sections":[
                {"offset":{"line":0,"column":0},"map":{"version":3,"sources":["a.js"],"mappings":"AAAA"}},
                {"offset":{"line":5,"column":0},"map":{"version":3,"sections":[]}}
            ]}"#,
        );
        assert_eq!(
            decoded.errors,
            vec![OptionalError {
                section: Some(1),
                kind: OptionalErrorKind::NestedIndexMap
            }]
        );
        assert_eq!(decoded.map.section_count(), 1);
        assert_eq!(resolve(&decoded.map, 9, 0), at("a.js", 0, 0, None));
    }

    #[test]
    fn index_map_section_errors() {
        let overlap = decode_str(
            r#"{"version":3,"sections":[
                {"offset":{"line":0,"column":0},"map":{"version":3,"sources":["a.js"],"mappings":"AAAA,KAAA"}},
                {"offset":{"line":0,"column":2},"map":{"version":3,"sources":["b.js"],"mappings":"AAAA"}}
            ]}"#,
        );
        assert_eq!(kinds(&overlap), vec![OptionalErrorKind::SectionsOverlap]);

        // tc39/source-map-tests `indexMapInvalidOverlap`: both sections map (0, 0).
        let same_start = decode_str(
            r#"{"version":3,"sections":[
                {"offset":{"line":0,"column":0},"map":{"version":3,"sources":["a.js"],"mappings":"AAAA"}},
                {"offset":{"line":0,"column":0},"map":{"version":3,"sources":["b.js"],"mappings":"AAAA"}}
            ]}"#,
        );
        assert_eq!(kinds(&same_start), vec![OptionalErrorKind::SectionsOverlap]);

        let unordered = decode_str(
            r#"{"version":3,"sections":[
                {"offset":{"line":3,"column":0},"map":{"version":3,"sources":[],"mappings":""}},
                {"offset":{"line":1,"column":0},"map":{"version":3,"sources":["b.js"],"mappings":"AAAA"}}
            ]}"#,
        );
        assert_eq!(
            kinds(&unordered),
            vec![OptionalErrorKind::SectionsUnordered]
        );
        assert_eq!(resolve(&unordered.map, 1, 0), at("b.js", 0, 0, None));

        let unusable = decode_str(
            r#"{"version":3,"mappings":"AAAA","sections":[
                "not an object",
                {"offset":{"line":0,"column":0},"map":{"version":"3","mappings":7}},
                {"offset":{"line":1},"map":{"version":3,"sources":["c.js"],"mappings":"ggggggE"}}
            ]}"#,
        );
        assert_eq!(
            unusable.errors,
            vec![
                OptionalError {
                    section: None,
                    kind: OptionalErrorKind::IndexMapWithMappings
                },
                OptionalError {
                    section: Some(0),
                    kind: OptionalErrorKind::SectionNotObject
                },
                OptionalError {
                    section: Some(1),
                    kind: OptionalErrorKind::VersionNot3
                },
                OptionalError {
                    section: Some(1),
                    kind: OptionalErrorKind::SectionUnusable(SourceMapError::MappingsNotString)
                },
                OptionalError {
                    section: Some(2),
                    kind: OptionalErrorKind::OffsetColumnInvalid
                },
                OptionalError {
                    section: Some(2),
                    kind: OptionalErrorKind::SectionUnusable(SourceMapError::VlqOutOfRange {
                        offset: 0
                    })
                },
            ]
        );
        assert_eq!(unusable.map.mapping_count(), 0);

        let empty = decode_str(r#"{"version":3,"sections":[]}"#);
        assert!(empty.is_clean());
        assert!(empty.map.original_positions(0, 0).is_empty());
    }

    #[test]
    fn lookup_falls_back_to_a_previous_line() {
        // Mappings at 0:0 and 0:5 (original line 1), then two lines without mappings.
        let decoded = decode_str(r#"{"version":3,"sources":["a.js"],"mappings":"AAAA,KACA;;"}"#);
        assert!(decoded.is_clean(), "{:?}", decoded.errors);
        let map = &decoded.map;
        assert_eq!(resolve(map, 2, 0), at("a.js", 1, 0, None));
        assert_eq!(resolve(map, 1, 7), at("a.js", 1, 0, None));
        assert_eq!(resolve(map, 0, 4), at("a.js", 0, 0, None));
    }

    #[test]
    fn lookup_before_the_first_mapping_is_empty() {
        let decoded = decode_str(r#"{"version":3,"sources":["a.js"],"mappings":";KAAA"}"#);
        assert!(decoded.map.original_positions(0, 9).is_empty());
        assert!(decoded.map.original_positions(1, 4).is_empty());
        assert_eq!(decoded.map.original_positions(1, 5).len(), 1);
    }

    #[test]
    fn lookup_returns_every_mapping_at_the_found_position() {
        // Three mappings at 0:0: original lines 0 and 1, then one without original position.
        let decoded =
            decode_str(r#"{"version":3,"sources":["a.js"],"mappings":"AAAA,AACA,A,EAAA"}"#);
        let map = &decoded.map;
        let positions = map.original_positions(0, 1);
        let lines: Vec<Option<u32>> = positions
            .iter()
            .map(|m| m.original.map(|o| o.line))
            .collect();
        assert_eq!(lines, vec![Some(0), Some(1), None]);
        assert_eq!(resolve(map, 0, 1), at("a.js", 0, 0, None));
        assert_eq!(resolve(map, 0, 2), at("a.js", 1, 0, None));
    }

    #[test]
    fn mappings_before_walks_backwards() {
        let decoded =
            decode_str(r#"{"version":3,"sources":["a.js"],"mappings":"AAAA,EAAC,EAAC;AAAC"}"#);
        let map = &decoded.map;
        let columns = |line, column| -> Vec<(u32, u32)> {
            map.mappings_before(line, column)
                .map(|m| (m.generated_line, m.generated_column))
                .collect()
        };
        assert_eq!(columns(0, 3), vec![(0, 2), (0, 0)]);
        assert_eq!(columns(1, 0), vec![(1, 0), (0, 4), (0, 2), (0, 0)]);
        assert!(columns(0, 0).len() == 1);

        let index = decode_str(TWO_SECTIONS);
        let positions: Vec<(u32, u32)> = index
            .map
            .mappings_before(2, 9)
            .map(|m| (m.generated_line, m.generated_column))
            .collect();
        assert_eq!(positions, vec![(2, 2), (1, 10), (0, 5), (0, 0)]);
    }

    #[test]
    fn approx_bytes_grows_with_the_map() {
        let small = decode_str(r#"{"version":3,"sources":["a.js"],"mappings":"AAAA"}"#);
        let mappings = vec!["AAAA"; 1000].join(",");
        let text = format!(
            r#"{{"version":3,"sources":["a.js"],"sourcesContent":["{}"],"mappings":"{mappings}"}}"#,
            "x".repeat(10_000)
        );
        let large = decode_str(&text);
        assert!(small.map.approx_bytes() >= size_of::<SourceMap>());
        assert!(large.map.approx_bytes() >= small.map.approx_bytes() + 10_000 + 999 * 24);
    }

    #[test]
    fn reported_errors_are_capped() {
        let mappings = vec!["ACAA"; MAX_REPORTED_ERRORS + 10].join(";");
        let text = format!(r#"{{"version":3,"sources":[],"mappings":"{mappings}"}}"#);
        let decoded = decode_str(&text);
        assert_eq!(decoded.errors.len(), MAX_REPORTED_ERRORS);
        assert_eq!(decoded.omitted_errors, 10);
        assert!(!decoded.is_clean());
    }
}
