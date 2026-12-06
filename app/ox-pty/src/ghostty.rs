mod ffi;

use crate::Size;
use ffi::*;
use std::{
    ffi::{c_int, c_void},
    io,
    ptr::{NonNull, from_mut, from_ref, null, null_mut},
    slice,
};

/// An owned viewport. It remains valid as the terminal writes, resizes or scrolls.
#[derive(Debug)]
pub struct Grid {
    pub size: Size,
    pub cursor: Option<(u16, u16)>,
    pub rows: Vec<Row>,
}

#[derive(Debug)]
pub struct Row {
    pub cells: Vec<Cell>,
    pub wrapped: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellWidth {
    Single,
    Double,
    Continuation,
    WrapSpacer,
}

#[derive(Debug)]
pub struct Cell {
    pub text: String,
    pub width: CellWidth,
    pub foreground: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
    pub bold: bool,
    pub italic: bool,
    pub inverse: bool,
}

impl Grid {
    /// Plain viewport text for the current remote terminal frame.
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InputModes {
    pub application_cursor: bool,
    pub bracketed_paste: bool,
}

impl InputModes {
    pub fn encode_paste(self, text: &str) -> Vec<u8> {
        let clean = text.replace('\x1b', "");
        if self.bracketed_paste {
            format!("\x1b[200~{clean}\x1b[201~").into_bytes()
        } else {
            clean.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
        }
    }
}

pub(crate) struct Engine {
    terminal: Handle,
    render: Handle,
    rows: Handle,
    cells: Handle,
    replies: NonNull<Vec<u8>>,
    size: Size,
}

// SAFETY: The handles and callback state are exclusively owned. Ghostty runs
// callbacks synchronously and OX serializes all access through the screen mutex.
// The allocation passed as userdata stays fixed when Engine moves.
unsafe impl Send for Engine {}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: These are owned handles or null during partial initialization.
        unsafe {
            ghostty_render_state_row_cells_free(self.cells);
            ghostty_render_state_row_iterator_free(self.rows);
            ghostty_render_state_free(self.render);
            ghostty_terminal_free(self.terminal);
            drop(Box::from_raw(self.replies.as_ptr()));
        }
    }
}

fn checked(operation: &str, result: ResultCode) -> io::Result<()> {
    if result == SUCCESS {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Ghostty {operation} failed ({result})"
        )))
    }
}

/// Read a key with its C API output type. The caller must pair the key and type.
unsafe fn read<T: Default>(
    get: unsafe extern "C" fn(Handle, c_int, *mut c_void) -> ResultCode,
    handle: Handle,
    key: c_int,
) -> io::Result<T> {
    let mut out = T::default();
    checked("read", unsafe {
        get(handle, key, from_mut(&mut out).cast())
    })?;
    Ok(out)
}

unsafe extern "C" fn write_pty(_: Handle, userdata: *mut c_void, data: *const u8, len: usize) {
    if len != 0 {
        // SAFETY: Ghostty calls with the registered Vec and a readable reply buffer.
        unsafe { &mut *userdata.cast::<Vec<u8>>() }
            .extend_from_slice(unsafe { slice::from_raw_parts(data, len) });
    }
}

impl Engine {
    pub(crate) fn new(size: Size) -> io::Result<Self> {
        let (rows, cols) = size;
        let mut engine = Self {
            terminal: null_mut(),
            render: null_mut(),
            rows: null_mut(),
            cells: null_mut(),
            replies: NonNull::new(Box::into_raw(Box::new(Vec::new()))).unwrap(),
            size,
        };
        // SAFETY: Out pointers are initialized to null for cleanup on failure.
        // Options take a direct pointer for callbacks/userdata and copy scalar settings.
        unsafe {
            checked(
                "terminal creation",
                ghostty_terminal_new(null(), &mut engine.terminal, cols, rows),
            )?;
            checked(
                "reply state",
                ghostty_terminal_set(
                    engine.terminal,
                    OPT_USERDATA,
                    engine.replies.as_ptr().cast(),
                ),
            )?;
            checked(
                "reply callback",
                ghostty_terminal_set(engine.terminal, OPT_WRITE_PTY, write_pty as *const c_void),
            )?;
            checked(
                "scrollback limit",
                ghostty_terminal_set(
                    engine.terminal,
                    OPT_SCROLLBACK_MAX_LINES,
                    from_ref(&300_usize).cast(),
                ),
            )?;
            checked(
                "render state creation",
                ghostty_render_state_new(null(), &mut engine.render),
            )?;
            checked(
                "row iterator creation",
                ghostty_render_state_row_iterator_new(null(), &mut engine.rows),
            )?;
            checked(
                "cell iterator creation",
                ghostty_render_state_row_cells_new(null(), &mut engine.cells),
            )?;
        }
        Ok(engine)
    }

    pub(crate) fn size(&self) -> Size {
        self.size
    }

    pub(crate) fn resize(&mut self, (rows, cols): Size) -> io::Result<()> {
        // OX measures sizes in cells. Pixel dimensions are unavailable.
        checked("resize", unsafe {
            ghostty_terminal_resize(self.terminal, cols, rows, 0, 0)
        })?;
        self.size = (rows, cols);
        Ok(())
    }

    pub(crate) fn process(&mut self, bytes: &[u8]) {
        unsafe { ghostty_terminal_vt_write(self.terminal, bytes.as_ptr(), bytes.len()) };
    }

    pub(crate) fn drain_replies(&mut self) -> std::vec::Drain<'_, u8> {
        // SAFETY: No Ghostty call runs while this mutable borrow is alive.
        unsafe { self.replies.as_mut() }.drain(..)
    }

    pub(crate) fn input_modes(&self) -> InputModes {
        InputModes {
            application_cursor: self.mode(MODE_CURSOR_KEYS),
            bracketed_paste: self.mode(MODE_BRACKETED_PASTE),
        }
    }

    fn mode(&self, mode: u16) -> bool {
        let mut config = Mode { mode, value: false };
        let result =
            unsafe { ghostty_terminal_get(self.terminal, DATA_MODE, from_mut(&mut config).cast()) };
        result == SUCCESS && config.value
    }

    pub(crate) fn scroll(&mut self, delta: Option<isize>) -> io::Result<()> {
        let mut value = ScrollValue { padding: [0; 2] };
        let tag = if let Some(delta) = delta {
            value.delta = delta;
            SCROLL_DELTA
        } else {
            SCROLL_BOTTOM
        };
        checked("scroll", unsafe {
            ghostty_terminal_scroll_viewport(self.terminal, Scroll { tag, value })
        })
    }

    pub(crate) fn grid(&mut self) -> io::Result<Grid> {
        // SAFETY: Ghostty owns the iterator views until the next render update.
        // All row and cell data is copied within this call, without modifying the terminal.
        unsafe {
            checked(
                "render update",
                ghostty_render_state_update(self.render, self.terminal),
            )?;
            let visible: bool = read(ghostty_render_state_get, self.render, RENDER_CURSOR_VISIBLE)?;
            let in_viewport: bool = read(
                ghostty_render_state_get,
                self.render,
                RENDER_CURSOR_IN_VIEWPORT,
            )?;
            let cursor = if visible && in_viewport {
                Some((
                    read(ghostty_render_state_get, self.render, RENDER_CURSOR_Y)?,
                    read(ghostty_render_state_get, self.render, RENDER_CURSOR_X)?,
                ))
            } else {
                None
            };
            checked(
                "row iterator",
                ghostty_render_state_get(
                    self.render,
                    RENDER_ROW_ITERATOR,
                    from_mut(&mut self.rows).cast(),
                ),
            )?;
            let height = read(ghostty_render_state_get, self.render, RENDER_ROWS)?;
            let width = read(ghostty_render_state_get, self.render, RENDER_COLS)?;
            let mut rows = Vec::with_capacity(usize::from(height));
            let mut scratch = vec![0; 32];
            while ghostty_render_state_row_iterator_next(self.rows) {
                let raw = read(ghostty_render_state_row_get, self.rows, ROW_RAW)?;
                let mut wrapped = false;
                checked(
                    "row wrap",
                    ghostty_row_get(raw, ROW_WRAP, from_mut(&mut wrapped).cast()),
                )?;
                checked(
                    "cell iterator",
                    ghostty_render_state_row_get(
                        self.rows,
                        ROW_CELLS,
                        from_mut(&mut self.cells).cast(),
                    ),
                )?;
                let mut cells = Vec::with_capacity(usize::from(width));
                while ghostty_render_state_row_cells_next(self.cells) {
                    cells.push(self.cell(&mut scratch)?);
                }
                rows.push(Row { cells, wrapped });
            }
            Ok(Grid {
                size: (height, width),
                cursor,
                rows,
            })
        }
    }

    // Called only with the cell iterator positioned on a cell in the current render state.
    unsafe fn cell(&self, scratch: &mut Vec<u8>) -> io::Result<Cell> {
        let get = ghostty_render_state_row_cells_get;
        let raw = unsafe { read(get, self.cells, CELLS_RAW)? };
        let style: Style = unsafe { read(get, self.cells, CELLS_STYLE)? };
        let mut wide: c_int = 0;
        checked("cell width", unsafe {
            ghostty_cell_get(raw, CELL_WIDE, from_mut(&mut wide).cast())
        })?;
        let mut buffer = Buffer {
            ptr: scratch.as_mut_ptr(),
            cap: scratch.len(),
            len: 0,
        };
        let mut result = unsafe {
            get(
                self.cells,
                CELLS_GRAPHEMES_UTF8,
                from_mut(&mut buffer).cast(),
            )
        };
        if result == OUT_OF_SPACE {
            scratch.resize(buffer.len, 0);
            buffer.ptr = scratch.as_mut_ptr();
            buffer.cap = scratch.len();
            result = unsafe {
                get(
                    self.cells,
                    CELLS_GRAPHEMES_UTF8,
                    from_mut(&mut buffer).cast(),
                )
            };
        }
        checked("cell text", result)?;
        let text = std::str::from_utf8(&scratch[..buffer.len])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            .to_owned();
        Ok(Cell {
            text,
            width: match wide {
                WIDE_LEAD => CellWidth::Double,
                WIDE_TAIL => CellWidth::Continuation,
                WIDE_HEAD => CellWidth::WrapSpacer,
                _ => CellWidth::Single,
            },
            foreground: self.color(CELLS_FG_COLOR)?,
            background: self.color(CELLS_BG_COLOR)?,
            bold: style.flags & (1 << 0) != 0,
            italic: style.flags & (1 << 1) != 0,
            inverse: style.flags & (1 << 4) != 0,
        })
    }

    fn color(&self, key: c_int) -> io::Result<Option<[u8; 3]>> {
        let mut rgb = [0_u8; 3];
        // Only called for the foreground and background keys with a GhosttyColorRgb buffer.
        let result = unsafe {
            ghostty_render_state_row_cells_get(self.cells, key, from_mut(&mut rgb).cast())
        };
        if result == NO_VALUE {
            return Ok(None);
        }
        checked("cell color", result)?;
        Ok(Some(rgb))
    }
}
