mod effects;
mod ffi;
mod history;
mod key;
mod mouse;
mod presentation;

pub use effects::{
    ClipboardReadAuthorizer, ClipboardReadDecision, ClipboardWriter, EffectHandler, TerminalHooks,
};
pub use key::KeyEvent;
pub use mouse::{
    MouseAction, MouseButton, MouseEvent, MouseModifiers, MousePosition, ScrollOutcome,
};
pub use presentation::{Rgb, TerminalTheme};

use crate::{Cell, CellWidth, CursorShape, Grid, PromptMark, Row, Size, Underline};
use ffi::*;
use ox_terminal_grid::{RowDelta, ViewportUpdate};
use std::{
    ffi::{c_int, c_void},
    io,
    ptr::{NonNull, from_mut, from_ref, null, null_mut},
    slice,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InputModes {
    pub application_cursor: bool,
    pub bracketed_paste: bool,
}

impl InputModes {
    pub fn encode_paste(self, text: &str) -> Vec<u8> {
        let mut paste = Paste::new(self);
        paste.chunk(text, true, true)
    }
}

/// The bracket mode is sampled when the first chunk arrives and held until
/// the closing marker. Carry CR across chunks to normalize split CRLF pairs.
pub struct Paste {
    bracketed: bool,
    previous_cr: bool,
}

impl Paste {
    pub fn new(modes: InputModes) -> Self {
        Self {
            bracketed: modes.bracketed_paste,
            previous_cr: false,
        }
    }

    pub fn chunk(&mut self, text: &str, first: bool, last: bool) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(text.len() + 12);
        let clean = text.bytes().filter(|&byte| byte != 0x1b);
        if self.bracketed {
            if first {
                bytes.extend(b"\x1b[200~");
            }
            bytes.extend(clean);
            if last {
                bytes.extend(self.end());
            }
        } else {
            for byte in clean {
                match byte {
                    b'\n' if self.previous_cr => {}
                    b'\n' => bytes.push(b'\r'),
                    byte => bytes.push(byte),
                }
                self.previous_cr = byte == b'\r';
            }
        }
        bytes
    }

    pub fn end(&self) -> &'static [u8] {
        if self.bracketed { b"\x1b[201~" } else { b"" }
    }
}

pub(crate) struct Engine {
    terminal: Handle,
    encoder: key::Encoder,
    render: Handle,
    rows: Handle,
    cells: Handle,
    effects: NonNull<Effects>,
    history_match: Option<history::SearchCursor>,
    mouse: Option<mouse::MouseInput>,
    viewport_reset: bool,
    scratch: Vec<u8>,
}

struct Effects {
    replies: Vec<u8>,
    suppress_pty_reply: bool,
    hooks: TerminalHooks,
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
            drop(Box::from_raw(self.effects.as_ptr()));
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
        // SAFETY: Ghostty calls with the registered state and a readable reply buffer.
        let effects = unsafe { &mut *userdata.cast::<Effects>() };
        let bytes = unsafe { slice::from_raw_parts(data, len) };
        if !effects.suppress_pty_reply || !bytes.starts_with(b"\x1b]52;") {
            effects.replies.extend_from_slice(bytes);
        }
    }
}

unsafe extern "C" fn report_size(
    _: Handle,
    userdata: *mut c_void,
    output: *mut SizeReport,
) -> bool {
    // SAFETY: Ghostty calls with the registered state and storage for the report.
    let (rows, cols) = unsafe { (*userdata.cast::<Effects>()).size };
    unsafe {
        output.write(SizeReport {
            rows,
            cols,
            cell_width: 0,
            cell_height: 0,
        });
    }
    true
}

impl Engine {
    pub(crate) fn new(size: Size) -> io::Result<Self> {
        let (rows, cols) = size;
        let mut engine = Self {
            viewport_reset: true,
            terminal: null_mut(),
            encoder: key::Encoder::new()?,
            render: null_mut(),
            rows: null_mut(),
            cells: null_mut(),
            history_match: None,
            mouse: None,
            scratch: vec![0; 32],
            effects: NonNull::from(Box::leak(Box::new(Effects {
                replies: Vec::new(),
                suppress_pty_reply: false,
                hooks: TerminalHooks::default(),
                size,
            }))),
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
                    engine.effects.as_ptr().cast(),
                ),
            )?;
            checked(
                "reply callback",
                ghostty_terminal_set(engine.terminal, OPT_WRITE_PTY, write_pty as *const c_void),
            )?;
            checked(
                "size callback",
                ghostty_terminal_set(engine.terminal, OPT_SIZE, report_size as *const c_void),
            )?;
            checked(
                "scrollback limit",
                ghostty_terminal_set(
                    engine.terminal,
                    OPT_SCROLLBACK_MAX_BYTES,
                    // 10 MiB holds ~100k+ lines of scrollback while keeping
                    // multi-terminal desktop memory bounded.
                    from_ref(&10_000_000_usize).cast(),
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
        engine.install_effect_callbacks()?;
        Ok(engine)
    }

    pub(crate) fn size(&self) -> Size {
        // SAFETY: Callbacks run synchronously while Engine is exclusively borrowed.
        unsafe { self.effects.as_ref().size }
    }

    pub(crate) fn resize(&mut self, (rows, cols): Size) -> io::Result<()> {
        // OX measures sizes in cells. Pixel dimensions are unavailable.
        let old_size = self.size();
        unsafe { self.effects.as_mut().size = (rows, cols) };
        let result = checked("resize", unsafe {
            ghostty_terminal_resize(self.terminal, cols, rows, 0, 0)
        });
        if result.is_err() {
            unsafe { self.effects.as_mut().size = old_size };
        }
        self.viewport_reset |= result.is_ok() && old_size != (rows, cols);
        result
    }

    pub(crate) fn process(&mut self, bytes: &[u8]) {
        unsafe { ghostty_terminal_vt_write(self.terminal, bytes.as_ptr(), bytes.len()) };
    }

    pub(crate) fn drain_replies(&mut self) -> std::vec::Drain<'_, u8> {
        // SAFETY: No Ghostty call runs while this mutable borrow is alive.
        unsafe { self.effects.as_mut() }.replies.drain(..)
    }

    pub(crate) fn input_modes(&self) -> InputModes {
        InputModes {
            application_cursor: self.mode(MODE_CURSOR_KEYS),
            bracketed_paste: self.mode(MODE_BRACKETED_PASTE),
        }
    }

    /// Whether the program is between the start and end of one redraw.
    pub(crate) fn synchronized_output(&self) -> bool {
        self.mode(MODE_SYNCHRONIZED_OUTPUT)
    }

    /// Where the cursor stood when the viewport was last read, also when the
    /// program hides it. `None` when it is outside the viewport.
    pub(crate) fn cursor_position(&self) -> io::Result<Option<(u16, u16)>> {
        // SAFETY: Each key is read with its C API output type.
        unsafe {
            if !read(
                ghostty_render_state_get,
                self.render,
                RENDER_CURSOR_IN_VIEWPORT,
            )? {
                return Ok(None);
            }
            Ok(Some((
                read(ghostty_render_state_get, self.render, RENDER_CURSOR_Y)?,
                read(ghostty_render_state_get, self.render, RENDER_CURSOR_X)?,
            )))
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
        // A snapshot reader (for example session handoff) must leave dirty rows
        // available to the owner of the incremental stream.
        let ViewportUpdate::Full(grid) = self.read_viewport(true)? else {
            unreachable!()
        };
        Ok(grid)
    }

    pub(crate) fn viewport_update(&mut self, full: bool) -> io::Result<ViewportUpdate> {
        let update = self.read_viewport(full || self.viewport_reset)?;
        checked("render clean", unsafe {
            ghostty_render_state_clean(self.render)
        })?;
        self.viewport_reset = false;
        Ok(update)
    }

    fn read_viewport(&mut self, full: bool) -> io::Result<ViewportUpdate> {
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
            let mut palette: Option<[Rgb; 256]> = None;
            let mut rows = if full {
                Vec::with_capacity(usize::from(height))
            } else {
                Vec::new()
            };
            let mut dirty = Vec::new();
            let mut scratch = std::mem::take(&mut self.scratch);
            if scratch.len() < 32 {
                scratch.resize(32, 0);
            }
            let mut y = 0;
            let read_result: io::Result<()> = (|| {
                while if full {
                    ghostty_render_state_row_iterator_next(self.rows)
                } else {
                    ghostty_render_state_row_iterator_next_dirty(self.rows, &mut y)
                } {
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
                    let mut prompt = 0;
                    checked(
                        "row prompt",
                        ghostty_row_get(raw, ROW_PROMPT, from_mut(&mut prompt).cast()),
                    )?;
                    let prompt = match prompt {
                        1 => PromptMark::Prompt,
                        2 => PromptMark::Continuation,
                        _ => PromptMark::None,
                    };
                    let mut cells = Vec::with_capacity(usize::from(width));
                    while ghostty_render_state_row_cells_next(self.cells) {
                        cells.push(self.cell(
                            &mut scratch,
                            &mut palette,
                            if full { rows.len() as u16 } else { y },
                            cells.len() as u16,
                        )?);
                    }
                    let row = Row {
                        cells,
                        wrapped,
                        prompt,
                    };
                    if full {
                        rows.push(row);
                    } else {
                        dirty.push((y, row));
                    }
                }
                Ok(())
            })();
            if scratch.capacity() > 256 {
                scratch.truncate(32);
                scratch.shrink_to(32);
            }
            self.scratch = scratch;
            read_result?;
            let size = (height, width);
            let presentation = ox_terminal_grid::GridPresentation {
                cursor_shape: match read::<c_int>(
                    ghostty_render_state_get,
                    self.render,
                    RENDER_CURSOR_STYLE,
                )? {
                    0 => CursorShape::Bar,
                    2 => CursorShape::Underline,
                    3 => CursorShape::HollowBlock,
                    _ => CursorShape::Block,
                },
                cursor_blink: read(ghostty_render_state_get, self.render, RENDER_CURSOR_BLINK)?,
                foreground: self.terminal_color(DATA_FG)?,
                background: self.terminal_color(DATA_BG)?,
                cursor_color: self.terminal_color(DATA_CURSOR_COLOR)?,
                bracketed_paste: self.mode(MODE_BRACKETED_PASTE),
                mouse_tracking: read(ghostty_terminal_get, self.terminal, DATA_MOUSE_TRACKING)?,
            };
            Ok(if full {
                ViewportUpdate::Full(Grid {
                    size,
                    cursor,
                    rows,
                    presentation,
                })
            } else {
                ViewportUpdate::Delta(RowDelta {
                    size,
                    cursor,
                    rows: dirty,
                    presentation,
                })
            })
        }
    }

    // Called only with the cell iterator positioned on a cell in the current render state.
    unsafe fn cell(
        &self,
        scratch: &mut Vec<u8>,
        palette: &mut Option<[Rgb; 256]>,
        row: u16,
        column: u16,
    ) -> io::Result<Cell> {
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
        let mut has_hyperlink = false;
        checked("cell hyperlink flag", unsafe {
            ghostty_cell_get(raw, CELL_HAS_HYPERLINK, from_mut(&mut has_hyperlink).cast())
        })?;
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
            faint: style.flags & (1 << 2) != 0,
            blink: style.flags & (1 << 3) != 0,
            invisible: style.flags & (1 << 5) != 0,
            strikethrough: style.flags & (1 << 6) != 0,
            overline: style.flags & (1 << 7) != 0,
            underline: match (style.flags >> 8) & 7 {
                1 => Underline::Single,
                2 => Underline::Double,
                3 => Underline::Curly,
                4 => Underline::Dotted,
                5 => Underline::Dashed,
                _ => Underline::None,
            },
            underline_color: match style.underline {
                [1, index, _, _] => {
                    let colors = match palette {
                        Some(colors) => colors,
                        None => palette.insert(self.palette()?),
                    };
                    Some(colors[usize::from(index)])
                }
                [2, r, g, b] => Some([r, g, b]),
                _ => None,
            },
            hyperlink: if has_hyperlink {
                self.hyperlink_at(row, column)?
            } else {
                None
            },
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

#[cfg(test)]
mod tests;
