//! How text the keyboard commits at once reaches the program.
use ox_desk_core::runtime::Runtime;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Commit<'a> {
    Keys(&'a str),
    Paste(&'a str),
    Return,
}

/// Split what the keyboard committed into keys, pastes and Return keys.
///
/// Claude Code and Codex get a swiped or dictated word as a paste. Typed as
/// keys, `yes ` answers Codex's approval menu, and a Return soon after a word
/// adds a line instead of sending. Single characters always stay keys, so
/// menus, `/` and `@` answer each one. OpenCode can put the next key before a
/// paste, so it gets keys.
pub(crate) fn plan(text: &str, runtime: Option<Runtime>, bracketed: bool) -> Vec<Commit<'_>> {
    let pastes = bracketed && matches!(runtime, Some(Runtime::Claude | Runtime::Codex));
    let mut commits = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let (piece, tail) = rest.split_at(end);
        if !piece.is_empty() {
            let word = piece.graphemes(true).nth(1).is_some();
            commits.push(if pastes && word && !piece.contains(char::is_control) {
                Commit::Paste(piece)
            } else {
                Commit::Keys(piece)
            });
        }
        rest = if let Some(tail) = tail.strip_prefix("\r\n") {
            commits.push(Commit::Return);
            tail
        } else if let Some(tail) = tail.strip_prefix(['\r', '\n']) {
            commits.push(Commit::Return);
            tail
        } else {
            tail
        };
    }
    commits
}

#[cfg(test)]
mod tests {
    use super::*;
    use Commit::{Keys, Paste, Return};

    const AGENTS: [Runtime; 2] = [Runtime::Claude, Runtime::Codex];

    #[test]
    fn a_single_character_is_always_a_key() {
        for text in ["y", "1", "/", "@", "!", " ", "å", "a\u{30a}", "👨‍👩‍👧"] {
            for runtime in AGENTS {
                assert_eq!(plan(text, Some(runtime), true), [Keys(text)], "{text:?}");
            }
        }
    }

    #[test]
    fn only_claude_and_codex_get_words_as_a_paste() {
        for text in ["yes ", "/mod", "@teh", "blåbær ", "two words"] {
            for runtime in AGENTS {
                assert_eq!(plan(text, Some(runtime), true), [Paste(text)]);
                assert_eq!(plan(text, Some(runtime), false), [Keys(text)]);
            }
            for runtime in [
                None,
                Some(Runtime::OpenCode),
                Some(Runtime::Antigravity),
                Some(Runtime::Oxa),
            ] {
                assert_eq!(plan(text, runtime, true), [Keys(text)]);
            }
        }
    }

    #[test]
    fn each_line_break_is_one_return_key() {
        let codex = Some(Runtime::Codex);
        assert_eq!(plan("hello\n", codex, true), [Paste("hello"), Return]);
        assert_eq!(
            plan("one\r\ntwo\n\ny\r", codex, true),
            [
                Paste("one"),
                Return,
                Paste("two"),
                Return,
                Return,
                Keys("y"),
                Return
            ]
        );
        assert_eq!(plan("ls\n", None, true), [Keys("ls"), Return]);
        assert_eq!(plan("\n", codex, true), [Return]);
        assert_eq!(plan("", codex, true), []);
    }

    #[test]
    fn control_characters_are_never_pasted() {
        for text in ["a\tb", "\x1b[A", "ab\x7f"] {
            assert_eq!(plan(text, Some(Runtime::Claude), true), [Keys(text)]);
        }
    }
}
