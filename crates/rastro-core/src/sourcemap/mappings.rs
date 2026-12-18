//! Base64 VLQ (ECMA-426 §6) and the `mappings` field (§9.2): grammar check, relative decoding
//! and the stable sort by generated position.

use std::fmt;

use super::{ErrorSink, OptionalErrorKind, SourceMapError};

/// Marks an absent source or name index in the flat mapping columns.
pub(super) const NONE: u32 = u32::MAX;

const INVALID_DIGIT: u8 = 0xff;
const CONTINUATION_BIT: u8 = 0b10_0000;
const VALUE_BITS: u8 = 0b1_1111;

static BASE64: [u8; 256] = base64_table();

const fn base64_table() -> [u8; 256] {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut table = [INVALID_DIGIT; 256];
    let mut i = 0;
    while i < alphabet.len() {
        table[alphabet[i] as usize] = i as u8;
        i += 1;
    }
    table
}

/// One VLQ that matched the grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Vlq {
    Value(i64),
    /// Valid digits whose value needs more than 32 bits: the draft throws when it evaluates it.
    OutOfRange,
}

/// Why a `mappings` string does not match the grammar of §9.2.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxIssue {
    /// A byte outside the base64 alphabet and the `,` and `;` separators.
    InvalidCharacter,
    /// A VLQ whose last digit still has the continuation bit.
    TruncatedVlq,
    /// A segment with zero fields (for example `A,,A` or a trailing `,`).
    EmptySegment,
    /// A segment with 2 or 3 fields.
    FieldCount(u8),
    /// A segment with more than 5 fields.
    TooManyFields,
}

impl fmt::Display for SyntaxIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyntaxIssue::InvalidCharacter => f.write_str("character outside base64"),
            SyntaxIssue::TruncatedVlq => f.write_str("VLQ ends with a continuation digit"),
            SyntaxIssue::EmptySegment => f.write_str("segment with zero fields"),
            SyntaxIssue::FieldCount(n) => write!(f, "segment with {n} fields"),
            SyntaxIssue::TooManyFields => f.write_str("segment with more than 5 fields"),
        }
    }
}

/// Reads the VLQ that starts at `*pos`, which must not be a separator. On success `*pos` points
/// past its terminal digit.
///
/// Implements VLQUnsignedValue and VLQSignedValue: values of 2^32 or more are out of range (the
/// sign bit counts, continuation bits do not), zero digits after the 32nd bit are accepted, and
/// the negative zero decodes to -2^31.
pub(super) fn read_vlq(bytes: &[u8], pos: &mut usize) -> Result<Vlq, SyntaxIssue> {
    let mut unsigned: u64 = 0;
    let mut shift: u32 = 0;
    let mut overflow = false;
    loop {
        let Some(&byte) = bytes.get(*pos) else {
            return Err(SyntaxIssue::TruncatedVlq);
        };
        let digit = BASE64[usize::from(byte)];
        if digit == INVALID_DIGIT {
            return Err(if byte == b',' || byte == b';' {
                SyntaxIssue::TruncatedVlq
            } else {
                SyntaxIssue::InvalidCharacter
            });
        }
        *pos += 1;
        let value = u64::from(digit & VALUE_BITS);
        if value != 0 {
            if shift >= 32 {
                overflow = true;
            } else {
                unsigned += value << shift;
            }
        }
        if digit & CONTINUATION_BIT == 0 {
            break;
        }
        shift = shift.saturating_add(5);
    }
    if overflow || unsigned >= 1 << 32 {
        return Ok(Vlq::OutOfRange);
    }
    // `unsigned` < 2^32, so the magnitude is < 2^31 and the draft's second range check holds.
    let magnitude = (unsigned >> 1) as i64;
    if unsigned & 1 == 1 {
        Ok(Vlq::Value(if magnitude == 0 {
            -(1 << 31)
        } else {
            -magnitude
        }))
    } else {
        Ok(Vlq::Value(magnitude))
    }
}

/// Mappings of one regular source map in flat columns, sorted by generated (line, column) with
/// ties in their original order. `source` and `name` hold [`NONE`] when absent; `orig_line` and
/// `orig_col` are 0 when `source` is [`NONE`].
#[derive(Debug, Default)]
pub(super) struct Columns {
    pub gen_line: Vec<u32>,
    pub gen_col: Vec<u32>,
    pub source: Vec<u32>,
    pub orig_line: Vec<u32>,
    pub orig_col: Vec<u32>,
    pub name: Vec<u32>,
}

impl Columns {
    pub fn len(&self) -> usize {
        self.gen_line.len()
    }

    fn push(&mut self, generated: (u32, u32), original: Option<(u32, u32, u32)>, name: u32) {
        self.gen_line.push(generated.0);
        self.gen_col.push(generated.1);
        let (source, line, column) = original.unwrap_or((NONE, 0, 0));
        self.source.push(source);
        self.orig_line.push(line);
        self.orig_col.push(column);
        self.name.push(name);
    }

    fn key(&self, i: usize) -> (u32, u32) {
        (self.gen_line[i], self.gen_col[i])
    }

    /// SortMappings (§9.2.3): stable sort by generated position.
    fn sort_stable(&mut self) {
        let n = self.len();
        if (1..n).all(|i| self.key(i - 1) <= self.key(i)) {
            return;
        }
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| self.key(i));
        let gen_line = permute(&self.gen_line, &order);
        let gen_col = permute(&self.gen_col, &order);
        let source = permute(&self.source, &order);
        let orig_line = permute(&self.orig_line, &order);
        let orig_col = permute(&self.orig_col, &order);
        let name = permute(&self.name, &order);
        *self = Columns {
            gen_line,
            gen_col,
            source,
            orig_line,
            orig_col,
            name,
        };
    }
}

fn permute(values: &[u32], order: &[usize]) -> Vec<u32> {
    order.iter().map(|&i| values[i]).collect()
}

/// Running values of the Decode Mapping State Record. They are plain integers in the draft and
/// may go negative or past 32 bits while decoding; `i64` holds any sum a real string can reach.
#[derive(Default)]
struct State {
    column: i64,
    source: i64,
    orig_line: i64,
    orig_col: i64,
    name: i64,
}

/// DecodeMappings (§9.2.2) followed by SortMappings.
///
/// A string that does not match the grammar is an optional error and yields no mappings, even if
/// it also has an out-of-range VLQ: the draft parses before it evaluates. A grammatical string
/// with a VLQ beyond 32 bits is a mandatory error. Within a valid string: a negative generated
/// column skips the segment without applying its other fields; an invalid source index or a
/// negative original line or column leaves the original position null; an invalid name index
/// leaves the name null. Each of those is reported as an optional error.
pub(super) fn decode(
    raw: &str,
    sources: usize,
    names: usize,
    sink: &mut ErrorSink,
) -> Result<Columns, SourceMapError> {
    let bytes = raw.as_bytes();
    let mut columns = Columns::default();
    let mut state = State::default();
    let mut out_of_range: Option<usize> = None;
    let mut line: u64 = 0;
    let mut pos = 0;

    'lines: loop {
        state.column = 0;
        match bytes.get(pos) {
            None => break,
            Some(b';') => {
                pos += 1;
                line += 1;
                continue;
            }
            Some(_) => {}
        }
        loop {
            let mut fields = [0i64; 5];
            let mut count = 0usize;
            let mut segment_out_of_range = false;
            while let Some(&byte) = bytes.get(pos) {
                if byte == b',' || byte == b';' {
                    break;
                }
                if count == fields.len() {
                    return syntax_error(pos, SyntaxIssue::TooManyFields, sink);
                }
                let start = pos;
                match read_vlq(bytes, &mut pos) {
                    Ok(Vlq::Value(v)) => fields[count] = v,
                    Ok(Vlq::OutOfRange) => {
                        out_of_range.get_or_insert(start);
                        segment_out_of_range = true;
                    }
                    Err(issue) => return syntax_error(pos, issue, sink),
                }
                count += 1;
            }
            match count {
                0 => return syntax_error(pos, SyntaxIssue::EmptySegment, sink),
                2 | 3 => return syntax_error(pos, SyntaxIssue::FieldCount(count as u8), sink),
                _ => {}
            }
            if out_of_range.is_none() && !segment_out_of_range {
                apply(
                    &fields[..count],
                    line,
                    &mut state,
                    sources,
                    names,
                    &mut columns,
                    sink,
                );
            }
            match bytes.get(pos) {
                None => break 'lines,
                Some(b',') => pos += 1,
                Some(_) => {
                    pos += 1;
                    line += 1;
                    continue 'lines;
                }
            }
        }
    }

    if let Some(offset) = out_of_range {
        return Err(SourceMapError::VlqOutOfRange { offset });
    }
    columns.sort_stable();
    Ok(columns)
}

fn syntax_error(
    offset: usize,
    issue: SyntaxIssue,
    sink: &mut ErrorSink,
) -> Result<Columns, SourceMapError> {
    sink.push(OptionalErrorKind::MappingsSyntax { offset, issue });
    Ok(Columns::default())
}

/// DecodeMappingsField for one `Mapping` of 1, 4 or 5 fields.
fn apply(
    fields: &[i64],
    line: u64,
    state: &mut State,
    sources: usize,
    names: usize,
    columns: &mut Columns,
    sink: &mut ErrorSink,
) {
    state.column += fields[0];
    if state.column < 0 {
        sink.push(OptionalErrorKind::NegativeGeneratedColumn { line });
        return;
    }
    let generated = match (u32::try_from(line), u32::try_from(state.column)) {
        (Ok(l), Ok(c)) => Some((l, c)),
        _ => None,
    };
    let at_line = line;
    let at_column = state.column;

    let mut original = None;
    let mut name = NONE;
    if fields.len() >= 4 {
        state.source += fields[1];
        state.orig_line += fields[2];
        state.orig_col += fields[3];
        let source = usize::try_from(state.source)
            .ok()
            .filter(|&s| s < sources)
            .and_then(|s| u32::try_from(s).ok())
            .filter(|&s| s != NONE);
        let orig_line = u32::try_from(state.orig_line).ok();
        let orig_col = u32::try_from(state.orig_col).ok();
        match (source, orig_line, orig_col) {
            (Some(s), Some(l), Some(c)) => original = Some((s, l, c)),
            (None, _, _) => sink.push(OptionalErrorKind::SourceIndexOutOfRange {
                line: at_line,
                column: at_column,
                index: state.source,
            }),
            (_, None, _) => sink.push(OptionalErrorKind::OriginalLineOutOfRange {
                line: at_line,
                column: at_column,
                value: state.orig_line,
            }),
            (_, _, None) => sink.push(OptionalErrorKind::OriginalColumnOutOfRange {
                line: at_line,
                column: at_column,
                value: state.orig_col,
            }),
        }
        if fields.len() == 5 {
            state.name += fields[4];
            match usize::try_from(state.name)
                .ok()
                .filter(|&n| n < names)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n != NONE)
            {
                Some(n) => name = n,
                None => sink.push(OptionalErrorKind::NameIndexOutOfRange {
                    line: at_line,
                    column: at_column,
                    index: state.name,
                }),
            }
        }
    }

    match generated {
        Some(position) => columns.push(position, original, name),
        None => sink.push(OptionalErrorKind::GeneratedPositionTooLarge { line }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vlq(text: &str) -> Result<Vlq, SyntaxIssue> {
        let mut pos = 0;
        let result = read_vlq(text.as_bytes(), &mut pos);
        if result.is_ok() {
            assert_eq!(pos, text.len(), "the whole VLQ should be consumed");
        }
        result
    }

    fn run(
        raw: &str,
        sources: usize,
        names: usize,
    ) -> (Result<Columns, SourceMapError>, ErrorSink) {
        let mut sink = ErrorSink::default();
        let result = decode(raw, sources, names, &mut sink);
        (result, sink)
    }

    fn kinds(sink: &ErrorSink) -> Vec<OptionalErrorKind> {
        sink.errors.iter().map(|e| e.kind.clone()).collect()
    }

    #[test]
    fn vlq_single_digits_and_examples_from_the_draft() {
        assert_eq!(vlq("A"), Ok(Vlq::Value(0)));
        assert_eq!(vlq("C"), Ok(Vlq::Value(1)));
        assert_eq!(vlq("D"), Ok(Vlq::Value(-1)));
        assert_eq!(vlq("iB"), Ok(Vlq::Value(17)));
        assert_eq!(vlq("V"), Ok(Vlq::Value(-10)));
    }

    #[test]
    fn vlq_negative_zero_is_minus_two_to_the_31() {
        assert_eq!(vlq("B"), Ok(Vlq::Value(-(1 << 31))));
    }

    #[test]
    fn vlq_32_bit_boundaries() {
        assert_eq!(vlq("+/////D"), Ok(Vlq::Value(i64::from(i32::MAX))));
        assert_eq!(vlq("//////D"), Ok(Vlq::Value(-i64::from(i32::MAX))));
        // 2^32 exactly: one past the largest unsigned value.
        assert_eq!(vlq("ggggggE"), Ok(Vlq::OutOfRange));
        assert_eq!(vlq("kgggggggggggQ"), Ok(Vlq::OutOfRange));
    }

    #[test]
    fn vlq_zero_continuation_digits_beyond_32_bits_are_valid() {
        let long = format!("i{}A", "g".repeat(1000));
        assert_eq!(vlq(&long), Ok(Vlq::Value(1)));
    }

    #[test]
    fn vlq_syntax_errors() {
        assert_eq!(vlq("g"), Err(SyntaxIssue::TruncatedVlq));
        assert_eq!(vlq("="), Err(SyntaxIssue::InvalidCharacter));
        assert_eq!(vlq("é"), Err(SyntaxIssue::InvalidCharacter));
        let mut pos = 0;
        assert_eq!(read_vlq(b"g,A", &mut pos), Err(SyntaxIssue::TruncatedVlq));
    }

    #[test]
    fn decodes_relative_fields_and_resets_column_per_line() {
        let (result, sink) = run("AAAA,EACCC;CAEA", 1, 2);
        let cols = result.expect("valid mappings");
        assert!(sink.errors.is_empty());
        assert_eq!(cols.gen_line, vec![0, 0, 1]);
        assert_eq!(cols.gen_col, vec![0, 2, 1]);
        assert_eq!(cols.source, vec![0, 0, 0]);
        assert_eq!(cols.orig_line, vec![0, 1, 3]);
        assert_eq!(cols.orig_col, vec![0, 1, 1]);
        assert_eq!(cols.name, vec![NONE, 1, NONE]);
    }

    #[test]
    fn empty_lines_and_empty_string_are_valid() {
        let (result, sink) = run("", 0, 0);
        assert_eq!(result.expect("valid").len(), 0);
        assert!(sink.errors.is_empty());
        let (result, sink) = run(";;;A;;", 0, 0);
        let cols = result.expect("valid");
        assert_eq!(cols.gen_line, vec![3]);
        assert!(sink.errors.is_empty());
    }

    #[test]
    fn segments_with_two_or_three_fields_are_rejected() {
        for (raw, n) in [("AA", 2), ("AAAA,AAA", 3)] {
            let (result, sink) = run(raw, 1, 0);
            assert_eq!(result.expect("optional error only").len(), 0);
            assert!(matches!(
                kinds(&sink).as_slice(),
                [OptionalErrorKind::MappingsSyntax { issue: SyntaxIssue::FieldCount(c), .. }] if *c == n
            ));
        }
    }

    #[test]
    fn other_grammar_errors_drop_all_mappings() {
        for (raw, issue) in [
            ("AAAAAA", SyntaxIssue::TooManyFields),
            ("A,,A", SyntaxIssue::EmptySegment),
            ("A,;A", SyntaxIssue::EmptySegment),
            ("A,", SyntaxIssue::EmptySegment),
            ("A.A", SyntaxIssue::InvalidCharacter),
            ("AAAA=", SyntaxIssue::InvalidCharacter),
            ("AAAg", SyntaxIssue::TruncatedVlq),
        ] {
            let (result, sink) = run(raw, 1, 0);
            assert_eq!(result.expect("optional error only").len(), 0, "{raw}");
            assert!(
                matches!(kinds(&sink).as_slice(), [OptionalErrorKind::MappingsSyntax { issue: i, .. }] if *i == issue),
                "{raw}: {:?}",
                kinds(&sink)
            );
        }
    }

    #[test]
    fn vlq_out_of_range_is_mandatory_unless_the_grammar_fails() {
        let (result, _) = run("AAAA,ggggggE", 1, 0);
        assert_eq!(
            result.err(),
            Some(SourceMapError::VlqOutOfRange { offset: 5 })
        );
        let (result, sink) = run("ggggggE,AA", 1, 0);
        assert_eq!(result.expect("grammar fails first").len(), 0);
        assert_eq!(sink.errors.len(), 1);
    }

    #[test]
    fn negative_generated_column_skips_the_whole_segment() {
        let (result, sink) = run("D", 1, 0);
        assert_eq!(result.expect("optional").len(), 0);
        assert_eq!(
            kinds(&sink),
            vec![OptionalErrorKind::NegativeGeneratedColumn { line: 0 }]
        );
        // The skipped segment does not apply its source delta (+1), so the next one stays on
        // source 0, and the column keeps accumulating from -1.
        let (result, sink) = run("DCAA,EAAA", 1, 0);
        let cols = result.expect("optional");
        assert_eq!(sink.errors.len(), 1);
        assert_eq!(cols.gen_col, vec![1]);
        assert_eq!(cols.source, vec![0]);
    }

    #[test]
    fn invalid_original_fields_null_the_position_or_the_name() {
        let (result, sink) = run("ACAA", 1, 0);
        let cols = result.expect("optional");
        assert_eq!(cols.source, vec![NONE]);
        assert!(matches!(
            kinds(&sink).as_slice(),
            [OptionalErrorKind::SourceIndexOutOfRange { index: 1, .. }]
        ));

        let (result, sink) = run("AADA", 1, 0);
        assert_eq!(result.expect("optional").source, vec![NONE]);
        assert!(matches!(
            kinds(&sink).as_slice(),
            [OptionalErrorKind::OriginalLineOutOfRange { value: -1, .. }]
        ));

        let (result, sink) = run("AAAAC", 1, 1);
        let cols = result.expect("optional");
        assert_eq!(cols.source, vec![0]);
        assert_eq!(cols.name, vec![NONE]);
        assert!(matches!(
            kinds(&sink).as_slice(),
            [OptionalErrorKind::NameIndexOutOfRange { index: 1, .. }]
        ));
    }

    #[test]
    fn boundary_values_fit() {
        let (result, sink) = run("+/////DA+/////D+/////DA", 1, 1);
        let cols = result.expect("valid");
        assert!(sink.errors.is_empty());
        assert_eq!(cols.gen_col, vec![i32::MAX as u32]);
        assert_eq!(cols.orig_line, vec![i32::MAX as u32]);
        assert_eq!(cols.orig_col, vec![i32::MAX as u32]);
        assert_eq!(cols.name, vec![0]);
    }

    #[test]
    fn unsorted_columns_are_sorted_stably() {
        // Columns 5, then 4, then 4 again with another original line.
        let (result, sink) = run("KAAA,DACA,AACA", 1, 0);
        let cols = result.expect("valid");
        assert!(sink.errors.is_empty());
        assert_eq!(cols.gen_col, vec![4, 4, 5]);
        assert_eq!(cols.orig_line, vec![1, 2, 0]);
    }
}
