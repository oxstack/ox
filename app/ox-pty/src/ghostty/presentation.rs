use super::{Engine, checked, ffi::*};
use std::{
    ffi::c_int,
    io,
    ptr::{from_mut, from_ref, null, null_mut},
};

pub type Rgb = [u8; 3];

/// Host theme defaults. OSC overrides remain effective until the program resets them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TerminalTheme {
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub cursor: Option<Rgb>,
    pub palette: Option<[Rgb; 256]>,
}

impl Engine {
    pub(crate) fn set_theme(&mut self, theme: &TerminalTheme) -> io::Result<()> {
        for (option, color) in [
            (OPT_FG, theme.foreground.as_ref()),
            (OPT_BG, theme.background.as_ref()),
            (OPT_CURSOR_COLOR, theme.cursor.as_ref()),
        ] {
            checked("theme color", unsafe {
                ghostty_terminal_set(
                    self.terminal,
                    option,
                    color.map_or(null(), |c| from_ref(c).cast()),
                )
            })?;
        }
        checked("theme palette", unsafe {
            ghostty_terminal_set(
                self.terminal,
                OPT_PALETTE,
                theme
                    .palette
                    .as_ref()
                    .map_or(null(), |c| from_ref(c).cast()),
            )
        })
    }

    pub(super) fn terminal_color(&self, key: c_int) -> io::Result<Option<Rgb>> {
        let mut rgb = [0; 3];
        let result = unsafe { ghostty_terminal_get(self.terminal, key, from_mut(&mut rgb).cast()) };
        if result == NO_VALUE {
            return Ok(None);
        }
        checked("terminal color", result)?;
        Ok(Some(rgb))
    }

    pub(crate) fn palette(&self) -> io::Result<[Rgb; 256]> {
        let mut palette: [Rgb; 256] = [[0; 3]; 256];
        checked("terminal palette", unsafe {
            ghostty_terminal_get(self.terminal, DATA_PALETTE, from_mut(&mut palette).cast())
        })?;
        Ok(palette)
    }

    pub(crate) fn hyperlink_at(&self, row: u16, column: u16) -> io::Result<Option<String>> {
        let mut point = Point {
            tag: 1,
            value: PointValue { padding: [0; 2] },
        };
        point.value.coordinate = PointCoordinate {
            x: column,
            y: u32::from(row),
        };
        let mut reference = GridRef {
            node: null_mut(),
            x: 0,
            y: 0,
        };
        checked("viewport point", unsafe {
            ghostty_terminal_grid_ref(self.terminal, point, &mut reference)
        })?;
        let mut len = 0;
        let result = unsafe { ghostty_grid_ref_hyperlink_uri(&reference, null_mut(), 0, &mut len) };
        if result == SUCCESS && len == 0 {
            return Ok(None);
        }
        if result != OUT_OF_SPACE {
            checked("hyperlink size", result)?;
        }
        let mut uri = vec![0; len];
        checked("hyperlink URI", unsafe {
            ghostty_grid_ref_hyperlink_uri(&reference, uri.as_mut_ptr(), uri.len(), &mut len)
        })?;
        uri.truncate(len);
        Ok(Some(String::from_utf8(uri).unwrap_or_else(|e| {
            String::from_utf8_lossy(e.as_bytes()).into_owned()
        })))
    }
}
