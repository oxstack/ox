// The subset of the libghostty-vt 1.0.2 C headers used by the PTY engine.
use std::ffi::{c_int, c_void};

pub(super) type Handle = *mut c_void;
pub(super) type ResultCode = c_int;

pub(super) const SUCCESS: ResultCode = 0;
pub(super) const OUT_OF_SPACE: ResultCode = -3;
pub(super) const NO_VALUE: ResultCode = -4;

pub(super) const OPT_USERDATA: c_int = 1;
pub(super) const OPT_WRITE_PTY: c_int = 2;
pub(super) const OPT_SCROLLBACK_MAX_LINES: c_int = 29;
pub(super) const DATA_MODE: c_int = 37;
pub(super) const MODE_CURSOR_KEYS: u16 = 1;
pub(super) const MODE_BRACKETED_PASTE: u16 = 2004;

pub(super) const SCROLL_BOTTOM: c_int = 1;
pub(super) const SCROLL_DELTA: c_int = 2;

pub(super) const RENDER_COLS: c_int = 1;
pub(super) const RENDER_ROWS: c_int = 2;
pub(super) const RENDER_ROW_ITERATOR: c_int = 4;
pub(super) const RENDER_CURSOR_VISIBLE: c_int = 11;
pub(super) const RENDER_CURSOR_IN_VIEWPORT: c_int = 14;
pub(super) const RENDER_CURSOR_X: c_int = 15;
pub(super) const RENDER_CURSOR_Y: c_int = 16;
pub(super) const ROW_RAW: c_int = 2;
pub(super) const ROW_CELLS: c_int = 3;
pub(super) const ROW_WRAP: c_int = 1;
pub(super) const CELLS_RAW: c_int = 1;
pub(super) const CELLS_STYLE: c_int = 2;
pub(super) const CELLS_BG_COLOR: c_int = 5;
pub(super) const CELLS_FG_COLOR: c_int = 6;
pub(super) const CELLS_GRAPHEMES_UTF8: c_int = 9;
pub(super) const CELL_WIDE: c_int = 3;
pub(super) const WIDE_LEAD: c_int = 1;
pub(super) const WIDE_TAIL: c_int = 2;
pub(super) const WIDE_HEAD: c_int = 3;

#[repr(C)]
pub(super) struct Mode {
    pub mode: u16,
    pub value: bool,
}

#[repr(C)]
pub(super) union ScrollValue {
    pub delta: isize,
    pub padding: [u64; 2],
}

#[repr(C)]
pub(super) struct Scroll {
    pub tag: c_int,
    pub value: ScrollValue,
}

#[repr(C)]
pub(super) struct Buffer {
    pub ptr: *mut u8,
    pub cap: usize,
    pub len: usize,
}

#[derive(Default)]
#[repr(C)]
pub(super) struct Style {
    pub foreground: [u8; 4],
    pub background: [u8; 4],
    pub underline: [u8; 4],
    pub flags: u16,
    pub reserved: u16,
}

unsafe extern "C" {
    pub(super) fn ghostty_terminal_new(
        allocator: *const c_void,
        out: *mut Handle,
        cols: u16,
        rows: u16,
    ) -> ResultCode;
    pub(super) fn ghostty_terminal_free(terminal: Handle);
    pub(super) fn ghostty_terminal_resize(
        terminal: Handle,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> ResultCode;
    pub(super) fn ghostty_terminal_set(
        terminal: Handle,
        option: c_int,
        value: *const c_void,
    ) -> ResultCode;
    pub(super) fn ghostty_terminal_get(
        terminal: Handle,
        kind: c_int,
        out: *mut c_void,
    ) -> ResultCode;
    pub(super) fn ghostty_terminal_vt_write(terminal: Handle, data: *const u8, len: usize);
    pub(super) fn ghostty_terminal_scroll_viewport(terminal: Handle, scroll: Scroll) -> ResultCode;

    pub(super) fn ghostty_render_state_new(
        allocator: *const c_void,
        out: *mut Handle,
    ) -> ResultCode;
    pub(super) fn ghostty_render_state_free(state: Handle);
    pub(super) fn ghostty_render_state_update(state: Handle, terminal: Handle) -> ResultCode;
    pub(super) fn ghostty_render_state_get(
        state: Handle,
        kind: c_int,
        out: *mut c_void,
    ) -> ResultCode;
    pub(super) fn ghostty_render_state_row_iterator_new(
        allocator: *const c_void,
        out: *mut Handle,
    ) -> ResultCode;
    pub(super) fn ghostty_render_state_row_iterator_free(rows: Handle);
    pub(super) fn ghostty_render_state_row_iterator_next(rows: Handle) -> bool;
    pub(super) fn ghostty_render_state_row_get(
        rows: Handle,
        kind: c_int,
        out: *mut c_void,
    ) -> ResultCode;
    pub(super) fn ghostty_render_state_row_cells_new(
        allocator: *const c_void,
        out: *mut Handle,
    ) -> ResultCode;
    pub(super) fn ghostty_render_state_row_cells_free(cells: Handle);
    pub(super) fn ghostty_render_state_row_cells_next(cells: Handle) -> bool;
    pub(super) fn ghostty_render_state_row_cells_get(
        cells: Handle,
        kind: c_int,
        out: *mut c_void,
    ) -> ResultCode;
    pub(super) fn ghostty_cell_get(cell: u64, kind: c_int, out: *mut c_void) -> ResultCode;
    pub(super) fn ghostty_row_get(row: u64, kind: c_int, out: *mut c_void) -> ResultCode;
}
