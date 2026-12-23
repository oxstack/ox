use super::{Engine, checked, ffi::*};
use std::{
    ffi::{c_int, c_void},
    io,
    ptr::{from_mut, from_ref, null, null_mut},
    slice,
};

const DATA_SCROLLBAR: c_int = 9;
const SCROLL_TO_ROW: c_int = 3;
const SCROLL_BY_PROMPT: c_int = 4;
const POINT_VIEWPORT: c_int = 1;
const POINT_SCREEN: c_int = 2;
const FORMAT_UNWRAP: c_int = 2;
const FORMAT_SELECTION: c_int = 4;

#[repr(C)]
#[derive(Default)]
struct Scrollbar {
    total: u64,
    offset: u64,
    len: u64,
}

#[repr(C)]
struct Selection {
    start: GridRef,
    end: GridRef,
    rectangle: bool,
}

unsafe extern "C" {
    fn ghostty_grid_ref_row(reference: *const GridRef, row: *mut u64) -> ResultCode;
    fn ghostty_terminal_select_output(
        terminal: Handle,
        cell: *const GridRef,
        selection: *mut Selection,
    ) -> ResultCode;
    fn ghostty_formatter_set(formatter: Handle, option: c_int, value: *const c_void) -> ResultCode;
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

impl Formatter {
    fn new(engine: &Engine) -> io::Result<Self> {
        let mut formatter = Self(null_mut());
        // SAFETY: The terminal outlives the formatter. Calls are serialized.
        checked("history formatter", unsafe {
            ghostty_formatter_terminal_new(null(), &mut formatter.0, engine.terminal)
        })?;
        Ok(formatter)
    }

    fn text(&self) -> io::Result<Text> {
        let mut content = Text {
            bytes: null_mut(),
            len: 0,
        };
        // SAFETY: These out-pointers name writable storage of the declared types.
        checked("history text", unsafe {
            ghostty_formatter_format_alloc(self.0, null(), &mut content.bytes, &mut content.len)
        })?;
        Ok(content)
    }
}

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

    pub(crate) fn command_output(&self, row: u16, column: u16) -> io::Result<Option<String>> {
        let (rows, columns) = self.size();
        if row >= rows || column >= columns {
            return Ok(None);
        }
        let mut point = Point {
            tag: POINT_VIEWPORT,
            value: PointValue { padding: [0; 2] },
        };
        point.value.coordinate = PointCoordinate {
            x: column,
            y: row.into(),
        };
        let empty = || GridRef {
            node: null_mut(),
            x: 0,
            y: 0,
        };
        let mut cell = empty();
        let mut selection = Selection {
            start: empty(),
            end: empty(),
            rectangle: false,
        };

        // SAFETY: The cell and selection are used under the screen lock and the
        // terminal remains immutable while the selection references its grid.
        unsafe {
            checked(
                "command point",
                ghostty_terminal_grid_ref(self.terminal, point, &mut cell),
            )?;
            let result = ghostty_terminal_select_output(self.terminal, &cell, &mut selection);
            if result == NO_VALUE {
                return Ok(None);
            }
            checked("command output", result)?;
            let formatter = Formatter::new(self)?;
            checked(
                "command range",
                ghostty_formatter_set(formatter.0, FORMAT_SELECTION, from_ref(&selection).cast()),
            )?;
            checked(
                "command wrapping",
                ghostty_formatter_set(formatter.0, FORMAT_UNWRAP, from_ref(&true).cast()),
            )?;
            let text = formatter.text()?;
            Ok(Some(String::from_utf8_lossy(text.as_slice()).into_owned()))
        }
    }

    fn row_wraps(&self, row: usize) -> bool {
        let Ok(y) = u32::try_from(row) else {
            return false;
        };
        let mut point = Point {
            tag: POINT_SCREEN,
            value: PointValue { padding: [0; 2] },
        };
        point.value.coordinate = PointCoordinate { x: 0, y };
        let mut reference = GridRef {
            node: null_mut(),
            x: 0,
            y: 0,
        };
        let mut raw = 0;
        let mut wrapped = false;
        // SAFETY: This reads one row from the active screen without mutating it.
        unsafe {
            ghostty_terminal_grid_ref(self.terminal, point, &mut reference) == SUCCESS
                && ghostty_grid_ref_row(&reference, &mut raw) == SUCCESS
                && ghostty_row_get(raw, ROW_WRAP, from_mut(&mut wrapped).cast()) == SUCCESS
                && wrapped
        }
    }

    fn matches_across_wraps(&self, row: usize, lines: &[&str], query: &str) -> bool {
        if row + 1 >= lines.len() {
            return false;
        }
        let mut row_is_wrapped = None;
        for (split, _) in query
            .char_indices()
            .skip(1)
            .take_while(|(split, _)| *split <= lines[row].len())
        {
            if !lines[row].ends_with(&query[..split]) {
                continue;
            }
            if !*row_is_wrapped.get_or_insert_with(|| self.row_wraps(row)) {
                return false;
            }
            let mut remaining = &query[split..];
            for (offset, line) in lines[row + 1..].iter().enumerate() {
                if line.starts_with(remaining) {
                    return true;
                }
                let Some(rest) = remaining.strip_prefix(line) else {
                    break;
                };
                if line.is_empty() || !self.row_wraps(row + 1 + offset) {
                    break;
                }
                remaining = rest;
            }
        }
        false
    }

    fn scrollbar(&self) -> io::Result<Scrollbar> {
        let mut scrollbar = Scrollbar::default();
        // SAFETY: DATA_SCROLLBAR writes a GhosttyTerminalScrollbar.
        checked("history offset", unsafe {
            ghostty_terminal_get(
                self.terminal,
                DATA_SCROLLBAR,
                from_mut(&mut scrollbar).cast(),
            )
        })?;
        Ok(scrollbar)
    }

    /// Whether the viewport shows history above the live end.
    pub(crate) fn scrolled_back(&self) -> io::Result<bool> {
        let Scrollbar { total, offset, len } = self.scrollbar()?;
        Ok(offset + len < total)
    }

    /// Find the next match, including across soft-wrapped rows, and move the viewport there.
    /// Repeating a search wraps around the active screen and its history.
    pub(crate) fn find_history(&mut self, query: &str, backwards: bool) -> io::Result<bool> {
        if query.is_empty() || query.contains(['\n', '\r']) {
            return Ok(false);
        }
        let scrollbar = self.scrollbar()?;
        // The default format preserves one text line per physical grid row.
        let content = Formatter::new(self)?.text()?;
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
        let text = ox_terminal_grid::smart_case(query, text);
        let lines: Vec<_> = text.split('\n').collect();
        let len = lines.len();
        let matches = |row: usize| {
            lines[row].contains(query) || self.matches_across_wraps(row, &lines, query)
        };
        let row = if backwards {
            let split = boundary.min(len);
            (0..split)
                .rev()
                .chain((split..len).rev())
                .find(|&row| matches(row))
        } else {
            let start = if current.is_some() {
                boundary.saturating_add(1)
            } else {
                boundary
            }
            .min(len);
            (start..len).chain(0..start).find(|&row| matches(row))
        };
        let Some(row) = row else {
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
    fn command_copy_excludes_the_prompt_and_preserves_output() {
        let mut engine = Engine::new((8, 30)).unwrap();
        engine.process(
            b"\x1b]133;A\x07$ \x1b]133;B\x07echo first\r\n\x1b]133;C\x07first\r\nsecond\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ",
        );
        assert_eq!(
            engine.command_output(1, 0).unwrap().as_deref(),
            Some("first\nsecond")
        );
        assert_eq!(engine.command_output(0, 0).unwrap(), None);
    }

    #[test]
    fn history_joins_soft_wraps_but_keeps_hard_line_breaks() {
        let mut engine = Engine::new((3, 8)).unwrap();
        engine.process(b"12345678abcdef\r\n87654321\r\nabcdef\r\n\r\n\r\nend");
        assert!(engine.find_history("678abc", false).unwrap());
        assert!(!engine.find_history("321abc", false).unwrap());
    }

    #[test]
    fn only_a_viewport_above_the_live_end_is_scrolled_back() {
        let mut engine = Engine::new((3, 8)).unwrap();
        engine.process(b"one\r\ntwo");
        engine.scroll(Some(-5)).unwrap();
        assert!(!engine.scrolled_back().unwrap(), "there is no history");
        engine.process(b"\r\nthree\r\nfour\r\nfive");
        assert!(!engine.scrolled_back().unwrap());
        // A program that hides its cursor is scrolled all the same.
        engine.process(b"\x1b[?25l");
        engine.scroll(Some(-1)).unwrap();
        assert!(engine.scrolled_back().unwrap());
        engine.scroll(Some(1)).unwrap();
        assert!(!engine.scrolled_back().unwrap());
        assert!(engine.find_history("one", true).unwrap());
        assert!(engine.scrolled_back().unwrap());
        assert!(engine.find_history("five", true).unwrap());
        assert!(!engine.scrolled_back().unwrap());
        // The alternate screen has no history.
        engine.process(b"\x1b[?1049h");
        engine.scroll(Some(-1)).unwrap();
        assert!(!engine.scrolled_back().unwrap());
    }

    #[test]
    fn a_lowercase_query_ignores_case_and_an_uppercase_one_does_not() {
        let mut engine = Engine::new((3, 8)).unwrap();
        engine.process("an ERROR: Ørsted\r\n\r\n\r\nend".as_bytes());
        assert!(engine.find_history("error", true).unwrap());
        assert!(engine.find_history("ERROR", true).unwrap());
        assert!(!engine.find_history("Error", true).unwrap());
        // This match continues on the row the line wrapped onto.
        assert!(engine.find_history("or: ørs", true).unwrap());
    }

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
