use super::{Engine, checked, ffi::*};
use std::{
    ffi::{c_int, c_void},
    io,
    ptr::{from_mut, null, null_mut},
    slice,
};

const DATA_SCROLLBAR: c_int = 9;
const SCROLL_TO_ROW: c_int = 3;
const SCROLL_BY_PROMPT: c_int = 4;

#[repr(C)]
#[derive(Default)]
struct Scrollbar {
    total: u64,
    offset: u64,
    len: u64,
}

unsafe extern "C" {
    fn ghostty_formatter_terminal_new(
        allocator: *const c_void,
        formatter: *mut Handle,
        terminal: Handle,
    ) -> ResultCode;
    fn ghostty_formatter_format_alloc(
        formatter: Handle,
        allocator: *const c_void,
        out: *mut *mut u8,
        len: *mut usize,
    ) -> ResultCode;
    fn ghostty_formatter_free(formatter: Handle);
    fn ghostty_free(allocator: *const c_void, bytes: *mut u8, len: usize);
}

struct Formatter(Handle);

impl Drop for Formatter {
    fn drop(&mut self) {
        // SAFETY: This is the one owner of the formatter handle.
        unsafe { ghostty_formatter_free(self.0) };
    }
}

struct Text {
    bytes: *mut u8,
    len: usize,
}

impl Text {
    fn as_slice(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: The formatter allocated and initialized these bytes.
        unsafe { slice::from_raw_parts(self.bytes, self.len) }
    }
}

impl Drop for Text {
    fn drop(&mut self) {
        // SAFETY: The same default allocator was used to allocate these bytes.
        unsafe { ghostty_free(null(), self.bytes, self.len) };
    }
}

pub(super) struct SearchCursor {
    query: String,
    row: usize,
    offset: u64,
    total: u64,
}

impl Engine {
    pub(crate) fn jump_prompt(&mut self, backwards: bool) -> io::Result<()> {
        self.history_match = None;
        let mut value = ScrollValue { padding: [0; 2] };
        value.delta = if backwards { -1 } else { 1 };
        // SAFETY: The prompt scroll tag uses a signed row delta.
        checked("prompt scroll", unsafe {
            ghostty_terminal_scroll_viewport(
                self.terminal,
                Scroll {
                    tag: SCROLL_BY_PROMPT,
                    value,
                },
            )
        })
    }

    /// Find the next physical row containing the query and move the viewport there.
    /// Repeating a search wraps around the active screen and its history.
    pub(crate) fn find_history(&mut self, query: &str, backwards: bool) -> io::Result<bool> {
        if query.is_empty() || query.contains(['\n', '\r']) {
            return Ok(false);
        }
        let mut scrollbar = Scrollbar::default();
        // SAFETY: DATA_SCROLLBAR writes a GhosttyTerminalScrollbar.
        checked("history offset", unsafe {
            ghostty_terminal_get(
                self.terminal,
                DATA_SCROLLBAR,
                from_mut(&mut scrollbar).cast(),
            )
        })?;
        let mut formatter = Formatter(null_mut());
        // SAFETY: The terminal outlives the formatter, and all calls are serialized.
        checked("history formatter", unsafe {
            ghostty_formatter_terminal_new(null(), &mut formatter.0, self.terminal)
        })?;
        let mut content = Text {
            bytes: null_mut(),
            len: 0,
        };
        // The default format preserves one text line per physical grid row.
        // SAFETY: These out-pointers name writable storage of the declared types.
        checked("history text", unsafe {
            ghostty_formatter_format_alloc(
                formatter.0,
                null(),
                &mut content.bytes,
                &mut content.len,
            )
        })?;
        let text = std::str::from_utf8(content.as_slice()).map_err(io::Error::other)?;
        let current = self.history_match.as_ref().filter(|cursor| {
            cursor.query == query
                && cursor.offset == scrollbar.offset
                && cursor.total == scrollbar.total
        });
        let offset = scrollbar.offset as usize;
        let boundary = current.map_or_else(
            || {
                if backwards {
                    offset + scrollbar.len as usize
                } else {
                    offset
                }
            },
            |cursor| cursor.row,
        );
        let mut first = None;
        let mut last = None;
        let mut next = None;
        let mut previous = None;
        for (row, _) in text
            .split('\n')
            .enumerate()
            .filter(|(_, line)| line.contains(query))
        {
            first.get_or_insert(row);
            last = Some(row);
            if row < boundary {
                previous = Some(row);
            }
            if row > boundary || current.is_none() && row == boundary {
                next.get_or_insert(row);
            }
        }
        let Some(row) = (if backwards {
            previous.or(last)
        } else {
            next.or(first)
        }) else {
            return Ok(false);
        };
        let mut value = ScrollValue { padding: [0; 2] };
        value.delta = row as isize;
        checked("history scroll", unsafe {
            ghostty_terminal_scroll_viewport(
                self.terminal,
                Scroll {
                    tag: SCROLL_TO_ROW,
                    value,
                },
            )
        })?;
        let offset = scrollbar
            .total
            .saturating_sub(scrollbar.len)
            .min(row as u64);
        self.history_match = Some(SearchCursor {
            query: query.to_owned(),
            row,
            offset,
            total: scrollbar.total,
        });
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_rows_in_scrollback_and_wraps_in_both_directions() {
        let mut engine = Engine::new((3, 20)).unwrap();
        engine.process(b"find oldest\r\nblank next\r\n\r\nfind middle\r\nno match here\r\nnewest");
        assert!(engine.find_history("find", true).unwrap());
        assert!(engine.grid().unwrap().rows.iter().any(|row| {
            row.cells
                .iter()
                .map(|c| c.text.as_str())
                .collect::<String>()
                == "find middle"
        }));
        assert!(engine.find_history("find", true).unwrap());
        assert_eq!(
            engine.grid().unwrap().rows[0]
                .cells
                .iter()
                .map(|c| c.text.as_str())
                .collect::<String>(),
            "find oldest"
        );
        assert!(engine.find_history("find", true).unwrap());
        assert!(engine.find_history("oldest", false).unwrap());
        assert!(!engine.find_history("missing", false).unwrap());
    }
}
