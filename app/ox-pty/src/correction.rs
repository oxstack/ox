//! Changes the word a person just typed into an agent's prompt.
//!
//! A phone cannot tell which word it would change: keys it sent may still be
//! unread, and another client may have moved the cursor. The PTY thread keeps
//! a short record of what was typed, compares it with the screen, and changes
//! the word only when both agree. Any doubt leaves the text as it was typed.

use crate::{Grid, InputModes, Row, Screen};
use ox_terminal_grid::CellWidth;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

#[path = "../../common/terminal_record.rs"]
mod record;
use record::{MAX_TYPED_PASTE, MAX_WORD, Record, Unfit};

/// How long the prompt may take to show the typed word, and then the new one.
/// The tests start processes on busy machines, so they wait longer.
const SETTLE: Duration = Duration::from_millis(if cfg!(test) { 3000 } else { 250 });
/// How many typed characters the screen has to show at least, without blanks.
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

impl From<Unfit> for RefuseReason {
    fn from(unfit: Unfit) -> Self {
        match unfit {
            Unfit::Command => Self::Command,
            Unfit::Word => Self::Word,
            Unfit::Record => Self::Record,
        }
    }
}

/// What stands between two characters of the prompt.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Gap {
    /// This many blank cells in one row.
    Blanks(usize),
    /// A new row, or the start of the prompt. Programs break rows at a blank,
    /// which they may not show, and inside long words.
    #[default]
    Row,
}

impl Gap {
    const NONE: Self = Self::Blanks(0);

    /// Whether `typed` blanks can look like this. A new row hides how many
    /// blanks it took, so an `exact` count needs at most one.
    fn fits(self, typed: usize, exact: bool) -> bool {
        match self {
            Self::Blanks(shown) => shown == typed,
            Self::Row => typed <= 1 || !exact,
        }
    }
}

/// The prompt up to the cursor.
#[derive(Default, Eq, PartialEq)]
struct Prompt {
    cursor: (u16, u16),
    /// Every character that is not blank, and what stands before it.
    text: Vec<(char, Gap)>,
    /// What stands between the text and the cursor.
    end: Gap,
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
            prompt.end = Gap::Row;
            for cell in row.cells.iter().take(end).skip(start) {
                // The rest of a wide character, or the room one did not fit in.
                if matches!(cell.width, CellWidth::Continuation | CellWidth::WrapSpacer) {
                    continue;
                }
                if cell.text.chars().all(char::is_whitespace) {
                    if let Gap::Blanks(count) = &mut prompt.end {
                        *count += 1;
                    }
                    continue;
                }
                for character in cell.text.chars() {
                    let gap = std::mem::replace(&mut prompt.end, Gap::NONE);
                    prompt.text.push((character, gap));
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

    /// Whether `typed` arrived, whose last `exact` characters were just
    /// written. Blanks at the end do not count: OpenCode keeps the cursor
    /// inside its box, so a blank at the edge is never seen. `shows` does count
    /// them, so nothing is erased there.
    fn confirms(mut self, typed: &str, exact: usize) -> bool {
        let text = typed.trim_end();
        self.end = Gap::Row;
        let blanks = typed.chars().count() - text.chars().count();
        self.shows(text, exact.saturating_sub(blanks)).is_some()
    }

    /// Whether `typed` ends at the cursor, and what stands before the part
    /// that was compared: at least the last `exact` characters, with the same
    /// blanks, because a correction erases by their number.
    fn shows(&self, typed: &str, exact: usize) -> Option<Gap> {
        let mut shown = self.text.iter().rev();
        let mut gap = self.end;
        let (mut blanks, mut letters) = (0, 0);
        for (index, character) in typed.chars().rev().enumerate() {
            if index >= exact && letters >= COMPARED {
                break;
            }
            if character.is_whitespace() {
                blanks += 1;
                continue;
            }
            let (found, before) = shown.next()?;
            if *found != character || !gap.fits(blanks, index < exact) {
                return None;
            }
            (gap, blanks) = (*before, 0);
            letters += 1;
        }
        // The first blanks may be only some of those on the screen.
        (blanks == 0 || gap != Gap::NONE).then_some(gap)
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
                let written = replace.as_ref().map_or(0, |replace| {
                    replace.new.chars().count() + replace.suffix.chars().count()
                });
                let shown = self.prompt(screen).is_some_and(|prompt| {
                    Some(&prompt) != before.as_ref() && prompt.confirms(&self.record.text, written)
                });
                if !shown && now < until && !self.queue.iter().any(PtyInput::interrupts) {
                    self.turn = Turn::Hold {
                        replace,
                        before,
                        until: Some(until),
                    };
                    return Step::Rest;
                }
                // A menu may have taken it, so the record would not match the
                // screen again and every later paste would wait in vain.
                if !shown {
                    self.record.forget();
                }
                if let Some(mut replace) = replace {
                    replace.answer(if shown {
                        ReplaceOutcome::Applied
                    } else {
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
        Ok(self.record.admits(&replace.old)?)
    }

    fn prompt(&self, screen: &Mutex<Screen>) -> Option<Prompt> {
        let (grid, cursor) = screen.lock().unwrap().settled_view().ok()??;
        Some(Prompt::read(&grid, cursor, self.agent?))
    }

    /// `None` while the screen may still catch up.
    fn check(&self, old: &str, screen: &Mutex<Screen>) -> Option<Result<Prompt, RefuseReason>> {
        let prompt = self.prompt(screen)?;
        if prompt.inside_word || !prompt.marked {
            return None;
        }
        // All of `old` and the blank before it: one Backspace is sent for each
        // of its characters, and the program may have dropped a key.
        let before = prompt.shows(&self.record.text, old.chars().count() + 1)?;
        if prompt.command {
            return Some(Err(RefuseReason::Command));
        }
        // Nothing typed before the word says where it starts.
        if self.record.text.len() == old.len() && before == Gap::NONE {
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
