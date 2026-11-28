//! A bounded excerpt of one file's patch for the phone's patch screen.
//!
//! The transcript already carries the patch as `Arc<str>`, so this module only
//! decides what fits on a phone. A short patch stays borrowed from the
//! transcript and costs nothing per frame; a long one is cut once into a small
//! owned string with an explicit statement of what is hidden.
use std::{borrow::Cow, fmt};

/// Lines a patch may show before its middle is replaced.
const MAX_LINES: usize = 160;
/// Bytes a patch may show before its middle is replaced.
const MAX_BYTES: usize = 24 * 1024;
/// Lines kept from the start of a line-limited patch.
const HEAD_LINES: usize = 100;
/// Lines kept from the end of a line-limited patch.
const TAIL_LINES: usize = 30;

/// What an excerpt leaves out. A byte count is used when the patch is one or a
/// few very long lines: counting every line would mean scanning the whole patch
/// on each frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hidden {
    Lines(usize),
    Bytes(usize),
}

impl Hidden {
    pub(crate) fn label(self) -> String {
        match self {
            Self::Lines(count) => format!("{count} lines hidden"),
            Self::Bytes(count) => format!("{count} bytes hidden"),
        }
    }
}

impl fmt::Display for Hidden {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// The text to paint, plus whether that text is the whole patch.
pub(crate) struct Excerpt<'a> {
    pub(crate) text: Cow<'a, str>,
    pub(crate) hidden: Option<Hidden>,
}

/// Return a legible excerpt without copying a patch that already fits.
pub(crate) fn excerpt(patch: &str) -> Excerpt<'_> {
    if patch.is_empty() {
        return Excerpt {
            text: Cow::Borrowed(patch),
            hidden: None,
        };
    }

    // The byte length is known in constant time. Only scan for lines when the
    // patch is small enough that the scan itself is bounded.
    let lines = (patch.len() <= MAX_BYTES).then(|| patch.lines().count());
    if let Some(lines) = lines
        && lines <= MAX_LINES
    {
        return Excerpt {
            text: Cow::Borrowed(patch),
            hidden: None,
        };
    }

    let (head, tail, hidden) = if let Some(lines) = lines {
        let head_end = patch
            .match_indices('\n')
            .nth(HEAD_LINES - 1)
            .map_or(patch.len(), |(index, _)| index);
        let tail_start = patch
            .match_indices('\n')
            .nth(lines - TAIL_LINES - 1)
            .map_or(0, |(index, _)| index + 1);
        (
            &patch[..head_end],
            &patch[tail_start..],
            Hidden::Lines(lines - HEAD_LINES - TAIL_LINES),
        )
    } else {
        let half = MAX_BYTES / 2;
        let head_end = patch.floor_char_boundary(half);
        let tail_start = patch.ceil_char_boundary(patch.len() - half);
        (
            &patch[..head_end],
            &patch[tail_start..],
            Hidden::Bytes(tail_start - head_end),
        )
    };

    let mut text = String::with_capacity(head.len() + tail.len() + 64);
    text.push_str(head);
    if !head.ends_with('\n') {
        text.push('\n');
    }
    text.push('\n');
    text.push_str("… ");
    text.push_str(&hidden.label());
    text.push_str(" …");
    text.push('\n');
    text.push('\n');
    text.push_str(tail);
    Excerpt {
        text: Cow::Owned(text),
        hidden: Some(hidden),
    }
}

#[cfg(test)]
mod tests {
    use super::{Hidden, MAX_BYTES, MAX_LINES, excerpt};
    use std::borrow::Cow;

    #[test]
    fn an_empty_patch_is_empty_and_not_truncated() {
        let excerpt = excerpt("");
        assert!(matches!(excerpt.text, Cow::Borrowed("")));
        assert_eq!(excerpt.hidden, None);
    }

    #[test]
    fn a_patch_that_fits_is_borrowed_without_copying() {
        let patch = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n";
        let excerpt = excerpt(patch);
        assert!(matches!(excerpt.text, Cow::Borrowed(_)));
        assert_eq!(excerpt.text, patch);
        assert_eq!(excerpt.hidden, None);
    }

    #[test]
    fn a_long_patch_keeps_its_head_and_tail_and_says_how_many_lines_are_hidden() {
        let patch: String = (0..500).map(|line| format!("+line {line}\n")).collect();
        let excerpt = excerpt(&patch);
        let hidden = 500 - 100 - 30;
        assert_eq!(excerpt.hidden, Some(Hidden::Lines(hidden)));
        assert!(excerpt.text.starts_with("+line 0\n"));
        assert!(excerpt.text.ends_with("+line 499\n"));
        assert!(excerpt.text.contains(&format!("… {hidden} lines hidden …")));
        assert_eq!(
            excerpt
                .text
                .lines()
                .filter(|line| line.starts_with("+line "))
                .count(),
            100 + 30
        );
        assert!(excerpt.text.len() <= patch.len() + 64);
    }

    #[test]
    fn a_patch_at_the_line_limit_still_fits_whole() {
        let patch: String = (0..MAX_LINES).map(|line| format!("+{line}\n")).collect();
        let excerpt = excerpt(&patch);
        assert!(matches!(excerpt.text, Cow::Borrowed(_)));
        assert_eq!(excerpt.hidden, None);
    }

    #[test]
    fn a_huge_single_line_is_cut_on_character_boundaries() {
        let patch = "🦀".repeat(MAX_BYTES);
        let excerpt = excerpt(&patch);
        let Some(Hidden::Bytes(hidden)) = excerpt.hidden else {
            panic!("a patch over the byte limit must be truncated");
        };
        assert!(hidden > 0);
        assert!(excerpt.text.contains(&format!("… {hidden} bytes hidden …")));
        assert!(excerpt.text.len() <= MAX_BYTES + 64);
    }
}
