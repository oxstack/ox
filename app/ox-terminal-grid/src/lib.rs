//! Owned terminal viewport shared by the VT engine and remote clients.
use serde::{Deserialize, Serialize};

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
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub cells: Vec<Cell>,
    #[serde(default, rename = "w", skip_serializing_if = "is_false")]
    pub wrapped: bool,
    #[serde(default, rename = "p", skip_serializing_if = "PromptMark::is_none")]
    pub prompt: PromptMark,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

impl Grid {
    /// Recover visible text for consumers such as provider sign-in prompts.
    pub fn contents(&self) -> String {
        let mut text = String::new();
        for row in &self.rows {
            let occupied = row.cells.iter().rposition(|cell| !cell.text.is_empty());
            let end = if row.wrapped {
                row.cells.len()
            } else {
                occupied.map_or(0, |column| column + 1)
            };
            for cell in &row.cells[..end] {
                if matches!(cell.width, CellWidth::Continuation | CellWidth::WrapSpacer) {
                    continue;
                }
                if cell.text.is_empty() {
                    text.push(' ');
                } else {
                    text.push_str(&cell.text);
                }
            }
            if !row.wrapped {
                text.push('\n');
            }
        }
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
