// The subset of the libghostty-vt 1.0.2 C headers used by the PTY engine.
use std::ffi::{c_int, c_void};

pub(super) type Handle = *mut c_void;
pub(super) type ResultCode = c_int;

pub(super) const SUCCESS: ResultCode = 0;
pub(super) const OUT_OF_SPACE: ResultCode = -3;
pub(super) const NO_VALUE: ResultCode = -4;

pub(super) const OPT_USERDATA: c_int = 1;
pub(super) const OPT_WRITE_PTY: c_int = 2;
pub(super) const OPT_SIZE: c_int = 7;
pub(super) const OPT_SCROLLBACK_MAX_BYTES: c_int = 28;
pub(super) const DATA_MODE: c_int = 37;
pub(super) const MODE_CURSOR_KEYS: u16 = 1;
pub(super) const MODE_BRACKETED_PASTE: u16 = 2004;
pub(super) const MODE_SYNCHRONIZED_OUTPUT: u16 = 2026;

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
pub(super) struct SizeReport {
    pub rows: u16,
    pub cols: u16,
    pub cell_width: u32,
    pub cell_height: u32,
}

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
    pub(super) fn ghostty_render_state_clean(state: Handle) -> ResultCode;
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
    pub(super) fn ghostty_render_state_row_iterator_next_dirty(rows: Handle, y: *mut u16) -> bool;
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

// key/event.h and key/encoder.h.
pub(super) const KEY_UNIDENTIFIED: c_int = 0;
pub(super) const KEY_BACKSPACE: c_int = 53;
pub(super) const KEY_ENTER: c_int = 58;
pub(super) const KEY_SPACE: c_int = 63;
pub(super) const KEY_TAB: c_int = 64;
pub(super) const KEY_DELETE: c_int = 68;
pub(super) const KEY_END: c_int = 69;
pub(super) const KEY_HOME: c_int = 71;
pub(super) const KEY_INSERT: c_int = 72;
pub(super) const KEY_PAGE_DOWN: c_int = 73;
pub(super) const KEY_PAGE_UP: c_int = 74;
pub(super) const KEY_ARROW_DOWN: c_int = 75;
pub(super) const KEY_ARROW_LEFT: c_int = 76;
pub(super) const KEY_ARROW_RIGHT: c_int = 77;
pub(super) const KEY_ARROW_UP: c_int = 78;
pub(super) const KEY_ESCAPE: c_int = 120;
pub(super) const KEY_F1: c_int = 121;
pub(super) const KEY_PRESS: c_int = 1;
pub(super) const KEY_REPEAT: c_int = 2;
pub(super) const MOD_SHIFT: u16 = 1 << 0;
pub(super) const MOD_CTRL: u16 = 1 << 1;
pub(super) const MOD_ALT: u16 = 1 << 2;
pub(super) const MOD_SUPER: u16 = 1 << 3;
pub(super) const KEY_OPT_MACOS_OPTION_AS_ALT: c_int = 7;
pub(super) const OPTION_AS_ALT_TRUE: c_int = 1;

#[repr(C)]
pub(super) struct Utf8 {
    pub ptr: *const u8,
    pub len: usize,
}

unsafe extern "C" {
    pub(super) fn ghostty_key_encoder_new(allocator: *const c_void, out: *mut Handle)
    -> ResultCode;
    pub(super) fn ghostty_key_encoder_free(encoder: Handle);
    pub(super) fn ghostty_key_encoder_set_from_terminal(
        encoder: Handle,
        terminal: Handle,
    ) -> ResultCode;
    pub(super) fn ghostty_key_encoder_set(
        encoder: Handle,
        option: c_int,
        value: *const c_void,
    ) -> ResultCode;
    pub(super) fn ghostty_key_encoder_encode(
        encoder: Handle,
        event: Handle,
        buf: *mut u8,
        len: usize,
        written: *mut usize,
    ) -> ResultCode;
    pub(super) fn ghostty_key_event_new(allocator: *const c_void, out: *mut Handle) -> ResultCode;
    pub(super) fn ghostty_key_event_free(event: Handle);
    pub(super) fn ghostty_key_event_set_key(event: Handle, key: c_int) -> ResultCode;
    pub(super) fn ghostty_key_event_set_action(event: Handle, action: c_int) -> ResultCode;
    pub(super) fn ghostty_key_event_set_mods(event: Handle, mods: u16) -> ResultCode;
    pub(super) fn ghostty_key_event_set_consumed_mods(event: Handle, mods: u16) -> ResultCode;
    pub(super) fn ghostty_key_event_set_unshifted_codepoint(
        event: Handle,
        codepoint: u32,
    ) -> ResultCode;
    pub(super) fn ghostty_key_event_set_utf8(event: Handle, utf8: Utf8) -> ResultCode;
}

pub(super) const DATA_ACTIVE_SCREEN: c_int = 6;
pub(super) const DATA_MOUSE_TRACKING: c_int = 11;
pub(super) const DATA_TITLE: c_int = 12;
pub(super) const DATA_PWD: c_int = 13;
pub(super) const DATA_FG: c_int = 18;
pub(super) const DATA_BG: c_int = 19;
pub(super) const DATA_CURSOR_COLOR: c_int = 20;
pub(super) const DATA_PALETTE: c_int = 21;
pub(super) const OPT_FG: c_int = 12;
pub(super) const OPT_BG: c_int = 13;
pub(super) const OPT_CURSOR_COLOR: c_int = 14;
pub(super) const OPT_PALETTE: c_int = 15;
pub(super) const RENDER_CURSOR_STYLE: c_int = 10;
pub(super) const RENDER_CURSOR_BLINK: c_int = 12;
pub(super) const CELL_HAS_HYPERLINK: c_int = 7;
pub(super) const ROW_PROMPT: c_int = 6;

#[repr(C)]
pub(super) struct GridRef {
    pub node: Handle,
    pub x: u16,
    pub y: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct PointCoordinate {
    pub x: u16,
    pub y: u32,
}

#[repr(C)]
pub(super) union PointValue {
    pub coordinate: PointCoordinate,
    pub padding: [u64; 2],
}

#[repr(C)]
pub(super) struct Point {
    pub tag: c_int,
    pub value: PointValue,
}

unsafe extern "C" {
    pub(super) fn ghostty_terminal_grid_ref(
        terminal: Handle,
        point: Point,
        out: *mut GridRef,
    ) -> ResultCode;
    pub(super) fn ghostty_grid_ref_hyperlink_uri(
        reference: *const GridRef,
        buf: *mut u8,
        len: usize,
        written: *mut usize,
    ) -> ResultCode;
}
