//! How text the keyboard commits at once reaches the program.
use ox_desk_core::runtime::Runtime;
use ox_host_web::terminal_protocol::Input;
use unicode_segmentation::UnicodeSegmentation;

/// The most parts one commit is sent in. The queue has room for 64 frames and
/// takes all parts or none.
const MAX_PARTS: usize = 16;

/// The input for what the keyboard committed. Text with very many lines, such
/// as a clipboard suggestion, goes as keys in one frame.
pub(crate) fn frames(text: &str, runtime: Option<Runtime>, bracketed: bool) -> Vec<Input> {
    let commits = plan(text, runtime, bracketed);
    if commits.len() > MAX_PARTS {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        return vec![Input::Keys { text }];
    }
    let input = |commit| match commit {
        Commit::Keys(keys) => Input::Keys { text: keys.into() },
        Commit::Paste(text) => Input::Paste { text: text.into() },
        Commit::Return => Input::Keys { text: "\r".into() },
    };
    commits.into_iter().map(input).collect()
}

#[derive(Debug, PartialEq, Eq)]
enum Commit<'a> {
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
fn plan(text: &str, runtime: Option<Runtime>, bracketed: bool) -> Vec<Commit<'_>> {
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

    #[test]
    fn a_commit_never_needs_more_frames_than_the_queue_holds() {
        let codex = Some(Runtime::Codex);
        let sent = |text: &str| serde_json::to_value(frames(text, codex, true)).unwrap();
        assert_eq!(
            sent("one\nb"),
            serde_json::json!([
                {"type": "paste", "text": "one"},
                {"type": "keys", "text": "\r"},
                {"type": "keys", "text": "b"},
            ])
        );
        assert_eq!(frames(&"ab\n".repeat(8), codex, true).len(), MAX_PARTS);
        let lines = "ab\r\ncd\n".repeat(50);
        assert_eq!(
            sent(&lines),
            serde_json::json!([{"type": "keys", "text": "ab\rcd\r".repeat(50)}])
        );
    }
}
