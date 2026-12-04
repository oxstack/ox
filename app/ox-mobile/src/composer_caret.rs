//! The UIKit editor's selection in the offsets the shared draft store uses.
//!
//! `UITextView.selectedRange` counts UTF-16 code units, while a Rust string is
//! indexed in UTF-8 bytes and the `@` token reader works in bytes. An emoji is
//! one `char` but two UTF-16 units and four bytes; a combining mark is one
//! unit and its own bytes. The bridge carries only a collapsed caret, so a
//! range that selects several characters or splits a surrogate pair maps to
//! `None` rather than guessing a token.

/// The UTF-8 byte offset of the collapsed caret at UTF-16 `location`.
pub(crate) fn caret(text: &str, location: usize, length: usize) -> Option<usize> {
    if length != 0 {
        return None;
    }
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units == location {
            return Some(byte);
        }
        units += ch.len_utf16();
        if units > location {
            // `location` falls between the two halves of a surrogate pair,
            // which UIKit can never turn into a caret.
            return None;
        }
    }
    (units == location).then_some(text.len())
}

/// The UTF-16 offset of a UTF-8 byte offset, or `None` when it is not a
/// character boundary of `text`.
pub(crate) fn utf16(text: &str, byte: usize) -> Option<usize> {
    if byte > text.len() || !text.is_char_boundary(byte) {
        return None;
    }
    Some(text[..byte].encode_utf16().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_ascii_carets_are_the_same_offset() {
        assert_eq!(caret("hello", 0, 0), Some(0));
        assert_eq!(caret("hello", 3, 0), Some(3));
        assert_eq!(caret("hello", 5, 0), Some(5));
        assert_eq!(utf16("hello", 3), Some(3));
    }

    #[test]
    fn an_emoji_moves_the_byte_offset_by_four_and_the_unit_offset_by_two() {
        // The seedling is U+1F331: four UTF-8 bytes and two UTF-16 units.
        let text = "hi 🌱 @src";
        assert_eq!(text.len(), 12);
        assert_eq!(text.encode_utf16().count(), 10);
        assert_eq!(caret(text, 3, 0), Some(3));
        assert_eq!(caret(text, 5, 0), Some(7));
        assert_eq!(caret(text, 6, 0), Some(8));
        assert_eq!(caret(text, 10, 0), Some(12));
        assert_eq!(utf16(text, 7), Some(5));
        assert_eq!(utf16(text, 12), Some(10));
    }

    #[test]
    fn a_caret_inside_a_surrogate_pair_has_no_byte_offset() {
        let text = "a🌱b";
        assert_eq!(caret(text, 1, 0), Some(1));
        assert_eq!(caret(text, 2, 0), None);
        assert_eq!(caret(text, 3, 0), Some(5));
        assert_eq!(caret(text, 4, 0), Some(6));
    }

    #[test]
    fn combining_marks_keep_their_own_boundaries() {
        // "e" followed by COMBINING ACUTE ACCENT: two units, three bytes. A
        // caret between them is a real boundary UIKit can report.
        let text = "e\u{301} @x";
        assert_eq!(text.len(), 6);
        assert_eq!(text.encode_utf16().count(), 5);
        assert_eq!(caret(text, 2, 0), Some(3));
        assert_eq!(caret(text, 1, 0), Some(1));
        assert_eq!(utf16(text, 3), Some(2));
        assert_eq!(utf16(text, 1), Some(1));
    }

    #[test]
    fn a_byte_offset_inside_a_character_has_no_utf16_position() {
        assert_eq!(utf16("🌱", 1), None);
        assert_eq!(utf16("🌱", 5), None);
        assert_eq!(utf16("🌱", 4), Some(2));
    }

    #[test]
    fn a_multi_character_selection_or_an_out_of_range_caret_is_not_a_caret() {
        assert_eq!(caret("hello", 2, 2), None);
        assert_eq!(caret("hello", 6, 0), None);
        assert_eq!(caret("", 1, 0), None);
        assert_eq!(caret("", 0, 0), Some(0));
    }

    #[test]
    fn every_char_boundary_round_trips_through_utf16() {
        let text = "h🌱e\u{301}llo @x";
        let mut expected = 0;
        for (byte, ch) in text.char_indices() {
            assert_eq!(utf16(text, byte), Some(expected));
            assert_eq!(caret(text, expected, 0), Some(byte));
            expected += ch.len_utf16();
        }
        assert_eq!(utf16(text, text.len()), Some(expected));
        assert_eq!(caret(text, expected, 0), Some(text.len()));
    }
}
