//! Literal text for a selectable text view, which reads Markdown: each piece is
//! one fenced block, so every character shows and copies as it was written.

/// Rich text parses a source up to 4 KiB before it is laid out and a larger one
/// afterwards, which would move the rows around it.
const PIECE_BYTES: usize = 3_900;

/// Fenced blocks to draw below each other. Long text is split between lines; a
/// line longer than one piece stays whole.
pub(crate) fn blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut rest = text;
    loop {
        let end = piece_end(rest);
        blocks.push(fenced(&rest[..end]));
        // The line break between two pieces is the space between their blocks.
        match rest.get(end + 1..) {
            Some(more) => rest = more,
            None => return blocks,
        }
    }
}

/// Where the first piece ends: at the text's end or at a line break.
fn piece_end(text: &str) -> usize {
    if text.len() <= PIECE_BYTES {
        return text.len();
    }
    let bytes = text.as_bytes();
    bytes[..=PIECE_BYTES]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .or_else(|| {
            bytes[PIECE_BYTES..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map(|at| PIECE_BYTES + at)
        })
        .unwrap_or(text.len())
}

/// `text` in a fence longer than any run of backticks inside it.
fn fenced(text: &str) -> String {
    let longest = text
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{text}\n{fence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(block: &str) -> &str {
        let (fence, rest) = block.split_once('\n').unwrap();
        assert!(fence.len() >= 3 && fence.bytes().all(|byte| byte == b'`'));
        let text = rest.strip_suffix(fence).unwrap();
        let text = text.strip_suffix('\n').unwrap();
        assert!(!text.contains(fence));
        text
    }

    #[test]
    fn markup_and_fences_stay_literal() {
        for text in [
            "",
            "# *not* a heading\n\n  <b>\n",
            "```rust\nx\n```",
            "`````",
        ] {
            let blocks = blocks(text);
            assert_eq!(blocks.len(), 1);
            assert_eq!(shown(&blocks[0]), text);
        }
    }

    #[test]
    fn long_text_splits_between_lines_and_loses_nothing() {
        let text = (0..2_000)
            .map(|line| format!("é line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let blocks = blocks(&text);
        assert!(blocks.len() > 1);
        assert!(blocks.iter().all(|block| block.len() <= 4 * 1024));
        let joined = blocks.iter().map(|b| shown(b)).collect::<Vec<_>>();
        assert_eq!(joined.join("\n"), text);
    }

    #[test]
    fn a_line_longer_than_a_piece_stays_whole() {
        let long = "é".repeat(PIECE_BYTES);
        let text = format!("one\n{long}\ntwo\n");
        let blocks = blocks(&text);
        let joined = blocks.iter().map(|b| shown(b)).collect::<Vec<_>>();
        assert_eq!(joined[0], "one");
        assert_eq!(joined[1], long);
        assert_eq!(joined.join("\n"), text);
    }
}
