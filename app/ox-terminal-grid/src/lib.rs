//! Owned terminal viewport shared by the VT engine and remote clients.
use serde::{Deserialize, Serialize};

/// An owned viewport. It remains valid as the terminal writes, resizes or scrolls.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grid {
    pub size: (u16, u16),
    pub cursor: Option<(u16, u16)>,
    pub rows: Vec<Row>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub cells: Vec<Cell>,
    #[serde(default, rename = "w", skip_serializing_if = "is_false")]
    pub wrapped: bool,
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

/// Compact field names and omitted defaults keep full viewport snapshots small.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
