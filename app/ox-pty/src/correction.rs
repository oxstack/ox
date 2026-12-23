//! Changes the word a person just typed into an agent's prompt.
//!
//! A phone cannot tell which word it would change: keys it sent may still be
//! unread, and another client may have moved the cursor. The PTY thread keeps
//! a short record of what was typed, compares it with the screen, and changes
//! the word only when both agree. Any doubt leaves the text as it was typed.

use crate::{Grid, InputModes, Row, Screen};
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

/// How long the prompt may take to show the typed word, and then the new one.
/// The tests start processes on busy machines, so they wait longer.
const SETTLE: Duration = Duration::from_millis(if cfg!(test) { 3000 } else { 250 });
/// The longest word or tail a correction may replace, in characters.
const MAX_WORD: usize = 64;
const MAX_RECORD: usize = 256;
/// The longest paste that still counts as typing, in bytes.
const MAX_TYPED_PASTE: usize = 256;
/// How many typed characters the screen has to show, without blanks.
const COMPARED: usize = 16;
/// How many rows of the prompt are read, counted from the cursor.
const PROMPT_ROWS: usize = 6;
/// Input taken from the channel while a check or hold is pending, so an Esc or
/// Ctrl key behind it can end the wait.
const MAX_WAITING_INPUT: usize = 256;

/// An agent whose prompt OX can read. The host launched it, so it knows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Agent {
    Claude,
    Codex,
    OpenCode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplaceOutcome {
    /// The prompt shows the new word.
    Applied,
    /// The new word was written and the prompt did not show it in time.
    Unconfirmed,
    /// Nothing was changed. The suffix was typed if it was valid.
    Refused(RefuseReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefuseReason {
    /// Not an agent whose prompt is known.
    Unsupported,
    /// A text outside the size limits or with a control character.
    Bounds,
    /// The program does not take bracketed paste, or reads whole lines.
    Mode,
    /// An earlier correction timed out in this prompt.
    Paused,
    /// The text does not start with a plain word.
    Word,
    /// The text is not what was typed last.
    Record,
    /// The prompt is a slash or shell command.
    Command,
    /// The screen did not show the typed text in time.
    Timeout,
    /// An Esc or Ctrl key arrived first.
    Interrupted,
    /// The terminal ended.
    Ended,
}

impl RefuseReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Bounds => "bounds",
            Self::Mode => "mode",
            Self::Paused => "paused",
            Self::Word => "word",
            Self::Record => "record",
            Self::Command => "command",
            Self::Timeout => "timeout",
            Self::Interrupted => "interrupted",
            Self::Ended => "ended",
        }
    }
}

/// Receives the outcome on the PTY thread, so it must not block. What it holds
/// lives until the change is finished.
pub type ReplaceAnswer = Box<dyn FnOnce(ReplaceOutcome) + Send>;

/// Input for the program and what it does to the record of typed text.
pub struct PtyInput(Item);

enum Item {
    Bytes { data: Vec<u8>, effect: Effect },
    Replace(Replace),
}

#[derive(Debug, Eq, PartialEq)]
enum Effect {
    /// The host no longer knows what stands before the cursor.
    Forget,
    /// Return: the next text starts a new prompt.
    Submit,
    Erase(usize),
    Type(String),
    Paste(String),
}

impl PtyInput {
    /// Input whose effect on the prompt is unknown.
    pub fn other(data: Vec<u8>) -> Self {
        Self(Item::Bytes {
            data,
            effect: Effect::Forget,
        })
    }

    /// Keys a person pressed, as the program receives them.
    pub fn typed(data: Vec<u8>) -> Self {
        let effect = match std::str::from_utf8(&data) {
            Ok("\r") => Effect::Submit,
            Ok(keys) if !keys.is_empty() && keys.bytes().all(|key| key == 0x7f) => {
                Effect::Erase(keys.len())
            }
            Ok(text) if !text.is_empty() && !text.contains(char::is_control) => {
                Effect::Type(text.into())
            }
            _ => Effect::Forget,
        };
        Self(Item::Bytes { data, effect })
    }

    /// A complete paste of `text`, encoded for the program.
    pub fn paste(text: &str, modes: InputModes) -> Self {
        let typed = modes.bracketed_paste
            && !text.is_empty()
            && text.len() <= MAX_TYPED_PASTE
            && !text.contains(char::is_control);
        Self(Item::Bytes {
            data: modes.encode_paste(text),
            effect: if typed {
                Effect::Paste(text.into())
            } else {
                Effect::Forget
            },
        })
    }

    /// Replace `old`, which ends at the cursor, with `new` and `suffix`. When
    /// that is not safe, only `suffix` is typed.
    pub fn replace(old: String, new: String, suffix: String, answer: ReplaceAnswer) -> Self {
        Self(Item::Replace(Replace {
            old,
            new,
            suffix,
            written: false,
            answer: Some(answer),
        }))
    }

    /// Whether there is nothing to send.
    pub fn is_empty(&self) -> bool {
        matches!(&self.0, Item::Bytes { data, .. } if data.is_empty())
    }

    /// An Esc or Ctrl key, which must not wait for a correction. Programs that
    /// asked for the Kitty protocol get those keys as `CSI ... u`.
    fn interrupts(&self) -> bool {
        match &self.0 {
            Item::Bytes { data, .. } => match data.as_slice() {
                [b'\r' | b'\t'] => false,
                [key] => *key < 0x20,
                [0x1b, b'[', .., b'u'] => true,
                _ => false,
            },
            Item::Replace(_) => false,
        }
    }
}

struct Replace {
    old: String,
    new: String,
    suffix: String,
    written: bool,
    answer: Option<ReplaceAnswer>,
}

impl Replace {
    fn answer(&mut self, outcome: ReplaceOutcome) {
        if let Some(answer) = self.answer.take() {
            answer(outcome);
        }
    }

    fn typed_suffix(&self) -> Option<&str> {
        (self.suffix.chars().count() == 1 && !self.suffix.contains(char::is_control))
            .then_some(self.suffix.as_str())
    }

    fn in_bounds(&self) -> bool {
        let sized = |text: &str| (1..=MAX_WORD).contains(&text.chars().count());
        sized(&self.old)
            && sized(&self.new)
            && !self.new.contains(char::is_control)
            && (self.suffix.is_empty() || self.typed_suffix().is_some())
    }
}

impl Drop for Replace {
    fn drop(&mut self) {
        self.answer(if self.written {
            ReplaceOutcome::Unconfirmed
        } else {
            ReplaceOutcome::Refused(RefuseReason::Ended)
        });
    }
}

/// What was typed since the last point the host was sure of.
struct Record {
    text: String,
    /// `text` begins where the prompt was empty.
    fresh: bool,
    /// The prompt began with `/` or `!`. OpenCode does not show the `!`.
    command: bool,
}

impl Record {
    fn new() -> Self {
        Self {
            text: String::new(),
            fresh: true,
            command: false,
        }
    }

    fn forget(&mut self) {
        self.text.clear();
        self.fresh = false;
    }

    fn append(&mut self, text: &str) {
        self.command |= self.text.is_empty() && text.starts_with(['/', '!']);
        self.text.push_str(text);
        if let Some(excess) = self.text.chars().count().checked_sub(MAX_RECORD + 1) {
            let cut = self.text.char_indices().nth(excess + 1);
            self.text.drain(..cut.map_or(self.text.len(), |(at, _)| at));
            self.fresh = false;
        }
    }

    fn erase(&mut self, presses: usize) {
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

    /// The last characters the screen has to show, without blanks.
    fn compared(&self) -> Vec<char> {
        let mut tail: Vec<_> = (self.text.chars().rev())
            .filter(|character| !character.is_whitespace())
            .take(COMPARED)
            .collect();
        tail.reverse();
        tail
    }

    /// Whether `old` is the text typed last, and starts with a whole word.
    fn admits(&self, old: &str) -> Result<(), RefuseReason> {
        if self.command {
            return Err(RefuseReason::Command);
        }
        let word = old.split(char::is_whitespace).next().unwrap_or_default();
        let word = word.trim_end_matches(['.', ',', '?', '!']);
        if !word.contains(char::is_alphabetic)
            || !(word.chars()).all(|c| c.is_alphabetic() || matches!(c, '\'' | '’'))
            || !(old.graphemes(true)).all(|cluster| cluster.chars().count() == 1)
        {
            return Err(RefuseReason::Word);
        }
        let before = self.text.strip_suffix(old).ok_or(RefuseReason::Record)?;
        match before.chars().next_back() {
            Some(character) if character.is_whitespace() => Ok(()),
            None if self.fresh => Ok(()),
            _ => Err(RefuseReason::Record),
        }
    }
}

/// The prompt up to the cursor.
#[derive(Default, Eq, PartialEq)]
struct Prompt {
    cursor: (u16, u16),
    /// Every character that is not blank, and whether a blank or the edge of
    /// the prompt stands before it.
    text: Vec<(char, bool)>,
    /// A letter or digit stands under the cursor.
    inside_word: bool,
    /// The rows lead to the agent's prompt marker.
    marked: bool,
    /// The prompt is a slash or shell command.
    command: bool,
}

fn blank(row: &Row, column: usize) -> bool {
    row.cells
        .get(column)
        .is_none_or(|cell| cell.text.chars().all(char::is_whitespace))
}

fn first_text(row: &Row, from: usize) -> Option<usize> {
    (from..row.cells.len()).find(|&column| !blank(row, column))
}

impl Prompt {
    fn read(grid: &Grid, cursor: (u16, u16), agent: Agent) -> Self {
        let (y, x) = (usize::from(cursor.0), usize::from(cursor.1));
        let mut prompt = Self {
            cursor,
            ..Self::default()
        };
        let Some(row) = grid.rows.get(y) else {
            return prompt;
        };
        prompt.inside_word = row
            .cells
            .get(x)
            .and_then(|cell| cell.text.chars().next())
            .is_some_and(char::is_alphanumeric);
        let mut first = None;
        let mut rows = Vec::new();
        for row in grid.rows[..=y].iter().rev().take(PROMPT_ROWS) {
            let end = if rows.is_empty() { x } else { row.cells.len() };
            let at = |column: usize, marker: &str| {
                row.cells
                    .get(column)
                    .is_some_and(|cell| cell.text == marker)
            };
            // Where the row's own text starts, and whether the prompt goes on above.
            let (start, more) = match agent {
                Agent::Claude | Agent::Codex => {
                    let marker = if agent == Agent::Claude { "❯" } else { "›" };
                    if at(0, marker) {
                        prompt.marked = true;
                        (1, false)
                    } else {
                        // A menu or a dialog does not keep the prompt's indent.
                        (0, blank(row, 0) && blank(row, 1))
                    }
                }
                Agent::OpenCode => match first_text(row, 0) {
                    Some(column) if at(column, "┃") => {
                        prompt.marked = true;
                        // The box starts with an empty row.
                        let text = first_text(row, column + 1).is_some();
                        (column + 1, text || rows.is_empty())
                    }
                    _ if rows.is_empty() => (0, false),
                    _ => break,
                },
            };
            first = first_text(row, start)
                .and_then(|column| row.cells[column].text.chars().next())
                .or(first);
            rows.push((row, start, end));
            if !more {
                break;
            }
        }
        for (row, start, end) in rows.into_iter().rev() {
            for column in start..end.min(row.cells.len()) {
                if !blank(row, column) {
                    let edge = column == start || blank(row, column - 1);
                    let mut characters = row.cells[column].text.chars();
                    (prompt.text).extend(characters.next().map(|character| (character, edge)));
                    prompt.text.extend(characters.map(|c| (c, false)));
                }
            }
        }
        // OpenCode names the shell mode below the text and hides the `!`.
        let shell = agent == Agent::OpenCode
            && grid.rows[y..].iter().take(PROMPT_ROWS + 2).any(|row| {
                let mut text = (row.cells.iter())
                    .filter(|cell| !cell.text.is_empty())
                    .flat_map(|cell| cell.text.chars())
                    .skip_while(|c| c.is_whitespace())
                    .peekable();
                text.next_if_eq(&'┃').is_some()
                    && text.collect::<String>().split_whitespace().next() == Some("Shell")
            });
        prompt.command = shell || matches!(first, Some('/' | '!'));
        prompt
    }

    fn shows(&self, typed: &[char]) -> bool {
        self.text.len() >= typed.len()
            && self.text[self.text.len() - typed.len()..]
                .iter()
                .map(|(character, _)| character)
                .eq(typed)
    }

    /// Whether a blank or the marker stands before the last `count` characters.
    fn starts_at_edge(&self, count: usize) -> bool {
        (self.text.len().checked_sub(count))
            .and_then(|at| self.text.get(at))
            .is_some_and(|(_, edge)| *edge)
    }
}

/// What the PTY thread does next. It asks only when all earlier bytes are written.
pub(crate) enum Step {
    Write(Vec<u8>),
    /// A checked change, to be written before more output is read.
    Correct(Vec<u8>),
    /// Something finished. Ask again after reading the available output.
    Again,
    /// Nothing to write until more output, more input or the deadline.
    Rest,
}

enum Turn {
    Idle,
    /// The typed word is not on the screen yet.
    Check {
        replace: Replace,
        until: Instant,
    },
    /// A paste was written. Later input waits until the prompt shows it.
    /// OpenCode otherwise puts the next key before it.
    Hold {
        replace: Option<Replace>,
        before: Option<Prompt>,
        until: Option<Instant>,
    },
}

/// Orders all input for one terminal and keeps the record its clients share.
pub(crate) struct Corrector {
    agent: Option<Agent>,
    record: Record,
    paused: bool,
    queue: VecDeque<PtyInput>,
    turn: Turn,
}

impl Corrector {
    pub(crate) fn new(agent: Option<Agent>) -> Self {
        Self {
            agent,
            record: Record::new(),
            paused: false,
            queue: VecDeque::new(),
            turn: Turn::Idle,
        }
    }

    pub(crate) fn take_input(&mut self, input: &flume::Receiver<PtyInput>) {
        let limit = if matches!(self.turn, Turn::Idle) {
            1
        } else {
            MAX_WAITING_INPUT
        };
        while self.queue.len() < limit
            && let Ok(next) = input.try_recv()
        {
            self.queue.push_back(next);
        }
    }

    /// The program is gone. Unfinished replacements answer as they are dropped.
    pub(crate) fn clear(&mut self) {
        self.queue.clear();
        self.turn = Turn::Idle;
    }

    /// Whether the next step compares the screen, which must be up to date.
    pub(crate) fn reads_screen(&self) -> bool {
        match &self.turn {
            Turn::Idle => matches!(self.queue.front(), Some(PtyInput(Item::Replace(_)))),
            Turn::Check { .. } | Turn::Hold { .. } => true,
        }
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        match &self.turn {
            Turn::Idle => None,
            Turn::Check { until, .. } => Some(*until),
            Turn::Hold { until, .. } => *until,
        }
    }

    /// `up_to_date` says whether the screen has all available output, and
    /// `line_mode` whether the terminal hands the program whole lines.
    pub(crate) fn advance(
        &mut self,
        now: Instant,
        screen: &Mutex<Screen>,
        up_to_date: bool,
        line_mode: impl FnOnce() -> bool,
    ) -> Step {
        match std::mem::replace(&mut self.turn, Turn::Idle) {
            Turn::Idle => match self.queue.pop_front() {
                None => Step::Rest,
                Some(PtyInput(Item::Bytes { data, effect })) => {
                    self.record_bytes(effect, screen);
                    Step::Write(data)
                }
                Some(PtyInput(Item::Replace(replace))) => {
                    match self.admit(&replace, screen, line_mode) {
                        Ok(()) => {
                            self.turn = Turn::Check {
                                replace,
                                until: now + SETTLE,
                            };
                            Step::Again
                        }
                        Err(reason) => self.refuse(replace, reason),
                    }
                }
            },
            Turn::Check { replace, until } => {
                if self.queue.iter().any(PtyInput::interrupts) {
                    return self.refuse(replace, RefuseReason::Interrupted);
                }
                match (up_to_date.then(|| self.check(&replace.old, screen))).flatten() {
                    Some(Ok(prompt)) => self.commit(replace, prompt),
                    Some(Err(reason)) => self.refuse(replace, reason),
                    None if now >= until => {
                        self.paused = true;
                        self.refuse(replace, RefuseReason::Timeout)
                    }
                    None => {
                        self.turn = Turn::Check { replace, until };
                        Step::Rest
                    }
                }
            }
            Turn::Hold {
                replace,
                before,
                until,
            } => {
                let until = until.unwrap_or(now + SETTLE);
                let shown = self.prompt(screen).is_some_and(|prompt| {
                    prompt.shows(&self.record.compared()) && Some(&prompt) != before.as_ref()
                });
                if !shown && now < until && !self.queue.iter().any(PtyInput::interrupts) {
                    self.turn = Turn::Hold {
                        replace,
                        before,
                        until: Some(until),
                    };
                    return Step::Rest;
                }
                if let Some(mut replace) = replace {
                    replace.answer(if shown {
                        ReplaceOutcome::Applied
                    } else {
                        self.record.forget();
                        ReplaceOutcome::Unconfirmed
                    });
                }
                Step::Again
            }
        }
    }

    fn record_bytes(&mut self, effect: Effect, screen: &Mutex<Screen>) {
        if self.agent.is_none() {
            return;
        }
        match effect {
            Effect::Forget => self.record.forget(),
            Effect::Submit => {
                self.record = Record::new();
                self.paused = false;
            }
            Effect::Erase(presses) => self.record.erase(presses),
            Effect::Type(text) => self.record.append(&text),
            Effect::Paste(text) => {
                self.record.append(&text);
                if text.contains(|character: char| !character.is_whitespace()) {
                    self.turn = Turn::Hold {
                        replace: None,
                        before: self.prompt(screen),
                        until: None,
                    };
                }
            }
        }
    }

    /// What can be decided without the prompt's text.
    fn admit(
        &self,
        replace: &Replace,
        screen: &Mutex<Screen>,
        line_mode: impl FnOnce() -> bool,
    ) -> Result<(), RefuseReason> {
        if self.agent.is_none() {
            return Err(RefuseReason::Unsupported);
        }
        if !replace.in_bounds() {
            return Err(RefuseReason::Bounds);
        }
        if !screen.lock().unwrap().input_modes().bracketed_paste || line_mode() {
            return Err(RefuseReason::Mode);
        }
        if self.paused {
            return Err(RefuseReason::Paused);
        }
        self.record.admits(&replace.old)
    }

    fn prompt(&self, screen: &Mutex<Screen>) -> Option<Prompt> {
        let (grid, cursor) = screen.lock().unwrap().settled_view().ok()??;
        Some(Prompt::read(&grid, cursor, self.agent?))
    }

    /// `None` while the screen may still catch up.
    fn check(&self, old: &str, screen: &Mutex<Screen>) -> Option<Result<Prompt, RefuseReason>> {
        let prompt = self.prompt(screen)?;
        if prompt.inside_word || !prompt.marked || !prompt.shows(&self.record.compared()) {
            return None;
        }
        if prompt.command {
            return Some(Err(RefuseReason::Command));
        }
        // Nothing typed before the word says where it starts.
        if self.record.text.len() == old.len()
            && !prompt.starts_at_edge(old.chars().filter(|c| !c.is_whitespace()).count())
        {
            return None;
        }
        Some(Ok(prompt))
    }

    fn commit(&mut self, mut replace: Replace, before: Prompt) -> Step {
        let kept = self.record.text.len() - replace.old.len();
        self.record.text.truncate(kept);
        let text = format!("{}{}", replace.new, replace.suffix);
        self.record.append(&text);
        let mut bytes = vec![0x7f; replace.old.chars().count()];
        if self.agent == Some(Agent::OpenCode) {
            // It puts keys that follow a paste too soon before it, so a stalled
            // OpenCode would mix up the text. It takes keys in order.
            bytes.extend(text.as_bytes());
        } else {
            let modes = InputModes {
                bracketed_paste: true,
                ..InputModes::default()
            };
            bytes.extend(modes.encode_paste(&text));
        }
        replace.written = true;
        self.turn = Turn::Hold {
            replace: Some(replace),
            before: Some(before),
            until: None,
        };
        Step::Correct(bytes)
    }

    fn refuse(&mut self, mut replace: Replace, reason: RefuseReason) -> Step {
        replace.answer(ReplaceOutcome::Refused(reason));
        match replace.typed_suffix() {
            Some(suffix) => {
                if self.agent.is_some() {
                    self.record.append(suffix);
                }
                Step::Write(suffix.into())
            }
            None => Step::Again,
        }
    }
}

#[cfg(test)]
mod tests;
