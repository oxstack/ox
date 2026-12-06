use super::{MAX_COLS, MAX_ROWS, size_allowed};
use ox_terminal_grid::{
    Cell, CellWidth, CursorShape, Grid, GridPresentation, PromptMark, Row, RowDelta, Underline,
    ViewportUpdate,
};
#[cfg(any(feature = "server", test))]
use std::collections::HashMap;

const MAX_CELL_BYTES: usize = 32;
const MAX_LINK_BYTES: usize = 4096;
const LINK_TABLE_BUDGET: usize = 64 * 1024;
const MAX_LOGIN_LINE_BYTES: usize = 8192;
// Header, login line, indexed rows, and all cell flags, colors and text.
pub(crate) const MAX_OUTPUT_BYTES: usize = 34
    + MAX_LOGIN_LINE_BYTES
    + LINK_TABLE_BUDGET
    + MAX_ROWS as usize * (3 + MAX_COLS as usize * (2 + 9 + 2 + 1 + MAX_CELL_BYTES));

pub(crate) struct WireViewport {
    pub sequence: u64,
    pub update: ViewportUpdate,
    pub echo: Option<bool>,
    pub login_url: Option<String>,
}

impl WireViewport {
    // Integers are little-endian. The binary tag selects a full grid (0) or
    // indexed rows (1). A delta with zero rows still updates cursor and echo.
    #[cfg(any(feature = "server", test))]
    pub fn encode(&self) -> Vec<u8> {
        let (kind, (height, width), cursor, presentation) = match &self.update {
            ViewportUpdate::Full(grid) => (0, grid.size, grid.cursor, grid.presentation),
            ViewportUpdate::Delta(delta) => (1, delta.size, delta.cursor, delta.presentation),
        };
        let mut out = vec![kind];
        out.extend(self.sequence.to_le_bytes());
        out.extend(height.to_le_bytes());
        out.extend(width.to_le_bytes());
        let (y, x) = cursor.unwrap_or((u16::MAX, u16::MAX));
        out.extend(y.to_le_bytes());
        out.extend(x.to_le_bytes());
        out.push(match self.echo {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        });
        if let Some(line) = &self.login_url {
            debug_assert!(line.len() <= MAX_LOGIN_LINE_BYTES);
            out.extend((line.len() as u16).to_le_bytes());
            out.extend(line.as_bytes());
        } else {
            out.extend(u16::MAX.to_le_bytes());
        }
        encode_presentation(presentation, &mut out);
        let mut links = HashMap::new();
        let count_at = out.len();
        out.extend([0, 0]);
        match &self.update {
            ViewportUpdate::Full(grid) => {
                for row in &grid.rows {
                    collect_links(row, &mut links, &mut out, count_at + 2);
                }
            }
            ViewportUpdate::Delta(delta) => {
                for (_, row) in &delta.rows {
                    collect_links(row, &mut links, &mut out, count_at + 2);
                }
            }
        }
        out[count_at..count_at + 2].copy_from_slice(&(links.len() as u16).to_le_bytes());
        match &self.update {
            ViewportUpdate::Full(grid) => {
                for row in &grid.rows {
                    encode_row(row, &links, &mut out);
                }
            }
            ViewportUpdate::Delta(delta) => {
                out.extend((delta.rows.len() as u16).to_le_bytes());
                for (index, row) in &delta.rows {
                    out.extend(index.to_le_bytes());
                    encode_row(row, &links, &mut out);
                }
            }
        }
        out
    }

    pub fn decode(mut bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_OUTPUT_BYTES {
            return None;
        }
        let kind = byte(&mut bytes)?;
        let sequence = u64::from_le_bytes(take::<8>(&mut bytes)?);
        let (height, width) = (u16_from(&mut bytes)?, u16_from(&mut bytes)?);
        if !size_allowed(height, width) || sequence == 0 {
            return None;
        }
        let size = (height, width);
        let cursor = match (u16_from(&mut bytes)?, u16_from(&mut bytes)?) {
            (u16::MAX, u16::MAX) => None,
            (y, x) if y < height && x < width => Some((y, x)),
            _ => return None,
        };
        let echo = match byte(&mut bytes)? {
            0 => None,
            1 => Some(false),
            2 => Some(true),
            _ => return None,
        };
        let login_url = match u16_from(&mut bytes)? {
            u16::MAX => None,
            n if usize::from(n) <= MAX_LOGIN_LINE_BYTES => Some(string(&mut bytes, n.into())?),
            _ => return None,
        };
        let presentation = decode_presentation(&mut bytes)?;
        let count = usize::from(u16_from(&mut bytes)?);
        if count > usize::from(height) * usize::from(width) {
            return None;
        }
        let mut remaining = LINK_TABLE_BUDGET;
        let mut links = Vec::with_capacity(count);
        for _ in 0..count {
            let len = usize::from(u16_from(&mut bytes)?);
            remaining = remaining.checked_sub(len + 2)?;
            if !(1..=MAX_LINK_BYTES).contains(&len) {
                return None;
            }
            links.push(string(&mut bytes, len)?);
        }
        let update = match kind {
            0 => {
                let rows = (0..height)
                    .map(|_| decode_row(&mut bytes, width, &links))
                    .collect::<Option<_>>()?;
                ViewportUpdate::Full(Grid {
                    size,
                    cursor,
                    rows,
                    presentation,
                })
            }
            1 => {
                let count = u16_from(&mut bytes)?;
                if count > height {
                    return None;
                }
                let mut rows = Vec::with_capacity(count.into());
                for _ in 0..count {
                    let index = u16_from(&mut bytes)?;
                    if index >= height || rows.last().is_some_and(|&(last, _)| last >= index) {
                        return None;
                    }
                    rows.push((index, decode_row(&mut bytes, width, &links)?));
                }
                ViewportUpdate::Delta(RowDelta {
                    size,
                    cursor,
                    rows,
                    presentation,
                })
            }
            _ => return None,
        };
        bytes.is_empty().then_some(Self {
            sequence,
            update,
            echo,
            login_url,
        })
    }
}

#[cfg(any(feature = "server", test))]
fn encode_presentation(presentation: GridPresentation, out: &mut Vec<u8>) {
    let shape = match presentation.cursor_shape {
        CursorShape::Block => 0,
        CursorShape::HollowBlock => 1,
        CursorShape::Bar => 2,
        CursorShape::Underline => 3,
    };
    let colors = [
        presentation.foreground,
        presentation.background,
        presentation.cursor_color,
    ];
    let mut flags = shape
        | (u8::from(presentation.cursor_blink) << 2)
        | (u8::from(presentation.bracketed_paste) << 3)
        | (u8::from(presentation.mouse_tracking) << 4);
    for (index, color) in colors.iter().enumerate() {
        flags |= u8::from(color.is_some()) << (5 + index);
    }
    out.push(flags);
    for color in colors.into_iter().flatten() {
        out.extend(color);
    }
}

fn decode_presentation(bytes: &mut &[u8]) -> Option<GridPresentation> {
    let flags = byte(bytes)?;
    Some(GridPresentation {
        cursor_shape: match flags & 3 {
            0 => CursorShape::Block,
            1 => CursorShape::HollowBlock,
            2 => CursorShape::Bar,
            _ => CursorShape::Underline,
        },
        cursor_blink: flags & 4 != 0,
        bracketed_paste: flags & 8 != 0,
        mouse_tracking: flags & 16 != 0,
        foreground: color(bytes, flags & 32 != 0)?,
        background: color(bytes, flags & 64 != 0)?,
        cursor_color: color(bytes, flags & 128 != 0)?,
    })
}

#[cfg(any(feature = "server", test))]
fn collect_links<'a>(
    row: &'a Row,
    links: &mut HashMap<&'a str, u16>,
    out: &mut Vec<u8>,
    start: usize,
) {
    for link in row
        .cells
        .iter()
        .filter_map(|cell| cell.hyperlink.as_deref())
    {
        if !(1..=MAX_LINK_BYTES).contains(&link.len())
            || out.len() - start + link.len() + 2 > LINK_TABLE_BUDGET
            || links.contains_key(link)
        {
            continue;
        }
        links.insert(link, links.len() as u16 + 1);
        out.extend((link.len() as u16).to_le_bytes());
        out.extend(link.as_bytes());
    }
}

#[cfg(any(feature = "server", test))]
fn encode_row(row: &Row, links: &HashMap<&str, u16>, out: &mut Vec<u8>) {
    let prompt = match row.prompt {
        PromptMark::None => 0,
        PromptMark::Prompt => 1,
        PromptMark::Continuation => 2,
    };
    out.push(u8::from(row.wrapped) | (prompt << 1));
    for cell in &row.cells {
        let width = match cell.width {
            CellWidth::Single => 0,
            CellWidth::Double => 1,
            CellWidth::Continuation => 2,
            CellWidth::WrapSpacer => 3,
        };
        let underline: u8 = match cell.underline {
            Underline::None => 0,
            Underline::Single => 1,
            Underline::Double => 2,
            Underline::Curly => 3,
            Underline::Dotted => 4,
            Underline::Dashed => 5,
        };
        let link = cell.hyperlink.as_deref().and_then(|uri| links.get(uri));
        let len = cell.text.floor_char_boundary(MAX_CELL_BYTES);
        let style = underline
            | (u8::from(cell.faint) << 3)
            | (u8::from(cell.blink) << 4)
            | (u8::from(cell.invisible) << 5)
            | (u8::from(cell.strikethrough) << 6)
            | (u8::from(cell.overline) << 7);
        let has_extra = style != 0 || cell.underline_color.is_some() || link.is_some();
        out.push(
            width
                | (u8::from(cell.bold) << 2)
                | (u8::from(cell.italic) << 3)
                | (u8::from(cell.inverse) << 4)
                | (u8::from(cell.foreground.is_some()) << 5)
                | (u8::from(cell.background.is_some()) << 6)
                | (u8::from(has_extra) << 7),
        );
        for rgb in [cell.foreground, cell.background].into_iter().flatten() {
            out.extend(rgb);
        }
        out.push(
            (len as u8)
                | (u8::from(cell.underline_color.is_some()) << 6)
                | (u8::from(link.is_some()) << 7),
        );
        out.extend(&cell.text.as_bytes()[..len]);
        if has_extra {
            out.push(style);
            if let Some(rgb) = cell.underline_color {
                out.extend(rgb);
            }
            if let Some(id) = link {
                out.extend(id.to_le_bytes());
            }
        }
    }
}

fn decode_row(bytes: &mut &[u8], width: u16, links: &[String]) -> Option<Row> {
    let flags = byte(bytes)?;
    let prompt = match flags >> 1 {
        0 => PromptMark::None,
        1 => PromptMark::Prompt,
        2 => PromptMark::Continuation,
        _ => return None,
    };
    let cells = (0..width)
        .map(|_| decode_cell(bytes, links))
        .collect::<Option<_>>()?;
    Some(Row {
        cells,
        wrapped: flags & 1 != 0,
        prompt,
    })
}

fn decode_cell(bytes: &mut &[u8], links: &[String]) -> Option<Cell> {
    let flags = byte(bytes)?;
    let width = match flags & 3 {
        0 => CellWidth::Single,
        1 => CellWidth::Double,
        2 => CellWidth::Continuation,
        _ => CellWidth::WrapSpacer,
    };
    let foreground = color(bytes, flags & 32 != 0)?;
    let background = color(bytes, flags & 64 != 0)?;
    let len_flags = byte(bytes)?;
    let len = usize::from(len_flags & 63);
    if len > MAX_CELL_BYTES || len_flags & 192 != 0 && flags & 128 == 0 {
        return None;
    }
    let text = string(bytes, len)?;
    let style = if flags & 128 != 0 { byte(bytes)? } else { 0 };
    let underline = match style & 7 {
        0 => Underline::None,
        1 => Underline::Single,
        2 => Underline::Double,
        3 => Underline::Curly,
        4 => Underline::Dotted,
        5 => Underline::Dashed,
        _ => return None,
    };
    let underline_color = color(bytes, len_flags & 64 != 0)?;
    let hyperlink = if len_flags & 128 != 0 {
        let index = usize::from(u16_from(bytes)?.checked_sub(1)?);
        Some(links.get(index)?.clone())
    } else {
        None
    };
    Some(Cell {
        text,
        width,
        foreground,
        background,
        bold: flags & 4 != 0,
        italic: flags & 8 != 0,
        inverse: flags & 16 != 0,
        faint: style & 8 != 0,
        blink: style & 16 != 0,
        invisible: style & 32 != 0,
        strikethrough: style & 64 != 0,
        overline: style & 128 != 0,
        underline,
        underline_color,
        hyperlink,
    })
}

fn color(bytes: &mut &[u8], present: bool) -> Option<Option<[u8; 3]>> {
    if present {
        Some(Some(take::<3>(bytes)?))
    } else {
        Some(None)
    }
}

fn byte(bytes: &mut &[u8]) -> Option<u8> {
    Some(take::<1>(bytes)?[0])
}

fn u16_from(bytes: &mut &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes(take::<2>(bytes)?))
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = bytes.split_first_chunk::<N>()?;
    *bytes = rest;
    Some(*head)
}

fn string(bytes: &mut &[u8], len: usize) -> Option<String> {
    let (head, rest) = bytes.split_at_checked(len)?;
    *bytes = rest;
    Some(std::str::from_utf8(head).ok()?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_protocol::{MIN_COLS, MIN_ROWS};

    fn grid(height: u16, width: u16, cell: Cell) -> Grid {
        Grid {
            size: (height, width),
            cursor: Some((height - 1, width - 1)),
            rows: vec![
                Row {
                    cells: vec![cell; width.into()],
                    wrapped: false,
                    prompt: PromptMark::None,
                };
                height.into()
            ],
            presentation: GridPresentation::default(),
        }
    }

    #[test]
    fn viewport_preserves_styles_graphemes_widths_wrap_and_metadata() {
        let mut grid = grid(MIN_ROWS, MIN_COLS, Cell::default());
        grid.rows[0].cells[0] = Cell {
            text: "界".into(),
            width: CellWidth::Double,
            foreground: Some([12, 34, 56]),
            background: Some([78, 90, 12]),
            bold: true,
            italic: true,
            inverse: true,
            underline: Underline::Curly,
            hyperlink: Some("https://example.org".into()),
            faint: true,
            underline_color: Some([40, 50, 60]),
            ..Default::default()
        };
        grid.rows[0].cells[1].width = CellWidth::Continuation;
        grid.rows[0].cells[2].text = "e\u{301}".into();
        grid.rows[0].cells[3].text = format!("b{}", "\u{301}".repeat(MAX_CELL_BYTES));
        grid.rows[0].cells[usize::from(MIN_COLS) - 1].width = CellWidth::WrapSpacer;
        grid.rows[0].wrapped = true;
        let line = "https://accounts.google.com/o/oauth2/auth?client_id=x";
        let frame = WireViewport {
            sequence: 1,
            update: ViewportUpdate::Full(grid.clone()),
            echo: Some(false),
            login_url: Some(line.into()),
        };
        let wire = frame.encode();
        let decoded = WireViewport::decode(&wire).unwrap();
        assert_eq!(decoded.sequence, 1);
        assert_eq!(decoded.echo, Some(false));
        assert_eq!(
            decoded
                .login_url
                .as_deref()
                .and_then(crate::terminal_protocol::antigravity_login_url),
            Some(line)
        );
        grid.rows[0].cells[3].text = format!("b{}", "\u{301}".repeat(15));
        assert_eq!(decoded.update, ViewportUpdate::Full(grid));
        for cut in 0..wire.len() {
            assert!(WireViewport::decode(&wire[..cut]).is_none());
        }
        let mut trailing = wire;
        trailing.push(0);
        assert!(WireViewport::decode(&trailing).is_none());
    }

    #[test]
    fn bounded_binary_frames_cover_the_full_remote_size_and_dirty_rows() {
        let mut maximal = grid(
            MAX_ROWS,
            MAX_COLS,
            Cell {
                text: "\0".repeat(MAX_CELL_BYTES),
                width: CellWidth::Double,
                foreground: Some([255; 3]),
                background: Some([255; 3]),
                bold: true,
                italic: true,
                inverse: true,
                ..Default::default()
            },
        );
        maximal.rows.iter_mut().for_each(|row| row.wrapped = true);
        for update in [
            ViewportUpdate::Full(maximal.clone()),
            ViewportUpdate::Delta(RowDelta {
                size: maximal.size,
                cursor: maximal.cursor,
                presentation: maximal.presentation,
                rows: maximal
                    .rows
                    .into_iter()
                    .enumerate()
                    .map(|(y, row)| (y as u16, row))
                    .collect(),
            }),
        ] {
            let frame = WireViewport {
                sequence: u64::MAX,
                update,
                echo: Some(true),
                login_url: Some("\0".repeat(MAX_LOGIN_LINE_BYTES)),
            };
            let wire = frame.encode();
            assert!(
                wire.len() <= MAX_OUTPUT_BYTES,
                "{} maximal bytes",
                wire.len()
            );
            assert_eq!(WireViewport::decode(&wire).unwrap().update, frame.update);
        }
        let empty = grid(24, 80, Cell::default());
        let frame = WireViewport {
            sequence: 1,
            update: ViewportUpdate::Full(empty.clone()),
            echo: None,
            login_url: None,
        };
        assert!(frame.encode().len() < 4 * 1024);
        let frame = WireViewport {
            sequence: 2,
            update: ViewportUpdate::Delta(RowDelta {
                size: empty.size,
                cursor: empty.cursor,
                presentation: empty.presentation,
                rows: vec![(2, empty.rows[2].clone())],
            }),
            echo: None,
            login_url: None,
        };
        assert!(frame.encode().len() < 200);
        assert_eq!(
            WireViewport::decode(&frame.encode()).unwrap().update,
            frame.update
        );
    }

    #[test]
    fn viewport_decode_rejects_invalid_bounds_and_duplicate_rows() {
        let grid = grid(MIN_ROWS, MIN_COLS, Cell::default());
        let frame = |size, cursor, rows| WireViewport {
            sequence: 1,
            update: ViewportUpdate::Delta(RowDelta {
                size,
                cursor,
                rows,
                presentation: GridPresentation::default(),
            }),
            echo: None,
            login_url: None,
        };
        for frame in [
            frame((MAX_ROWS + 1, MIN_COLS), None, vec![]),
            frame(grid.size, Some((MIN_ROWS, 0)), vec![]),
            frame(grid.size, None, vec![(MIN_ROWS, grid.rows[0].clone())]),
            frame(grid.size, None, vec![(1, grid.rows[0].clone()); 2]),
        ] {
            assert!(WireViewport::decode(&frame.encode()).is_none());
        }
    }
}
