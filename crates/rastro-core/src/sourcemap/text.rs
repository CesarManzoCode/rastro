//! Text access for source map positions: lines split by ECMAScript line terminators and columns
//! in UTF-16 code units (contract §4.2).

/// Returns line `index` (base 0) of `text`, without its terminator.
///
/// Lines end at LF, CR LF, a lone CR, U+2028 or U+2029, the LineTerminatorSequence of ECMA-262.
pub fn line(text: &str, index: usize) -> Option<&str> {
    let mut current = 0;
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        let terminator_len = match ch {
            '\n' | '\u{2028}' | '\u{2029}' => ch.len_utf8(),
            '\r' => {
                if matches!(chars.peek(), Some((_, '\n'))) {
                    chars.next();
                    2
                } else {
                    1
                }
            }
            _ => continue,
        };
        if current == index {
            return text.get(start..at);
        }
        current += 1;
        start = at + terminator_len;
    }
    if current == index {
        text.get(start..)
    } else {
        None
    }
}

/// Byte ranges of every line of `text`, without terminators, split like [`line`].
pub fn line_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        let terminator_len = match ch {
            '\n' | '\u{2028}' | '\u{2029}' => ch.len_utf8(),
            '\r' => {
                if matches!(chars.peek(), Some((_, '\n'))) {
                    chars.next();
                    2
                } else {
                    1
                }
            }
            _ => continue,
        };
        spans.push((start, at));
        start = at + terminator_len;
    }
    spans.push((start, text.len()));
    spans
}

/// Length of `line` in UTF-16 code units.
pub fn utf16_len(line: &str) -> usize {
    line.chars().map(char::len_utf16).sum()
}

/// Byte index in `line` of UTF-16 column `column`.
///
/// The column may equal the line's UTF-16 length (the end of the line). `None` when it is past
/// the end or falls between the two halves of a surrogate pair.
pub fn utf16_to_byte(line: &str, column: u32) -> Option<usize> {
    let target = usize::try_from(column).ok()?;
    let mut units = 0usize;
    for (byte, ch) in line.char_indices() {
        if units == target {
            return Some(byte);
        }
        units += ch.len_utf16();
        if units > target {
            return None;
        }
    }
    (units == target).then_some(line.len())
}

/// UTF-16 column of byte index `byte` in `line`; `None` if it is not a character boundary.
pub fn byte_to_utf16(line: &str, byte: usize) -> Option<u32> {
    let prefix = line.get(..byte)?;
    u32::try_from(utf16_len(prefix)).ok()
}

/// Substring of `line` between UTF-16 columns `start` (inclusive) and `end` (exclusive).
pub fn utf16_slice(line: &str, start: u32, end: u32) -> Option<&str> {
    if start > end {
        return None;
    }
    let from = utf16_to_byte(line, start)?;
    let to = utf16_to_byte(line, end)?;
    line.get(from..to)
}

/// Substring of `line` from UTF-16 column `start` to the end of the line.
pub fn utf16_tail(line: &str, start: u32) -> Option<&str> {
    line.get(utf16_to_byte(line, start)?..)
}

#[cfg(test)]
mod tests {
    use super::*;

    // "a🔥b(c)": the emoji is 4 bytes and 2 UTF-16 units, so `b` is byte 5 and column 3.
    const FIRE: &str = "a🔥b(c)";

    #[test]
    fn utf16_column_after_an_astral_character() {
        assert_eq!(utf16_len(FIRE), 7);
        assert_eq!(utf16_to_byte(FIRE, 0), Some(0));
        assert_eq!(utf16_to_byte(FIRE, 1), Some(1));
        assert_eq!(utf16_to_byte(FIRE, 3), Some(5));
        assert_eq!(utf16_to_byte(FIRE, 7), Some(FIRE.len()));
        assert_eq!(utf16_to_byte(FIRE, 8), None);
    }

    #[test]
    fn utf16_column_inside_a_surrogate_pair_is_rejected() {
        assert_eq!(utf16_to_byte(FIRE, 2), None);
        assert_eq!(utf16_slice(FIRE, 2, 4), None);
    }

    #[test]
    fn utf16_slices_after_an_astral_character() {
        assert_eq!(utf16_slice(FIRE, 3, 4), Some("b"));
        assert_eq!(utf16_slice(FIRE, 1, 3), Some("🔥"));
        assert_eq!(utf16_slice(FIRE, 3, 7), Some("b(c)"));
        assert_eq!(utf16_slice(FIRE, 4, 3), None);
        assert_eq!(utf16_tail(FIRE, 4), Some("(c)"));
    }

    #[test]
    fn bytes_back_to_utf16_columns() {
        assert_eq!(byte_to_utf16(FIRE, 5), Some(3));
        assert_eq!(byte_to_utf16(FIRE, 2), None);
        assert_eq!(byte_to_utf16(FIRE, FIRE.len()), Some(7));
    }

    #[test]
    fn lines_split_on_every_ecmascript_terminator() {
        let text = "a\r\nb\rc\nd\u{2028}e\u{2029}f";
        let lines: Vec<_> = (0..7).map(|i| line(text, i)).collect();
        assert_eq!(
            lines,
            vec![
                Some("a"),
                Some("b"),
                Some("c"),
                Some("d"),
                Some("e"),
                Some("f"),
                None
            ]
        );
        assert_eq!(line("x\n", 1), Some(""));
        assert_eq!(line("", 0), Some(""));
    }

    #[test]
    fn line_spans_agree_with_line() {
        for text in ["a\r\nb\rc\nd\u{2028}e\u{2029}f", "x\n", "", "🔥\n\n"] {
            let spans = line_spans(text);
            for (index, &(start, end)) in spans.iter().enumerate() {
                assert_eq!(
                    line(text, index),
                    Some(&text[start..end]),
                    "{text:?} {index}"
                );
            }
            assert_eq!(line(text, spans.len()), None, "{text:?}");
        }
    }
}
