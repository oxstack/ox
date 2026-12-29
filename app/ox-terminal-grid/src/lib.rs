//! Owned terminal viewport shared by the VT engine and remote clients.
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// Defaults sent by the client before launch and when its appearance changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientTheme {
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub cursor: [u8; 3],
    pub ansi: [[u8; 3]; 16],
}

impl ClientTheme {
    pub fn palette(self) -> [[u8; 3]; 256] {
        let mut palette = [[0; 3]; 256];
        palette[..16].copy_from_slice(&self.ansi);

        const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        for (index, color) in palette[16..232].iter_mut().enumerate() {
            *color = [LEVELS[index / 36], LEVELS[index / 6 % 6], LEVELS[index % 6]];
        }
        for (index, color) in palette[232..].iter_mut().enumerate() {
            *color = [8 + index as u8 * 10; 3];
        }
        palette
    }
}

/// An owned viewport. It remains valid as the terminal writes, resizes or scrolls.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grid {
    pub size: (u16, u16),
    pub cursor: Option<(u16, u16)>,
    pub rows: Vec<Row>,
    #[serde(flatten)]
    pub presentation: GridPresentation,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridPresentation {
    #[serde(default, skip_serializing_if = "CursorShape::is_block")]
    pub cursor_shape: CursorShape,
    #[serde(default, skip_serializing_if = "is_false")]
    pub cursor_blink: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<[u8; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<[u8; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_color: Option<[u8; 3]>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bracketed_paste: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mouse_tracking: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub struct Row {
    pub cells: Vec<Cell>,
    #[serde(default, rename = "w", skip_serializing_if = "is_false")]
    pub wrapped: bool,
    #[serde(default, rename = "p", skip_serializing_if = "PromptMark::is_none")]
    pub prompt: PromptMark,
}

/// The text a search for `query` reads: unchanged when the query names an
/// uppercase letter, lowercased otherwise. Every byte offset stays valid for
/// the original text, so a match can be mapped back to its cells.
pub fn smart_case<'a>(query: &str, text: &'a str) -> Cow<'a, str> {
    fn lower(character: char) -> char {
        let mut lower = character.to_lowercase();
        match (lower.next(), lower.next()) {
            (Some(one), None) if one.len_utf8() == character.len_utf8() => one,
            _ => character,
        }
    }
    if query.chars().any(char::is_uppercase) || !text.chars().any(char::is_uppercase) {
        Cow::Borrowed(text)
    } else {
        text.chars().map(lower).collect()
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, Hash)]
pub enum CellWidth {
    #[default]
    #[serde(rename = "s")]
    Single,
    #[serde(rename = "d")]
    Double,
    #[serde(rename = "c")]
    Continuation,
    #[serde(rename = "w")]
    WrapSpacer,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorShape {
    #[default]
    Block,
    HollowBlock,
    Bar,
    Underline,
}

impl CursorShape {
    fn is_block(&self) -> bool {
        *self == Self::Block
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PromptMark {
    #[default]
    None,
    Prompt,
    Continuation,
}

impl PromptMark {
    fn is_none(&self) -> bool {
        *self == Self::None
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl Underline {
    fn is_none(&self) -> bool {
        *self == Self::None
    }
}

/// Compact field names and omitted defaults keep full viewport snapshots small.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub struct Cell {
    #[serde(default, rename = "t", skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, rename = "w", skip_serializing_if = "CellWidth::is_single")]
    pub width: CellWidth,
    #[serde(default, rename = "f", skip_serializing_if = "Option::is_none")]
    pub foreground: Option<[u8; 3]>,
    #[serde(default, rename = "b", skip_serializing_if = "Option::is_none")]
    pub background: Option<[u8; 3]>,
    #[serde(default, rename = "h", skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, rename = "i", skip_serializing_if = "is_false")]
    pub italic: bool,
    #[serde(default, rename = "v", skip_serializing_if = "is_false")]
    pub inverse: bool,
    #[serde(default, rename = "d", skip_serializing_if = "is_false")]
    pub faint: bool,
    #[serde(default, rename = "k", skip_serializing_if = "is_false")]
    pub blink: bool,
    #[serde(default, rename = "n", skip_serializing_if = "is_false")]
    pub invisible: bool,
    #[serde(default, rename = "s", skip_serializing_if = "is_false")]
    pub strikethrough: bool,
    #[serde(default, rename = "o", skip_serializing_if = "is_false")]
    pub overline: bool,
    #[serde(default, rename = "u", skip_serializing_if = "Underline::is_none")]
    pub underline: Underline,
    #[serde(default, rename = "uc", skip_serializing_if = "Option::is_none")]
    pub underline_color: Option<[u8; 3]>,
    #[serde(default, rename = "l", skip_serializing_if = "Option::is_none")]
    pub hyperlink: Option<String>,
}

/// Owned changes to an existing viewport. Row indexes are zero-based and sorted.
#[derive(Debug, PartialEq, Eq)]
pub struct RowDelta {
    pub size: (u16, u16),
    pub cursor: Option<(u16, u16)>,
    pub rows: Vec<(u16, Row)>,
    pub presentation: GridPresentation,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ViewportUpdate {
    Full(Grid),
    Delta(RowDelta),
}

/// Applies ordered updates without touching the last usable grid on a gap.
#[derive(Default)]
pub struct ViewportState {
    current: Option<(u64, Grid)>,
}

impl ViewportState {
    pub fn grid(&self) -> Option<&Grid> {
        self.current.as_ref().map(|(_, grid)| grid)
    }

    pub fn apply(&mut self, sequence: u64, update: ViewportUpdate) -> Option<&Grid> {
        if sequence == 0
            || self
                .current
                .as_ref()
                .is_some_and(|(last, _)| sequence <= *last)
        {
            return None;
        }
        match update {
            ViewportUpdate::Full(grid) => {
                let (height, width) = grid.size;
                if grid.rows.len() != usize::from(height)
                    || grid
                        .rows
                        .iter()
                        .any(|row| row.cells.len() != usize::from(width))
                    || grid.cursor.is_some_and(|(y, x)| y >= height || x >= width)
                {
                    return None;
                }
                self.current = Some((sequence, grid));
            }
            ViewportUpdate::Delta(delta) => {
                let (last, grid) = self.current.as_mut()?;
                if last.checked_add(1) != Some(sequence)
                    || grid.size != delta.size
                    || delta.rows.iter().any(|(y, row)| {
                        *y >= grid.size.0 || row.cells.len() != usize::from(grid.size.1)
                    })
                    || delta.rows.windows(2).any(|rows| rows[0].0 >= rows[1].0)
                    || delta
                        .cursor
                        .is_some_and(|(y, x)| y >= grid.size.0 || x >= grid.size.1)
                {
                    return None;
                }
                for (y, row) in delta.rows {
                    grid.rows[usize::from(y)] = row;
                }
                grid.cursor = delta.cursor;
                grid.presentation = delta.presentation;
                *last = sequence;
            }
        }
        self.current.as_ref().map(|(_, grid)| grid)
    }
}

/// A position in an owned viewport, ordered in reading order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    pub row: usize,
    pub column: usize,
}

/// An inclusive range of viewport cells. Endpoints may be in either order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection(pub Position, pub Position);

impl Selection {
    pub fn columns(self, row: usize) -> Option<std::ops::RangeInclusive<usize>> {
        let (first, last) = (self.0.min(self.1), self.0.max(self.1));
        (first.row..=last.row).contains(&row).then(|| {
            let start = if row == first.row { first.column } else { 0 };
            let end = if row == last.row {
                last.column
            } else {
                usize::MAX
            };
            start..=end
        })
    }
}

impl Grid {
    /// Copy an inclusive selection in reading order, joining soft-wrapped rows.
    /// Selecting either half of a double-width cell copies the whole grapheme.
    /// Full-screen programs pad rows with spaces to the last column. Those are left
    /// out when the selection covers a row to its end, unless it holds nothing else.
    /// A trailing space printed short of the last column is text and is copied.
    pub fn selected_text(&self, selection: Selection) -> String {
        let trimmed = self.text_in(selection, true);
        if trimmed.trim_matches('\n').is_empty() {
            return self.text_in(selection, false);
        }
        trimmed
    }

    fn text_in(&self, selection: Selection, trim_padding: bool) -> String {
        let mut text = String::new();
        let last = selection.0.row.max(selection.1.row);
        for (y, row) in self.rows.iter().enumerate() {
            let Some(columns) = selection.columns(y) else {
                continue;
            };
            let content_end = if row.wrapped {
                row.cells.len()
            } else {
                row.cells
                    .iter()
                    .rposition(|cell| !cell.text.is_empty())
                    .map_or(0, |x| x + 1)
            };
            let start = text.len();
            for (x, cell) in row.cells[..content_end].iter().enumerate() {
                if matches!(cell.width, CellWidth::Continuation | CellWidth::WrapSpacer)
                    || !(columns.contains(&x)
                        || cell.width == CellWidth::Double && columns.contains(&(x + 1)))
                {
                    continue;
                }
                if cell.text.is_empty() {
                    text.push(' ');
                } else {
                    text.push_str(&cell.text);
                }
            }
            let padded = !row.wrapped && content_end == row.cells.len();
            if trim_padding && padded && columns.end().saturating_add(1) >= content_end {
                text.truncate(start + text[start..].trim_end_matches(' ').len());
            }
            if !row.wrapped && y < last && y + 1 < self.rows.len() {
                text.push('\n');
            }
        }
        text
    }

    /// Recover visible text for consumers such as provider sign-in prompts.
    pub fn contents(&self) -> String {
        let Some(last) = self.rows.len().checked_sub(1) else {
            return String::new();
        };
        let mut text = self.selected_text(Selection(
            Position { row: 0, column: 0 },
            Position {
                row: last,
                column: usize::MAX,
            },
        ));
        text.truncate(text.trim_end_matches('\n').len());
        text
    }
}

impl CellWidth {
    fn is_single(&self) -> bool {
        *self == Self::Single
    }
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalEffect {
    Bell,
    TitleChanged(String),
    WorkingDirectoryChanged(String),
    Notification { title: String, body: String },
    Prompt(PromptEvent),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PromptKind {
    Primary,
    Right,
    Continuation,
    Secondary,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptEvent {
    Start(PromptKind),
    InputStart,
    OutputStart {
        command: String,
    },
    CommandEnd {
        exit_code: Option<i32>,
        error: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardLocation {
    Standard,
    Selection,
    Primary,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClipboardContent {
    pub mime: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClipboardWrite {
    pub location: ClipboardLocation,
    pub program: String,
    /// Empty means clear the clipboard at this location.
    pub contents: Vec<ClipboardContent>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClipboardRead {
    pub location: ClipboardLocation,
    pub program: String,
    pub mimes: Vec<String>,
    pub list_available: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AuthorizedClipboardRead {
    pub contents: Vec<ClipboardContent>,
    pub available: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(text: &str, wrapped: bool) -> Row {
        let cells = text
            .chars()
            .map(|text| Cell {
                text: text.into(),
                ..Default::default()
            })
            .collect();
        Row {
            cells,
            wrapped,
            ..Default::default()
        }
    }

    fn grid(rows: Vec<Row>) -> Grid {
        Grid {
            rows,
            ..Default::default()
        }
    }

    fn select(from: (usize, usize), to: (usize, usize)) -> Selection {
        let at = |(row, column)| Position { row, column };
        Selection(at(from), at(to))
    }

    #[test]
    fn copying_whole_rows_leaves_out_the_padding_a_program_wrote() {
        let grid = grid(vec![row("  ls -la   ", false), row("done  ", false)]);
        assert_eq!(grid.selected_text(select((0, 0), (1, 9))), "  ls -la\ndone");
        assert_eq!(grid.contents(), "  ls -la\ndone");
    }

    #[test]
    fn spaces_inside_a_line_are_copied() {
        let grid = grid(vec![row("one ", true), row("two  end   ", false)]);
        // A soft-wrapped row continues on the next one.
        assert_eq!(grid.selected_text(select((0, 0), (1, 12))), "one two  end");
        // The selection stops inside the row, on a space.
        assert_eq!(grid.selected_text(select((1, 0), (1, 4))), "two  ");
    }

    #[test]
    fn a_printed_space_short_of_the_last_column_is_copied() {
        let mut prompt = row("$ ", false);
        prompt.cells.resize_with(6, Cell::default);
        let grid = grid(vec![prompt]);
        assert_eq!(grid.selected_text(select((0, 0), (0, 5))), "$ ");
    }

    #[test]
    fn a_selection_of_only_spaces_is_copied_as_it_is() {
        let grid = grid(vec![row("a   ", false)]);
        assert_eq!(grid.selected_text(select((0, 1), (0, 3))), "   ");
    }
}
