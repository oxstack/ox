use super::{Engine, KeyEvent, checked, ffi::*, read};
use std::{
    ffi::{c_int, c_void},
    io,
    ptr::{from_ref, null},
};

const MODE_FOCUS: u16 = 1004;
const MODE_SGR_MOUSE: u16 = 1006;
const MODE_ALTERNATE_SCROLL: u16 = 1007;
const MODE_SGR_PIXEL_MOUSE: u16 = 1016;
const ALTERNATE_SCREEN: c_int = 1;

const MOUSE_OPT_SIZE: c_int = 3;
const MOUSE_OPT_ANY_BUTTON_PRESSED: c_int = 4;
const MOUSE_OPT_TRACK_LAST_CELL: c_int = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum MouseButton {
    Left = 1,
    Right = 2,
    Middle = 3,
    WheelUp = 4,
    WheelDown = 5,
    WheelLeft = 6,
    WheelRight = 7,
    Back = 8,
    Forward = 9,
    Button10 = 10,
    Button11 = 11,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum MouseAction {
    Press = 0,
    Release = 1,
    Motion = 2,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MouseModifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub platform: bool,
}

/// Coordinates are relative to the top-left corner of the grid, in pixels.
/// Use [1, 1] for cell coordinates when pixel geometry is unavailable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MousePosition {
    pub x: f32,
    pub y: f32,
    pub cell_size: [u32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseEvent {
    pub action: MouseAction,
    pub button: Option<MouseButton>,
    pub position: MousePosition,
    pub modifiers: MouseModifiers,
    pub any_button_pressed: bool,
}

/// A wheel action either changes the viewport or produces bytes for the PTY.
#[derive(Debug, Eq, PartialEq)]
pub enum ScrollOutcome {
    Viewport,
    Input(Vec<u8>),
}

#[derive(Default)]
pub(super) struct MouseInput {
    encoder: Handle,
    event: Handle,
}

impl Drop for MouseInput {
    fn drop(&mut self) {
        unsafe {
            ghostty_mouse_event_free(self.event);
            ghostty_mouse_encoder_free(self.encoder);
        }
    }
}

impl MouseInput {
    fn new() -> io::Result<Self> {
        let mut input = Self::default();
        unsafe {
            checked(
                "mouse encoder",
                ghostty_mouse_encoder_new(null(), &mut input.encoder),
            )?;
            checked(
                "mouse event",
                ghostty_mouse_event_new(null(), &mut input.event),
            )?;
            checked(
                "mouse motion tracking",
                ghostty_mouse_encoder_set(
                    input.encoder,
                    MOUSE_OPT_TRACK_LAST_CELL,
                    from_ref(&true).cast(),
                ),
            )?;
        }
        Ok(input)
    }
}

impl Engine {
    pub(crate) fn encode_mouse(&mut self, event: MouseEvent) -> io::Result<Vec<u8>> {
        let (rows, cols) = self.size();
        let MousePosition {
            x,
            y,
            cell_size: [cell_width, cell_height],
        } = event.position;
        let geometry = MouseSize {
            size: size_of::<MouseSize>(),
            screen_width: u32::from(cols).saturating_mul(cell_width),
            screen_height: u32::from(rows).saturating_mul(cell_height),
            cell_width,
            cell_height,
            padding: [0; 4],
        };
        // Ghostty rounds SGR pixel coordinates and converts them to signed 32-bit values.
        let pixel_range = f64::from(i32::MIN)..=f64::from(i32::MAX);
        if cell_width == 0
            || cell_height == 0
            || !pixel_range.contains(&f64::from(x).round())
            || !pixel_range.contains(&f64::from(y).round())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid mouse geometry",
            ));
        }
        let MouseModifiers {
            shift,
            control,
            alt,
            platform,
        } = event.modifiers;
        let mods = (u16::from(shift) * MOD_SHIFT)
            | (u16::from(control) * MOD_CTRL)
            | (u16::from(alt) * MOD_ALT)
            | (u16::from(platform) * MOD_SUPER);
        if self.mouse.is_none() {
            self.mouse = Some(MouseInput::new()?);
        }
        let mouse = self.mouse.as_ref().unwrap();
        let mut buf = [0; 64];
        let mut len = 0;
        unsafe {
            checked(
                "mouse modes",
                ghostty_mouse_encoder_set_from_terminal(mouse.encoder, self.terminal),
            )?;
            checked(
                "mouse geometry",
                ghostty_mouse_encoder_set(
                    mouse.encoder,
                    MOUSE_OPT_SIZE,
                    from_ref(&geometry).cast(),
                ),
            )?;
            checked(
                "mouse button state",
                ghostty_mouse_encoder_set(
                    mouse.encoder,
                    MOUSE_OPT_ANY_BUTTON_PRESSED,
                    from_ref(&event.any_button_pressed).cast(),
                ),
            )?;
            checked(
                "mouse action",
                ghostty_mouse_event_set_action(mouse.event, event.action as c_int),
            )?;
            checked(
                "mouse button",
                match event.button {
                    Some(button) => ghostty_mouse_event_set_button(mouse.event, button as c_int),
                    None => ghostty_mouse_event_clear_button(mouse.event),
                },
            )?;
            checked(
                "mouse modifiers",
                ghostty_mouse_event_set_mods(mouse.event, mods),
            )?;
            checked(
                "mouse position",
                ghostty_mouse_event_set_position(mouse.event, Position { x, y }),
            )?;
            checked(
                "mouse encoding",
                ghostty_mouse_encoder_encode(
                    mouse.encoder,
                    mouse.event,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut len,
                ),
            )?;
        }
        Ok(buf[..len].to_vec())
    }

    pub(crate) fn encode_focus(&self, focused: bool) -> io::Result<Vec<u8>> {
        if !self.mode(MODE_FOCUS) {
            return Ok(Vec::new());
        }
        let mut buf = [0; 3];
        let mut len = 0;
        checked("focus encoding", unsafe {
            ghostty_focus_encode(c_int::from(!focused), buf.as_mut_ptr(), buf.len(), &mut len)
        })?;
        Ok(buf[..len].to_vec())
    }

    /// Negative delta scrolls up. Pass one unit per wheel detent or viewport row.
    pub(crate) fn route_scroll(
        &mut self,
        delta: isize,
        position: MousePosition,
        modifiers: MouseModifiers,
    ) -> io::Result<ScrollOutcome> {
        if delta == 0 {
            return Ok(ScrollOutcome::Viewport);
        }
        let tracking: bool =
            unsafe { read(ghostty_terminal_get, self.terminal, DATA_MOUSE_TRACKING)? };
        let wheel = if tracking && (self.mode(MODE_SGR_MOUSE) || self.mode(MODE_SGR_PIXEL_MOUSE)) {
            self.encode_mouse(MouseEvent {
                action: MouseAction::Press,
                button: Some(if delta < 0 {
                    MouseButton::WheelUp
                } else {
                    MouseButton::WheelDown
                }),
                position,
                modifiers,
                any_button_pressed: false,
            })?
        } else {
            Vec::new()
        };
        // DEC mouse format flags can overlap. The encoder follows Ghostty's
        // active format, which may have changed since SGR was enabled.
        let mut bytes = if wheel.starts_with(b"\x1b[<") {
            wheel
        } else if self.mode(MODE_ALTERNATE_SCROLL)
            && unsafe { read::<c_int>(ghostty_terminal_get, self.terminal, DATA_ACTIVE_SCREEN)? }
                == ALTERNATE_SCREEN
        {
            self.encode_key(KeyEvent {
                key: if delta < 0 { "up" } else { "down" },
                ..KeyEvent::default()
            })?
        } else {
            Vec::new()
        };
        if bytes.is_empty() {
            self.scroll(Some(delta))?;
            return Ok(ScrollOutcome::Viewport);
        }

        let count = delta.unsigned_abs();
        let len = bytes.len();
        let total = len
            .checked_mul(count)
            .ok_or_else(|| io::Error::other("scroll input size overflow"))?;
        bytes
            .try_reserve_exact(total - len)
            .map_err(io::Error::other)?;
        for _ in 1..count {
            bytes.extend_from_within(..len);
        }
        Ok(ScrollOutcome::Input(bytes))
    }
}

#[repr(C)]
struct Position {
    x: f32,
    y: f32,
}

#[repr(C)]
struct MouseSize {
    size: usize,
    screen_width: u32,
    screen_height: u32,
    cell_width: u32,
    cell_height: u32,
    padding: [u32; 4],
}

unsafe extern "C" {
    fn ghostty_mouse_encoder_new(allocator: *const c_void, out: *mut Handle) -> ResultCode;
    fn ghostty_mouse_encoder_free(encoder: Handle);
    fn ghostty_mouse_encoder_set(
        encoder: Handle,
        option: c_int,
        value: *const c_void,
    ) -> ResultCode;
    fn ghostty_mouse_encoder_set_from_terminal(encoder: Handle, terminal: Handle) -> ResultCode;
    fn ghostty_mouse_encoder_encode(
        encoder: Handle,
        event: Handle,
        buf: *mut u8,
        len: usize,
        written: *mut usize,
    ) -> ResultCode;
    fn ghostty_mouse_event_new(allocator: *const c_void, out: *mut Handle) -> ResultCode;
    fn ghostty_mouse_event_free(event: Handle);
    fn ghostty_mouse_event_set_action(event: Handle, action: c_int) -> ResultCode;
    fn ghostty_mouse_event_set_button(event: Handle, button: c_int) -> ResultCode;
    fn ghostty_mouse_event_clear_button(event: Handle) -> ResultCode;
    fn ghostty_mouse_event_set_mods(event: Handle, mods: u16) -> ResultCode;
    fn ghostty_mouse_event_set_position(event: Handle, position: Position) -> ResultCode;
    fn ghostty_focus_encode(
        event: c_int,
        buf: *mut u8,
        len: usize,
        written: *mut usize,
    ) -> ResultCode;
}
