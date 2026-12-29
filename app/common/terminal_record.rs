//! What was typed into an agent's prompt since the last sure point.
//!
//! The host keeps one record for all clients of a terminal and decides with it
//! which word a correction may change. A phone mirrors its own typing by the
//! same rules, to offer only what the host could accept.
use unicode_segmentation::UnicodeSegmentation;

/// The longest word or tail a correction may replace, in characters.
pub(crate) const MAX_WORD: usize = 64;
/// The longest paste that still counts as typing, in bytes.
pub(crate) const MAX_TYPED_PASTE: usize = 256;
/// How much typing is remembered, in characters.
pub(crate) const MAX_RECORD: usize = 256;

/// Why a text cannot be corrected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unfit {
    /// The prompt is a slash or shell command.
    Command,
    /// The text does not start with a plain word.
    Word,
    /// The text is not what was typed last.
    Record,
}

pub(crate) struct Record {
    pub(crate) text: String,
    /// `text` begins where the prompt was empty.
    pub(crate) fresh: bool,
    /// The prompt began with `/` or `!`. OpenCode does not show the `!`.
    pub(crate) command: bool,
}

impl Record {
    /// An empty prompt.
    pub(crate) fn new() -> Self {
        Self {
            text: String::new(),
            fresh: true,
            command: false,
        }
    }

    pub(crate) fn forget(&mut self) {
        self.text.clear();
        self.fresh = false;
    }

    pub(crate) fn append(&mut self, text: &str) {
        self.command |= self.text.is_empty() && text.starts_with(['/', '!']);
        self.text.push_str(text);
        if let Some(excess) = self.text.chars().count().checked_sub(MAX_RECORD + 1) {
            let cut = self.text.char_indices().nth(excess + 1);
            self.text.drain(..cut.map_or(self.text.len(), |(at, _)| at));
            self.fresh = false;
        }
    }

    pub(crate) fn erase(&mut self, presses: usize) {
        for _ in 0..presses {
            let Some((at, last)) = self.text.grapheme_indices(true).next_back() else {
                return self.forget();
            };
            // Programs disagree on how much of a longer cluster one press takes.
            if last.chars().count() != 1 {
                return self.forget();
            }
            let command = matches!(last, "/" | "!");
            self.text.truncate(at);
            if command && self.text.is_empty() {
                self.command = false;
            }
        }
    }

    /// Whether `old` is the text typed last, and starts with a whole word.
    pub(crate) fn admits(&self, old: &str) -> Result<(), Unfit> {
        if self.command {
            return Err(Unfit::Command);
        }
        let word = old.split(char::is_whitespace).next().unwrap_or_default();
        let word = word.trim_end_matches(['.', ',', '?', '!']);
        if !word.contains(char::is_alphabetic)
            || !(word.chars()).all(|c| c.is_alphabetic() || matches!(c, '\'' | '’'))
            || !(old.graphemes(true)).all(|cluster| cluster.chars().count() == 1)
        {
            return Err(Unfit::Word);
        }
        let before = self.text.strip_suffix(old).ok_or(Unfit::Record)?;
        match before.chars().next_back() {
            Some(character) if character.is_whitespace() => Ok(()),
            None if self.fresh => Ok(()),
            _ => Err(Unfit::Record),
        }
    }
}
