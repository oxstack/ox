use gpui::{
    App, AppContext, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase, Entity, Font,
    FontFallbacks, FontStyle, FontWeight, HitboxBehavior, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Pixels, Role, ShapedLine, SharedString, Size,
    StatefulInteractiveElement, Styled, TextAlign, TextRun, UnderlineStyle, canvas, div, fill,
    point, px, rgb, size,
};
use gpui_component::input::{Input, InputEvent, InputState};
use ox_host_web::terminal_protocol::{
    CellWidth, CursorShape, Grid, Position, Row as GridRow, Selection, Underline, hyperlink_url,
    smart_case, web_links,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    rc::Rc,
};

struct TerminalFonts {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    mobile_family: &'static str,
}
impl gpui::Global for TerminalFonts {}

/// Monospace families that phones ship, the best one first.
#[cfg(target_os = "ios")]
const MOBILE_FONTS: &[&str] = &["Menlo", "Courier New"];
#[cfg(target_os = "android")]
const MOBILE_FONTS: &[&str] = &[
    "Droid Sans Mono",
    "Roboto Mono",
    "Noto Sans Mono",
    "DejaVu Sans Mono",
];

/// The families of [`MOBILE_FONTS`] this phone has.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn mobile_fonts(cx: &App) -> Vec<&'static str> {
    let installed = cx.text_system().all_font_names();
    MOBILE_FONTS
        .iter()
        .copied()
        .filter(|name| installed.iter().any(|family| family == name))
        .collect()
}

fn load_terminal_fonts(cx: &mut App) {
    if cx.has_global::<TerminalFonts>() {
        return;
    }
    use std::borrow::Cow;
    let symbols =
        Cow::Borrowed(include_bytes!("assets/SymbolsNerdFontMono-Regular.ttf").as_slice());
    let fonts = vec![symbols];
    #[cfg(any(target_os = "ios", target_os = "android"))]
    let (fonts, mobile_family) = match mobile_fonts(cx).first() {
        Some(family) => (fonts, *family),
        None => {
            let mut fonts = fonts;
            fonts.push(Cow::Borrowed(include_bytes!(
                "assets/LiberationMono-Regular.ttf"
            )));
            (fonts, "Liberation Mono")
        }
    };
    let _ = cx.text_system().add_fonts(fonts);
    cx.set_global(TerminalFonts {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        mobile_family,
    });
}

/// The installed monospace family for code, commands and pixel labels. Loads
/// the terminal faces once, so both surfaces share one choice.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn mono_family(cx: &mut App) -> &'static str {
    load_terminal_fonts(cx);
    cx.global::<TerminalFonts>().mobile_family
}

pub(crate) fn cell_advance(window: &gpui::Window, font: &Font, font_size: Pixels) -> Pixels {
    // Use the same cached native shaper and logical size that paint the glyphs.
    // In particular CoreText's shaped positions are already in points on Retina.
    let text = window.text_system();
    text.layout_width(text.resolve_font(font), font_size, '0')
        .max(px(1.))
}

fn color(value: Option<[u8; 3]>, default: u32) -> u32 {
    value.map_or(default, |[r, g, b]| u32::from_be_bytes([0, r, g, b]))
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
static TERMINAL_FONT_CACHE: std::sync::Mutex<Option<(Option<std::path::PathBuf>, Option<String>)>> =
    std::sync::Mutex::new(None);

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn terminal_font() -> Option<String> {
    let dir = ox_desk_core::desktop_behavior::directory();
    if let Ok(guard) = TERMINAL_FONT_CACHE.lock()
        && let Some((cached_dir, cached_font)) = guard.as_ref()
        && cached_dir == &dir
    {
        return cached_font.clone();
    }
    let loaded = crate::workspace_state::read_preference("terminal-font.json").ok();
    if let Ok(mut guard) = TERMINAL_FONT_CACHE.lock() {
        *guard = Some((dir, loaded.clone()));
    }
    loaded
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn save_terminal_font(font: &str) -> std::io::Result<()> {
    let directory = ox_desk_core::desktop_behavior::directory()
        .ok_or_else(|| std::io::Error::other("Desktop state directory unavailable"))?;
    let result = crate::workspace_state::write_json(&directory.join("terminal-font.json"), &font);
    if result.is_ok()
        && let Ok(mut guard) = TERMINAL_FONT_CACHE.lock()
    {
        *guard = Some((Some(directory), Some(font.to_owned())));
    }
    result
}

#[cfg(any(target_os = "ios", target_os = "android"))]
use crate::preferences::{save_terminal_font, terminal_font};

fn dim(foreground: u32, background: u32) -> u32 {
    let mix =
        |shift| (((foreground >> shift) & 255_u32) + ((background >> shift) & 255_u32)) / 2_u32;
    (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

struct Cell {
    columns: Range<usize>,
    bytes: Range<usize>,
    foreground: u32,
    background: u32,
    bold: bool,
    italic: bool,
    underline: Underline,
    underline_color: u32,
    strikethrough: bool,
    overline: bool,
    invisible: bool,
    blink: bool,
    link: Option<String>,
    shape: RefCell<Option<Rc<ShapedLine>>>,
}

struct Link {
    columns: Range<usize>,
    url: SharedString,
}

const MAX_GLYPH_CACHE: usize = 4096;
type GlyphShapeKey = (SharedString, bool, bool, u32);
type GlyphShapeCache = HashMap<GlyphShapeKey, Rc<ShapedLine>>;

struct Row {
    wrapped: bool,
    col_count: usize,
    hash: u64,
    cursor: Option<u16>,
    text: String,
    cells: Vec<Cell>,
    run_shapes: RefCell<HashMap<(usize, usize), Rc<ShapedLine>>>,
}

fn row_hash(row: &GridRow) -> u64 {
    let mut hash = DefaultHasher::new();
    row.hash(&mut hash);
    hash.finish()
}

fn ascii_single_byte(cell: &Cell, text: &str) -> Option<u8> {
    if cell.columns.len() != 1 || cell.bytes.len() != 1 {
        return None;
    }
    let byte = text.as_bytes()[cell.bytes.start];
    (0x20..=0x7e).contains(&byte).then_some(byte)
}

impl Row {
    fn new(
        source: &GridRow,
        hash: u64,
        cursor: Option<u16>,
        [foreground, background, accent]: [u32; 3],
    ) -> Self {
        let mut text = String::new();
        let mut cells = Vec::<Cell>::with_capacity(source.cells.len());
        for (x, cell) in source.cells.iter().enumerate() {
            if cell.width == CellWidth::Continuation {
                continue;
            }
            let span = if cell.width == CellWidth::Double {
                2
            } else {
                1
            };
            let columns = x..(x + span).min(source.cells.len());
            let mut fg = color(cell.foreground, foreground);
            let mut bg = color(cell.background, background);
            if cell.inverse {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cursor.is_some_and(|col| columns.contains(&usize::from(col))) {
                fg = background;
                bg = accent;
            }
            if cell.faint {
                fg = dim(fg, bg);
            }
            let start = text.len();
            if cell.width != CellWidth::WrapSpacer {
                text.push_str(if cell.text.is_empty() {
                    " "
                } else {
                    &cell.text
                });
            }
            cells.push(Cell {
                columns,
                bytes: start..text.len(),
                foreground: fg,
                background: bg,
                bold: cell.bold,
                italic: cell.italic,
                underline: cell.underline,
                underline_color: color(cell.underline_color, fg),
                strikethrough: cell.strikethrough,
                overline: cell.overline,
                invisible: cell.invisible,
                blink: cell.blink,
                link: cell.hyperlink.as_deref().and_then(hyperlink_url),
                shape: RefCell::default(),
            });
        }
        Self {
            wrapped: source.wrapped,
            col_count: source.cells.len(),
            hash,
            cursor,
            text,
            cells,
            run_shapes: RefCell::new(HashMap::new()),
        }
    }
}

/// The run of non-blank cells around `position`. A soft-wrapped word continues
/// on the next row, which is common for paths and URLs at phone widths.
fn word_at(rows: &[Rc<Row>], position: Position) -> Selection {
    let blank = |row: &Row, cell: &Cell| row.text[cell.bytes.clone()].trim().is_empty();
    // A wrap spacer has no text and stands between the halves of a wrapped word.
    let ends_word = |row: &Row, cell: &Cell| blank(row, cell) && !cell.bytes.is_empty();
    let row = &rows[position.row];
    let index = row
        .cells
        .partition_point(|cell| cell.columns.end <= position.column);
    if row.cells.get(index).is_none_or(|cell| blank(row, cell)) {
        return Selection(position, position);
    }
    let mut start = (position.row, index);
    loop {
        let (y, x) = start;
        let previous = if x > 0 {
            (y, x - 1)
        } else if y > 0 && rows[y - 1].wrapped && !rows[y - 1].cells.is_empty() {
            (y - 1, rows[y - 1].cells.len() - 1)
        } else {
            break;
        };
        if ends_word(&rows[previous.0], &rows[previous.0].cells[previous.1]) {
            break;
        }
        start = previous;
    }
    let mut end = (position.row, index);
    loop {
        let (y, x) = end;
        let next = if x + 1 < rows[y].cells.len() {
            (y, x + 1)
        } else if rows[y].wrapped && rows.get(y + 1).is_some_and(|row| !row.cells.is_empty()) {
            (y + 1, 0)
        } else {
            break;
        };
        if ends_word(&rows[next.0], &rows[next.0].cells[next.1]) {
            break;
        }
        end = next;
    }
    Selection(
        Position {
            row: start.0,
            column: rows[start.0].cells[start.1].columns.start,
        },
        Position {
            row: end.0,
            column: rows[end.0].cells[end.1].columns.end - 1,
        },
    )
}

/// Every cell of the line at `position`, over its soft wraps.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn line_at(rows: &[Rc<Row>], position: Position) -> Selection {
    let mut first = position.row;
    while first > 0 && rows[first - 1].wrapped {
        first -= 1;
    }
    let mut last = position.row;
    while rows[last].wrapped && last + 1 < rows.len() {
        last += 1;
    }
    Selection(
        Position {
            row: first,
            column: 0,
        },
        Position {
            row: last,
            column: rows[last].col_count.saturating_sub(1),
        },
    )
}

#[derive(Default)]
struct Gesture {
    selection: Option<Selection>,
    anchor: Option<Selection>,
    suppress_link: bool,
    /// The tap being dispatched opened a link, so it means nothing else.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    link_opened: bool,
    /// Where the grid was painted, to place a tap and the selection's actions.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    bounds: Bounds<Pixels>,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    reported_buttons: Vec<gpui::MouseButton>,
}

struct AnnotationsCache {
    rows_key: u64,
    query: SharedString,
    links: Rc<Vec<Vec<Link>>>,
    matches: Rc<RowMatches>,
}

#[derive(Default)]
pub(crate) struct Display {
    rows: Vec<Rc<Row>>,
    layout: Option<(Font, Pixels, Size<Pixels>, [u32; 3])>,
    glyph_cache: Rc<RefCell<GlyphShapeCache>>,
    annotations_cache: Option<AnnotationsCache>,
    gesture: Rc<RefCell<Gesture>>,
    zoom: i8,
    search: Option<Entity<InputState>>,
    font_field: Option<Entity<InputState>>,
    font_family: Option<SharedString>,
    pointer: Option<PointerHandler>,
    blink_timer: Rc<std::cell::Cell<bool>>,
    /// Text an input method is still composing, painted at the cursor.
    composing: Option<SharedString>,
}

pub(crate) type PointerHandler = Rc<dyn Fn(ox_host_web::terminal_protocol::Pointer, &mut App)>;

impl Display {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(crate) fn set_pointer(&mut self, callback: Option<PointerHandler>) {
        if callback.is_none() {
            self.gesture.borrow_mut().reported_buttons.clear();
        }
        self.pointer = callback;
    }

    pub(crate) fn font_size(&self, base: Pixels) -> Pixels {
        base * 1.1_f32.powi(i32::from(self.zoom))
    }

    pub(crate) fn zoom(&mut self, delta: i8) {
        self.zoom = if delta == 0 {
            0
        } else {
            (self.zoom + delta).clamp(-5, 8)
        };
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn with_zoom(zoom: i8) -> Self {
        let mut display = Self::default();
        display.zoom(zoom);
        display
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn zoom_level(&self) -> i8 {
        self.zoom
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn set_composing(&mut self, text: Option<SharedString>) {
        self.composing = text;
    }

    /// Whether a finger is still choosing the selection.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn selecting(&self) -> bool {
        self.gesture.borrow().anchor.is_some()
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn take_link_opened(&self) -> bool {
        std::mem::take(&mut self.gesture.borrow_mut().link_opened)
    }

    /// The first and last rows of a selection that still matches the screen.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn selected_rows(&self, grid: &Grid) -> Option<(usize, usize)> {
        self.gesture
            .borrow()
            .selection
            .filter(|selection| self.selection_valid(*selection, grid))
            .map(|Selection(start, end)| (start.row.min(end.row), start.row.max(end.row)))
    }

    /// The cell under a point in the window, as painted last.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn cell_at(&self, point: gpui::Point<Pixels>) -> Option<Position> {
        let bounds = self.gesture.borrow().bounds;
        let (.., cell_size, _) = self.layout.as_ref()?;
        let columns = self.rows.first()?.col_count;
        if !bounds.contains(&point) {
            return None;
        }
        let offset = point - bounds.origin;
        Some(Position {
            row: ((offset.y / cell_size.height) as usize).min(self.rows.len() - 1),
            column: ((offset.x / cell_size.width) as usize).min(columns.checked_sub(1)?),
        })
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn mobile_font(&self, cx: &mut App) -> Font {
        let default = mono_family(cx);
        let mut font = self.font(default);
        if font.family.eq_ignore_ascii_case("monospace") {
            font.family = default.into();
        }
        font
    }

    pub(crate) fn font(&self, default: impl Into<SharedString>) -> Font {
        let family = self
            .font_family
            .clone()
            .or_else(|| {
                std::env::var("OX_TERMINAL_FONT")
                    .ok()
                    .filter(|name| !name.trim().is_empty())
                    .map(|name| name.trim().to_owned().into())
            })
            .or_else(|| terminal_font().map(Into::into))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| default.into());
        let mut font = gpui::font(family);
        font.fallbacks = Some(FontFallbacks::from_fonts(vec![
            "Symbols Nerd Font Mono".into(),
            "JetBrainsMono Nerd Font Mono".into(),
        ]));
        font
    }

    pub(crate) fn toggle_font_field<V: 'static>(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<V>,
    ) {
        use gpui::Focusable as _;
        if self.font_field.take().is_some() {
            return;
        }
        let family = self
            .font_family
            .clone()
            .or_else(|| std::env::var("OX_TERMINAL_FONT").ok().map(Into::into))
            .or_else(|| terminal_font().map(Into::into))
            .unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(family)
                .placeholder("Terminal font family")
        });
        input.focus_handle(cx).focus(window, cx);
        #[cfg(any(target_os = "ios", target_os = "android"))]
        cx.subscribe_in(&input, window, |_, _, event: &InputEvent, window, cx| {
            crate::mobile::keyboard(event, window, cx);
        })
        .detach();
        self.font_field = Some(input);
    }

    pub(crate) fn apply_font(&mut self, cx: &App) {
        if let Some(input) = self.font_field.take() {
            // An empty override selects the platform default, including when
            // the terminal was launched with a configured environment value.
            let value = input.read(cx).value();
            let family = value.trim();
            let family = &family[..family.floor_char_boundary(240)];
            self.font_family = Some(family.into());
            let _ = save_terminal_font(family);
        }
    }

    pub(crate) fn font_field(&self) -> Option<Input> {
        self.font_field.as_ref().map(Input::new)
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn font_focus(&self, cx: &App) -> Option<gpui::FocusHandle> {
        use gpui::Focusable as _;
        self.font_field.as_ref().map(|field| field.focus_handle(cx))
    }

    pub(crate) fn clear_selection(&mut self) {
        let mut gesture = self.gesture.borrow_mut();
        gesture.selection = None;
        gesture.anchor = None;
    }

    /// OSC 133 A marks a prompt row. Only use a complete interval between
    /// two visible prompts. The grid carries no command or exit status.
    pub(crate) fn composer_excerpt(&self, grid: &Grid) -> Option<String> {
        if let Some(text) = self.selected_text(grid) {
            return Some(text);
        }
        let mut marks = grid
            .rows
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, r)| r.prompt == ox_host_web::terminal_protocol::PromptMark::Prompt);
        let end = marks.next()?.0;
        let mut start = marks.next()?.0 + 1;
        while start < end
            && (grid.rows[start - 1].wrapped
                || grid.rows[start].prompt
                    == ox_host_web::terminal_protocol::PromptMark::Continuation)
        {
            start += 1;
        }
        if start >= end {
            return None;
        }
        let text = grid.selected_text(Selection(
            Position {
                row: start,
                column: 0,
            },
            Position {
                row: end - 1,
                column: usize::MAX,
            },
        ));
        (!text.is_empty()).then_some(text)
    }
    pub(crate) fn selected_text(&self, grid: &Grid) -> Option<String> {
        self.gesture
            .borrow()
            .selection
            .filter(|selection| self.selection_valid(*selection, grid))
            .map(|selection| grid.selected_text(selection))
            .filter(|text| !text.is_empty())
    }

    pub(crate) fn copy(&self, grid: Option<&Grid>, cx: &mut App) -> bool {
        if let Some(text) = grid.and_then(|grid| self.selected_text(grid)) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            true
        } else {
            false
        }
    }

    pub(crate) fn copy_shortcut(event: &KeyDownEvent) -> bool {
        let key = &event.keystroke;
        let m = key.modifiers;
        key.key == "c" && (m.platform || m.control && m.shift)
    }

    pub(crate) fn zoom_shortcut(event: &KeyDownEvent) -> Option<i8> {
        let key = &event.keystroke;
        let m = key.modifiers;
        if !(m.platform || m.control && m.shift) || m.alt {
            return None;
        }
        match key.key.as_str() {
            "=" | "+" => Some(1),
            "-" | "_" => Some(-1),
            "0" | ")" => Some(0),
            _ => None,
        }
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn select_all(&mut self, grid: &Grid) {
        let Some(last_row) = grid.rows.last() else {
            return;
        };
        self.gesture.borrow_mut().selection = Some(Selection(
            Position { row: 0, column: 0 },
            Position {
                row: grid.rows.len() - 1,
                column: last_row.cells.len().saturating_sub(1),
            },
        ));
    }

    pub(crate) fn search_open(&self) -> bool {
        self.search.is_some()
    }

    pub(crate) fn toggle_search<V: 'static>(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<V>,
    ) {
        use gpui::Focusable as _;
        if self.search.take().is_some() {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in terminal"));
        input.focus_handle(cx).focus(window, cx);
        cx.subscribe_in(&input, window, |_, _, event: &InputEvent, window, cx| {
            #[cfg(any(target_os = "ios", target_os = "android"))]
            crate::mobile::keyboard(event, window, cx);
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            let _ = window;
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        self.search = Some(input);
    }

    pub(crate) fn query(&self, cx: &App) -> Option<SharedString> {
        self.search
            .as_ref()
            .map(|field| field.read(cx).value())
            .filter(|text| !text.is_empty())
    }

    pub(crate) fn selection_origin(&self) -> Option<Position> {
        self.gesture.borrow().selection.map(|selection| selection.0)
    }

    pub(crate) fn search_field(&self) -> Option<Input> {
        self.search.as_ref().map(Input::new)
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn search_input(&self) -> Option<&Entity<InputState>> {
        self.search.as_ref()
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn search_focus(&self, cx: &App) -> Option<gpui::FocusHandle> {
        use gpui::Focusable as _;
        self.search.as_ref().map(|field| field.focus_handle(cx))
    }

    fn selection_valid(&self, selection: Selection, grid: &Grid) -> bool {
        self.rows.len() == grid.rows.len()
            && self
                .rows
                .iter()
                .zip(&grid.rows)
                .enumerate()
                .all(|(y, (old, new))| selection.columns(y).is_none() || old.hash == row_hash(new))
    }

    fn prepare(
        &mut self,
        grid: &Grid,
        colors: [u32; 3],
        font: &Font,
        font_size: Pixels,
        cell_size: Size<Pixels>,
        cursor_visible: bool,
    ) {
        if self
            .gesture
            .borrow()
            .selection
            .is_some_and(|selection| !self.selection_valid(selection, grid))
        {
            self.clear_selection();
        }
        let layout = (font.clone(), font_size, cell_size, colors);
        if self.layout.as_ref() != Some(&layout) {
            self.rows.clear();
            self.glyph_cache.borrow_mut().clear();
            self.layout = Some(layout);
        }
        // Match unchanged rows by `(hash, cursor)` across scroll shifts so a
        // 1-line scroll reuses N-1 existing `Rc<Row>`s and their shaped runs.
        let mut reusable: HashMap<(u64, Option<u16>), Rc<Row>> =
            HashMap::with_capacity(self.rows.len());
        for row in self.rows.drain(..) {
            reusable.entry((row.hash, row.cursor)).or_insert(row);
        }
        self.rows.reserve(grid.rows.len());
        for (y, source) in grid.rows.iter().enumerate() {
            let cursor = grid
                .cursor
                .filter(|_| grid.presentation.cursor_shape == CursorShape::Block && cursor_visible)
                .filter(|(row, _)| usize::from(*row) == y)
                .map(|(_, col)| col);
            let hash = row_hash(source);
            let row = reusable
                .get(&(hash, cursor))
                .cloned()
                .unwrap_or_else(|| Rc::new(Row::new(source, hash, cursor, colors)));
            self.rows.push(row);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn view<V: 'static>(
        &mut self,
        grid: &Grid,
        colors: [u32; 3],
        font: Font,
        font_size: Pixels,
        cell_size: Size<Pixels>,
        motion: bool,
        cx: &mut Context<V>,
    ) -> impl IntoElement + use<V> {
        load_terminal_fonts(cx);
        let [foreground, background, accent] = colors;
        let colors = [
            color(grid.presentation.foreground, foreground),
            color(grid.presentation.background, background),
            accent,
        ];
        let mut cursor_colors = colors;
        cursor_colors[2] = color(grid.presentation.cursor_color, accent);
        let flash = !motion || flash_on();
        let cursor_visible = !grid.presentation.cursor_blink || flash;
        self.prepare(
            grid,
            cursor_colors,
            &font,
            font_size,
            cell_size,
            cursor_visible,
        );
        let cursor = grid
            .cursor
            .filter(|_| grid.presentation.cursor_shape != CursorShape::Block && cursor_visible)
            .map(|(row, col)| (row, col, grid.presentation.cursor_shape, cursor_colors[2]));
        let blinking = grid.presentation.cursor_blink && grid.cursor.is_some()
            || grid
                .rows
                .iter()
                .any(|row| row.cells.iter().any(|cell| cell.blink));
        let query = self
            .search
            .as_ref()
            .map(|input| input.read(cx).value())
            .unwrap_or_default();
        let rows_key = {
            let mut hasher = DefaultHasher::new();
            self.rows.len().hash(&mut hasher);
            for row in &self.rows {
                row.hash.hash(&mut hasher);
            }
            hasher.finish()
        };
        let cache_hit = self
            .annotations_cache
            .as_ref()
            .is_some_and(|cached| cached.rows_key == rows_key && cached.query == query);
        if !cache_hit {
            let (links, matches) = annotations(&self.rows, &query);
            self.annotations_cache = Some(AnnotationsCache {
                rows_key,
                query,
                links: Rc::new(links),
                matches: Rc::new(matches),
            });
        }
        let cached = self
            .annotations_cache
            .as_ref()
            .expect("annotations cache populated");
        let gesture = self.gesture.clone();
        let entity = cx.entity();
        render_grid(
            self.rows.clone(),
            Rc::clone(&self.glyph_cache),
            Rc::clone(&cached.links),
            Rc::clone(&cached.matches),
            colors,
            font,
            font_size,
            cell_size,
            usize::from(grid.size.1),
            gesture,
            cursor,
            flash,
            (motion && blinking).then(|| self.blink_timer.clone()),
            self.pointer.clone(),
            self.composing.clone().map(|text| {
                let row = self.rows.len().saturating_sub(1) as u16;
                (grid.cursor.unwrap_or((row, 0)), text, cursor_colors[0])
            }),
            move |cx| cx.notify(entity.entity_id()),
        )
    }
}

type RowMatches = Vec<Vec<Range<usize>>>;

// Search the supplied viewport, including rows reached by scrolling. Soft wraps
// share a text line so matches and links can span physical rows.
fn annotations(rows: &[Rc<Row>], query: &str) -> (Vec<Vec<Link>>, RowMatches) {
    let mut text = String::new();
    let offsets: Vec<_> = rows
        .iter()
        .map(|row| {
            let offset = text.len();
            text.push_str(&row.text);
            if !row.wrapped {
                text.push('\n');
            }
            offset
        })
        .collect();
    let links = web_links(&text);
    let matches: Vec<_> = if query.is_empty() {
        Vec::new()
    } else {
        smart_case(query, &text)
            .match_indices(query)
            .map(|(start, found)| start..start + found.len())
            .collect()
    };
    let mut next_link = 0;
    let mut next_match = 0;
    rows.iter()
        .zip(offsets)
        .map(|(row, offset)| {
            let end = offset + row.text.len();
            next_link += links[next_link..].partition_point(|(range, _)| range.end <= offset);
            next_match += matches[next_match..].partition_point(|range| range.end <= offset);
            let mut link_targets: Vec<_> = links[next_link..]
                .iter()
                .take_while(|(range, _)| range.start < end)
                .filter_map(|(range, url)| {
                    Some(Link {
                        columns: columns(row, offset, range)?,
                        url: url.as_str().into(),
                    })
                })
                .collect();
            let mut explicit: Vec<Link> = Vec::new();
            for cell in &row.cells {
                if let Some(url) = &cell.link {
                    if let Some(last) = explicit.last_mut().filter(|last| {
                        last.url.as_str() == url && last.columns.end == cell.columns.start
                    }) {
                        last.columns.end = cell.columns.end;
                    } else {
                        explicit.push(Link {
                            columns: cell.columns.clone(),
                            url: url.as_str().into(),
                        });
                    }
                }
            }
            link_targets.retain(|link| {
                !explicit.iter().any(|other| {
                    other.columns.start < link.columns.end && link.columns.start < other.columns.end
                })
            });
            link_targets.extend(explicit);
            let highlights = matches[next_match..]
                .iter()
                .take_while(|range| range.start < end)
                .filter_map(|range| columns(row, offset, range))
                .collect();
            (link_targets, highlights)
        })
        .unzip()
}

fn columns(row: &Row, offset: usize, range: &Range<usize>) -> Option<Range<usize>> {
    let first = row
        .cells
        .partition_point(|cell| offset + cell.bytes.end <= range.start);
    let end = row
        .cells
        .partition_point(|cell| offset + cell.bytes.start < range.end);
    let cells = row.cells.get(first..end)?;
    let start = cells.iter().find(|cell| !cell.bytes.is_empty())?;
    let last = cells.iter().rfind(|cell| !cell.bytes.is_empty())?;
    Some(start.columns.start..last.columns.end)
}

fn cell_bounds(cells: Size<Pixels>, y: usize, columns: &Range<usize>) -> Bounds<Pixels> {
    Bounds {
        origin: point(cells.width * columns.start, cells.height * y),
        size: size(cells.width * columns.len(), cells.height),
    }
}

/// Room for composing text at the cursor, moved left when it would leave the grid.
fn composing_bounds(cursor: Bounds<Pixels>, width: Pixels, grid: Pixels) -> Bounds<Pixels> {
    let width = width.min(grid);
    Bounds {
        origin: point(cursor.origin.x.min(grid - width), cursor.origin.y),
        size: size(width, cursor.size.height),
    }
}

// Light box drawing uses one stroke per axis and reaches the cell edges.
fn box_strokes(glyph: &str) -> Option<[bool; 4]> {
    let strokes = match glyph {
        "─" => [true, true, false, false],
        "│" => [false, false, true, true],
        "┌" => [false, true, false, true],
        "┐" => [true, false, false, true],
        "└" => [false, true, true, false],
        "┘" => [true, false, true, false],
        "├" => [false, true, true, true],
        "┤" => [true, false, true, true],
        "┬" => [true, true, false, true],
        "┴" => [true, true, true, false],
        "┼" => [true, true, true, true],
        _ => return None,
    };
    Some(strokes)
}

fn paint_box(
    rect: Bounds<Pixels>,
    [left, right, up, down]: [bool; 4],
    foreground: u32,
    window: &mut gpui::Window,
) {
    let ink = rgb(foreground);
    let center = rect.center();
    let stroke = px(1.);
    let half = stroke / 2.;
    if left || right {
        let start = if left { rect.left() } else { center.x - half };
        let end = if right { rect.right() } else { center.x + half };
        window.paint_quad(fill(
            Bounds {
                origin: point(start, center.y - half),
                size: size(end - start, stroke),
            },
            ink,
        ));
    }
    if up || down {
        let start = if up { rect.top() } else { center.y - half };
        let end = if down { rect.bottom() } else { center.y + half };
        window.paint_quad(fill(
            Bounds {
                origin: point(center.x - half, start),
                size: size(stroke, end - start),
            },
            ink,
        ));
    }
}

fn flash_on() -> bool {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    (START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis()
        / 500)
        .is_multiple_of(2)
}

fn decorations(cell: &Cell, rect: Bounds<Pixels>, window: &mut gpui::Window) {
    let bottom = rect.origin.y + rect.size.height - px(2.);
    let ink = rgb(cell.underline_color);
    let line = |y, window: &mut gpui::Window| {
        window.paint_quad(fill(
            Bounds {
                origin: point(rect.origin.x, y),
                size: size(rect.size.width, px(1.)),
            },
            ink,
        ));
    };
    match cell.underline {
        Underline::None => {}
        Underline::Single => line(bottom, window),
        Underline::Double => {
            line(bottom, window);
            line(bottom - px(2.), window);
        }
        Underline::Curly => window.paint_underline(
            point(rect.origin.x, bottom),
            rect.size.width,
            &UnderlineStyle {
                thickness: px(1.),
                color: Some(ink.into()),
                wavy: true,
            },
        ),
        Underline::Dotted | Underline::Dashed => {
            let length = if cell.underline == Underline::Dotted {
                px(1.)
            } else {
                px(3.)
            };
            let mut x = rect.origin.x;
            let right = rect.origin.x + rect.size.width;
            while x < right {
                window.paint_quad(fill(
                    Bounds {
                        origin: point(x, bottom),
                        size: size(length.min(right - x), px(1.)),
                    },
                    ink,
                ));
                x += length + px(2.);
            }
        }
    }
    let fg = rgb(cell.foreground);
    if cell.strikethrough {
        window.paint_quad(fill(
            Bounds {
                origin: point(rect.origin.x, rect.origin.y + rect.size.height * 0.53),
                size: size(rect.size.width, px(1.)),
            },
            fg,
        ));
    }
    if cell.overline {
        window.paint_quad(fill(
            Bounds {
                origin: rect.origin,
                size: size(rect.size.width, px(1.)),
            },
            fg,
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn render_grid(
    rows: Vec<Rc<Row>>,
    glyph_cache: Rc<RefCell<GlyphShapeCache>>,
    links: Rc<Vec<Vec<Link>>>,
    matches: Rc<RowMatches>,
    [_, background, accent]: [u32; 3],
    font: Font,
    font_size: Pixels,
    cell_size: Size<Pixels>,
    cols: usize,
    gesture: Rc<RefCell<Gesture>>,
    cursor: Option<(u16, u16, CursorShape, u32)>,
    flash: bool,
    blink_timer: Option<Rc<std::cell::Cell<bool>>>,
    pointer: Option<PointerHandler>,
    composing: Option<((u16, u16), SharedString, u32)>,
    notify: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    let mut view = div()
        .relative()
        .flex_shrink_0()
        .w(cell_size.width * cols)
        .h(cell_size.height * rows.len());

    for (y, links) in links.iter().enumerate() {
        for (index, link) in links.iter().enumerate() {
            let bounds = cell_bounds(cell_size, y, &link.columns);
            let url = link.url.clone();
            let gesture = gesture.clone();
            view = view.child(
                div()
                    .id(("terminal-link", y * cols + index))
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .tab_index(0)
                    .role(Role::Link)
                    .aria_label(url.clone())
                    .cursor(CursorStyle::PointingHand)
                    .on_click(move |event, _, cx| {
                        if event.is_keyboard() || !gesture.borrow().suppress_link {
                            #[cfg(any(target_os = "ios", target_os = "android"))]
                            {
                                gesture.borrow_mut().link_opened = true;
                            }
                            cx.open_url(url.as_str());
                        }
                    }),
            );
        }
    }

    let notify = Rc::new(notify);
    view.child(
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, cx| {
                let mask = window.content_mask().bounds;
                #[cfg(any(target_os = "ios", target_os = "android"))]
                {
                    gesture.borrow_mut().bounds = bounds;
                }
                if let Some(timer) = &blink_timer
                    && window.is_window_active()
                    && !timer.replace(true)
                {
                    let (timer, notify) = (timer.clone(), notify.clone());
                    cx.spawn(async move |cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(500))
                            .await;
                        timer.set(false);
                        cx.update(|cx| notify(cx));
                    })
                    .detach();
                }
                register_selection(
                    bounds,
                    hitbox,
                    cell_size,
                    &rows,
                    gesture.clone(),
                    notify.clone(),
                    pointer.clone(),
                    window,
                );
                window.paint_quad(fill(bounds, rgb(background)));
                let selection = gesture.borrow().selection;
                let mut shaped = glyph_cache.borrow_mut();
                for (y, row) in rows.iter().enumerate() {
                    let row_bounds = cell_bounds(cell_size, y, &(0..cols)) + bounds.origin;
                    if !row_bounds.intersects(&mask) {
                        continue;
                    }
                    let selected_columns = selection.and_then(|selection| selection.columns(y));
                    let highlight = |cell: &Cell| {
                        if selected_columns.as_ref().is_some_and(|selected| {
                            *selected.start() < cell.columns.end
                                && *selected.end() >= cell.columns.start
                        }) {
                            0.45
                        } else if matches[y].iter().any(|found| {
                            found.start < cell.columns.end && found.end > cell.columns.start
                        }) {
                            0.25
                        } else {
                            0.
                        }
                    };

                    let mut cells = row.cells.iter().peekable();
                    while let Some(cell) = cells.next() {
                        let tint = highlight(cell);
                        let mut columns = cell.columns.clone();
                        while let Some(next) = cells.peek() {
                            if next.background != cell.background
                                || next.columns.start != columns.end
                                || highlight(next) != tint
                            {
                                break;
                            }
                            columns.end = next.columns.end;
                            cells.next();
                        }
                        let rect = cell_bounds(cell_size, y, &columns) + bounds.origin;
                        if cell.background != background {
                            window.paint_quad(fill(rect, rgb(cell.background)));
                        }
                        if tint > 0. {
                            window.paint_quad(fill(
                                rect,
                                gpui::Hsla::from(rgb(accent)).opacity(tint),
                            ));
                        }
                    }

                    let shape_font = |bold: bool, italic: bool| {
                        let mut styled = font.clone();
                        if bold {
                            styled.weight = FontWeight::BOLD;
                        }
                        if italic {
                            styled.style = FontStyle::Italic;
                        }
                        styled
                    };
                    window.with_content_mask(
                        Some(gpui::ContentMask { bounds: row_bounds }),
                        |window| {
                            let mut i = 0;
                            while i < row.cells.len() {
                                let cell = &row.cells[i];
                                if cell.invisible || cell.blink && !flash {
                                    i += 1;
                                    continue;
                                }
                                if let Some(first_byte) = ascii_single_byte(cell, &row.text)
                                    && first_byte != b' '
                                {
                                    // Batch contiguous same-style printable ASCII cells
                                    // into one shaped run under the row-level mask,
                                    // anchored to the exact grid advance via `force_width`.
                                    let mut end = i + 1;
                                    let mut last_col_end = cell.columns.end;
                                    while end < row.cells.len() {
                                        let next = &row.cells[end];
                                        if next.invisible
                                            || (next.blink && !flash)
                                            || next.columns.start != last_col_end
                                            || next.bold != cell.bold
                                            || next.italic != cell.italic
                                            || next.foreground != cell.foreground
                                            || ascii_single_byte(next, &row.text).is_none()
                                        {
                                            break;
                                        }
                                        last_col_end = next.columns.end;
                                        end += 1;
                                    }
                                    while end > i + 1
                                        && ascii_single_byte(&row.cells[end - 1], &row.text)
                                            == Some(b' ')
                                    {
                                        end -= 1;
                                    }
                                    let run_cols =
                                        row.cells[i].columns.start..row.cells[end - 1].columns.end;
                                    let run_rect =
                                        cell_bounds(cell_size, y, &run_cols) + bounds.origin;
                                    if run_rect.intersects(&mask) {
                                        for c in &row.cells[i..end] {
                                            let rect = cell_bounds(cell_size, y, &c.columns)
                                                + bounds.origin;
                                            if rect.intersects(&mask) {
                                                decorations(c, rect, window);
                                            }
                                        }
                                        let line = if end == i + 1 {
                                            let glyph = &row.text[cell.bytes.clone()];
                                            let mut shape = cell.shape.borrow_mut();
                                            shape
                                                .get_or_insert_with(|| {
                                                    let key = (
                                                        SharedString::from(glyph.to_owned()),
                                                        cell.bold,
                                                        cell.italic,
                                                        cell.foreground,
                                                    );
                                                    if let Some(cached) = shaped.get(&key) {
                                                        return Rc::clone(cached);
                                                    }
                                                    let line =
                                                        Rc::new(window.text_system().shape_line(
                                                            key.0.clone(),
                                                            font_size,
                                                            &[TextRun {
                                                                len: glyph.len(),
                                                                font: shape_font(
                                                                    cell.bold,
                                                                    cell.italic,
                                                                ),
                                                                color: rgb(cell.foreground).into(),
                                                                background_color: None,
                                                                underline: None,
                                                                strikethrough: None,
                                                            }],
                                                            Some(cell_size.width),
                                                        ));
                                                    if shaped.len() >= MAX_GLYPH_CACHE {
                                                        shaped.clear();
                                                    }
                                                    shaped.insert(key, Rc::clone(&line));
                                                    line
                                                })
                                                .clone()
                                        } else {
                                            let mut run_shapes = row.run_shapes.borrow_mut();
                                            run_shapes
                                                .entry((i, end))
                                                .or_insert_with(|| {
                                                    let run_text =
                                                        &row.text[row.cells[i].bytes.start
                                                            ..row.cells[end - 1].bytes.end];
                                                    Rc::new(window.text_system().shape_line(
                                                        SharedString::from(run_text.to_owned()),
                                                        font_size,
                                                        &[TextRun {
                                                            len: run_text.len(),
                                                            font: shape_font(
                                                                cell.bold,
                                                                cell.italic,
                                                            ),
                                                            color: rgb(cell.foreground).into(),
                                                            background_color: None,
                                                            underline: None,
                                                            strikethrough: None,
                                                        }],
                                                        Some(cell_size.width),
                                                    ))
                                                })
                                                .clone()
                                        };
                                        let _ = line.paint(
                                            run_rect.origin,
                                            cell_size.height,
                                            TextAlign::Left,
                                            None,
                                            window,
                                            cx,
                                        );
                                    }
                                    i = end;
                                    continue;
                                }

                                let glyph = &row.text[cell.bytes.clone()];
                                let rect = cell_bounds(cell_size, y, &cell.columns) + bounds.origin;
                                if !rect.intersects(&mask) {
                                    i += 1;
                                    continue;
                                }
                                decorations(cell, rect, window);
                                if glyph.is_empty() || glyph == " " {
                                    i += 1;
                                    continue;
                                }
                                if !cell.bold
                                    && !cell.italic
                                    && let Some(strokes) = box_strokes(glyph)
                                {
                                    paint_box(rect, strokes, cell.foreground, window);
                                    i += 1;
                                    continue;
                                }
                                // Shape a complete non-ASCII/wide grapheme with fallback,
                                // then anchor and clip it to its grid cell.
                                let mut shape = cell.shape.borrow_mut();
                                let line = shape.get_or_insert_with(|| {
                                    let key = (
                                        SharedString::from(glyph.to_owned()),
                                        cell.bold,
                                        cell.italic,
                                        cell.foreground,
                                    );
                                    if let Some(cached) = shaped.get(&key) {
                                        return Rc::clone(cached);
                                    }
                                    let line = Rc::new(window.text_system().shape_line(
                                        key.0.clone(),
                                        font_size,
                                        &[TextRun {
                                            len: glyph.len(),
                                            font: shape_font(cell.bold, cell.italic),
                                            color: rgb(cell.foreground).into(),
                                            background_color: None,
                                            underline: None,
                                            strikethrough: None,
                                        }],
                                        None,
                                    ));
                                    if shaped.len() >= MAX_GLYPH_CACHE {
                                        shaped.clear();
                                    }
                                    shaped.insert(key, Rc::clone(&line));
                                    line
                                });
                                window.with_content_mask(
                                    Some(gpui::ContentMask { bounds: rect }),
                                    |window| {
                                        let _ = line.paint(
                                            rect.origin,
                                            cell_size.height,
                                            TextAlign::Left,
                                            None,
                                            window,
                                            cx,
                                        );
                                    },
                                );
                                i += 1;
                            }
                        },
                    );

                    if let Some((row, col, shape, color)) =
                        cursor.filter(|(row, _, _, _)| usize::from(*row) == y)
                    {
                        let col = usize::from(col);
                        let rect = cell_bounds(cell_size, usize::from(row), &(col..col + 1))
                            + bounds.origin;
                        let thickness = px(2.);
                        let right = rect.origin.x + rect.size.width - px(1.);
                        let bottom = rect.origin.y + rect.size.height - px(1.);
                        let mut stroke = |origin, size| {
                            window.paint_quad(fill(Bounds { origin, size }, rgb(color)))
                        };
                        match shape {
                            CursorShape::Bar => {
                                stroke(rect.origin, size(thickness, rect.size.height))
                            }
                            CursorShape::Underline => stroke(
                                point(rect.origin.x, bottom - px(1.)),
                                size(rect.size.width, thickness),
                            ),
                            CursorShape::HollowBlock => {
                                stroke(rect.origin, size(rect.size.width, px(1.)));
                                stroke(rect.origin, size(px(1.), rect.size.height));
                                stroke(point(right, rect.origin.y), size(px(1.), rect.size.height));
                                stroke(point(rect.origin.x, bottom), size(rect.size.width, px(1.)));
                            }
                            CursorShape::Block => {}
                        }
                    }
                    for link in &links[y] {
                        let rect = cell_bounds(cell_size, y, &link.columns);
                        window.paint_underline(
                            bounds.origin + rect.origin + point(px(0.), cell_size.height - px(2.)),
                            rect.size.width,
                            &UnderlineStyle {
                                thickness: px(1.),
                                color: Some(rgb(accent).into()),
                                wavy: false,
                            },
                        );
                    }
                }
                if let Some(((row, column), text, foreground)) = &composing {
                    let line = window.text_system().shape_line(
                        text.clone(),
                        font_size,
                        &[TextRun {
                            len: text.len(),
                            font: font.clone(),
                            color: rgb(*foreground).into(),
                            background_color: None,
                            underline: Some(UnderlineStyle {
                                thickness: px(1.),
                                color: Some(rgb(accent).into()),
                                wavy: false,
                            }),
                            strikethrough: None,
                        }],
                        None,
                    );
                    let at = composing_bounds(
                        cell_bounds(
                            cell_size,
                            usize::from(*row),
                            &(usize::from(*column)..usize::from(*column) + 1),
                        ),
                        line.width(),
                        cell_size.width * cols,
                    ) + bounds.origin;
                    window.paint_quad(fill(at, rgb(background)));
                    window.with_content_mask(Some(gpui::ContentMask { bounds: at }), |window| {
                        // A phrase wider than the grid keeps its end, where
                        // the next letter goes, in view.
                        let end = at.origin.x + at.size.width - line.width();
                        let _ = line.paint(
                            point(end, at.origin.y),
                            cell_size.height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    });
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full(),
    )
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn mouse_pointer(
    position: Position,
    modifiers: gpui::Modifiers,
    button: Option<gpui::MouseButton>,
    action: ox_host_web::terminal_protocol::PointerAction,
) -> ox_host_web::terminal_protocol::Pointer {
    use ox_host_web::terminal_protocol::{Pointer, PointerButton};
    Pointer {
        row: position.row as u16,
        column: position.column as u16,
        action,
        button: button.and_then(|button| match button {
            gpui::MouseButton::Left => Some(PointerButton::Left),
            gpui::MouseButton::Middle => Some(PointerButton::Middle),
            gpui::MouseButton::Right => Some(PointerButton::Right),
            _ => None,
        }),
        pressed: button.is_some()
            && !matches!(
                action,
                ox_host_web::terminal_protocol::PointerAction::Release
            ),
        shift: modifiers.shift,
        control: modifiers.control,
        alt: modifiers.alt,
        platform: modifiers.platform,
    }
}

#[allow(clippy::too_many_arguments)]
fn register_selection(
    bounds: Bounds<Pixels>,
    hitbox: gpui::Hitbox,
    cell_size: Size<Pixels>,
    rows: &[Rc<Row>],
    gesture: Rc<RefCell<Gesture>>,
    notify: Rc<impl Fn(&mut App) + 'static>,
    pointer: Option<PointerHandler>,
    window: &mut gpui::Window,
) {
    let row_count = rows.len();
    let col_count = rows.first().map_or(0, |row| row.col_count);
    if row_count == 0 || col_count == 0 {
        return;
    }
    let position = move |point: gpui::Point<Pixels>| {
        let offset = point - bounds.origin;
        Position {
            row: ((f32::from(offset.y) / f32::from(cell_size.height)) as usize).min(row_count - 1),
            column: ((f32::from(offset.x) / f32::from(cell_size.width)) as usize)
                .min(col_count - 1),
        }
    };

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent};
        let down = pointer.clone();
        let motion = pointer.clone();
        let up = pointer;
        let start = gesture.clone();
        let text = rows.to_vec();
        let repaint = notify.clone();
        let down_hitbox = hitbox.clone();
        let motion_hitbox = hitbox.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !down_hitbox.is_hovered(window) {
                return;
            }
            let target = position(event.position);
            if let Some(handle) = down.as_ref().filter(|_| !event.modifiers.shift) {
                let mut gesture = start.borrow_mut();
                if !gesture.reported_buttons.contains(&event.button) {
                    gesture.reported_buttons.push(event.button);
                }
                gesture.suppress_link = true;
                drop(gesture);
                handle(
                    mouse_pointer(
                        target,
                        event.modifiers,
                        Some(event.button),
                        ox_host_web::terminal_protocol::PointerAction::Press,
                    ),
                    cx,
                );
                return;
            }
            if event.button != MouseButton::Left {
                return;
            }
            let mut gesture = start.borrow_mut();
            // A double click takes the word and a triple click the line. A drag from
            // either extends it.
            let unit = match event.click_count {
                2 => Some(word_at(&text, target)),
                3 => Some(line_at(&text, target)),
                _ => None,
            };
            gesture.anchor = Some(unit.unwrap_or(Selection(target, target)));
            gesture.selection = unit;
            gesture.suppress_link = unit.is_some();
            repaint(cx);
        });
        let drag = gesture.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && motion_hitbox.is_hovered(window)
                && let Some(handle) = motion
                    .as_ref()
                    .filter(|_| !event.modifiers.shift && drag.borrow().anchor.is_none())
            {
                handle(
                    mouse_pointer(
                        position(event.position),
                        event.modifiers,
                        event.pressed_button,
                        ox_host_web::terminal_protocol::PointerAction::Motion,
                    ),
                    cx,
                );
                return;
            }
            if phase != DispatchPhase::Capture || event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            let mut gesture = drag.borrow_mut();
            if let Some(Selection(first, last)) = gesture.anchor {
                let target = position(event.position);
                if target != first || gesture.selection.is_some() {
                    gesture.selection = Some(if target < first {
                        Selection(target, last)
                    } else {
                        Selection(first, last.max(target))
                    });
                    gesture.suppress_link = true;
                    notify(cx);
                }
            }
        });
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let reported = {
                let mut gesture = gesture.borrow_mut();
                let buttons = &mut gesture.reported_buttons;
                if let Some(index) = buttons.iter().position(|button| *button == event.button) {
                    buttons.swap_remove(index);
                    true
                } else {
                    false
                }
            };
            if reported && let Some(handle) = &up {
                handle(
                    mouse_pointer(
                        position(event.position),
                        event.modifiers,
                        Some(event.button),
                        ox_host_web::terminal_protocol::PointerAction::Release,
                    ),
                    cx,
                );
            }
            if event.button == MouseButton::Left {
                gesture.borrow_mut().anchor = None;
            }
        });
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        use gpui::{LongPressEvent, TouchPhase};
        let rows = rows.to_vec();
        let _ = pointer;
        window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let mut gesture = gesture.borrow_mut();
            let target = position(event.position);
            match event.phase {
                TouchPhase::Started if hitbox.is_hovered_at(event.position, window) => {
                    let word = word_at(&rows, target);
                    gesture.anchor = Some(word);
                    gesture.selection = Some(word);
                    window.prevent_default();
                    cx.stop_propagation();
                    notify(cx);
                }
                TouchPhase::Moved if gesture.anchor.is_some() => {
                    gesture.selection = gesture.anchor.map(|word| {
                        if target < word.0 {
                            Selection(target, word.1)
                        } else {
                            Selection(word.0, word.1.max(target))
                        }
                    });
                    notify(cx);
                }
                TouchPhase::Ended | TouchPhase::Cancelled if gesture.anchor.is_some() => {
                    gesture.anchor = None;
                    // The selection is final, so its actions can appear.
                    notify(cx);
                }
                _ => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLORS: [u32; 3] = [0xffffff, 0x112233, 0xaabbcc];

    fn prepare(grid: &Grid) -> Display {
        let mut display = Display::default();
        display.prepare(
            grid,
            COLORS,
            &gpui::font("monospace"),
            px(13.),
            size(px(8.25), px(18.)),
            true,
        );
        display
    }

    #[test]
    fn a_word_continues_over_soft_wraps_and_stops_at_blanks() {
        let grid: Grid = serde_json::from_str(
            r#"{"size":[3,4],"cursor":null,"rows":[
                {"w":true,"cells":[{"t":"a"},{},{"t":"/"},{"t":"x"}]},
                {"cells":[{"t":"y"},{"t":"z"},{},{"t":"b"}]},
                {"cells":[{"t":"c"},{},{},{}]}
            ]}"#,
        )
        .unwrap();
        let display = prepare(&grid);
        let at = |row, column| Position { row, column };
        let word = |position| {
            let Selection(start, end) = word_at(&display.rows, position);
            ((start.row, start.column), (end.row, end.column))
        };
        assert_eq!(word(at(0, 3)), ((0, 2), (1, 1)));
        assert_eq!(word(at(1, 0)), ((0, 2), (1, 1)));
        // A blank cell selects only itself, and a hard line break ends a word.
        assert_eq!(word(at(0, 1)), ((0, 1), (0, 1)));
        assert_eq!(word(at(1, 3)), ((1, 3), (1, 3)));
        assert_eq!(word(at(2, 0)), ((2, 0), (2, 0)));
    }

    #[test]
    fn highlighted_matches_use_smart_case() {
        let grid: Grid = serde_json::from_str(
            r#"{"size":[1,5],"cursor":null,"rows":[{"cells":[
                {"t":"Ø"},{"t":"K"},{},{"t":"o"},{"t":"k"}
            ]}]}"#,
        )
        .unwrap();
        let rows = prepare(&grid).rows;
        let found = |query| -> Vec<(usize, usize)> {
            let (_, matches) = annotations(&rows, query);
            matches[0].iter().map(|at| (at.start, at.end)).collect()
        };
        assert_eq!(found("øk"), [(0, 2)]);
        assert_eq!(found("k"), [(1, 2), (4, 5)]);
        assert_eq!(found("K"), [(1, 2)]);
    }

    #[test]
    fn composing_text_stays_inside_the_grid() {
        let cursor = cell_bounds(size(px(10.), px(20.)), 2, &(8..9));
        let fits = composing_bounds(cursor, px(15.), px(100.));
        assert_eq!(fits.origin, point(px(80.), px(40.)));
        let shifted = composing_bounds(cursor, px(50.), px(100.));
        assert_eq!(shifted.origin.x, px(50.));
        let clipped = composing_bounds(cursor, px(400.), px(100.));
        assert_eq!((clipped.origin.x, clipped.size.width), (px(0.), px(100.)));
    }

    #[test]
    fn grid_positions_use_cell_width_after_wide_and_combining_text() {
        let mut grid: Grid = serde_json::from_str(
            r#"{"size":[1,6],"cursor":[0,4],"rows":[{"cells":[
                {"t":"界","w":"d","b":[1,2,3]},{"w":"c"},
                {"t":"é"},{"t":"→","v":true},{"t":"X"},{}
            ]}]}"#,
        )
        .unwrap();
        let cell_size = size(px(8.25), px(18.));
        let display = prepare(&grid);
        let text = &display.rows[0].text;
        let cells = &display.rows[0].cells;
        assert_eq!(cells.len(), 5);
        assert_eq!(
            cell_bounds(cell_size, 0, &cells[0].columns).size.width,
            px(16.5)
        );
        assert_eq!(cells[0].background, 0x010203);
        assert_eq!(&text[cells[1].bytes.clone()], "é");
        assert_eq!(
            cell_bounds(cell_size, 0, &cells[1].columns).origin.x,
            px(16.5)
        );
        assert_eq!(
            cell_bounds(cell_size, 0, &cells[2].columns).origin.x,
            px(24.75)
        );
        assert_eq!(cells[2].background, COLORS[0]);
        assert_eq!(cells[2].foreground, COLORS[1]);
        assert_eq!(&text[cells[3].bytes.clone()], "X");
        let cursor = cell_bounds(cell_size, 0, &cells[3].columns);
        assert_eq!(cursor.origin.x, px(33.));
        assert_eq!(cursor.size.width, px(8.25));
        assert_eq!(cells[3].background, COLORS[2]);
        assert_eq!(cells[3].foreground, COLORS[1]);

        grid.cursor = Some((0, 1));
        let display = prepare(&grid);
        let wide_cursor = &display.rows[0].cells[0];
        assert_eq!(wide_cursor.columns, 0..2);
        assert_eq!(wide_cursor.background, COLORS[2]);
    }

    #[test]
    fn wrapped_link_hit_targets_use_columns_after_wide_text() {
        let grid: Grid = serde_json::from_str(
            r#"{"size":[2,11],"rows":[
                {"w":true,"cells":[{"t":"界","w":"d"},{"w":"c"},{},
                    {"t":"h"},{"t":"t"},{"t":"t"},{"t":"p"},{"t":"s"},{"t":":"},{"t":"/"},{"t":"/"}]},
                {"cells":[{"t":"x"},{"t":"."},{"t":"i"},{"t":"o"},{}]}
            ]}"#,
        )
        .unwrap();
        let display = prepare(&grid);
        let (links, _) = annotations(&display.rows, "");
        let first = &links[0][0];
        let second = &links[1][0];
        assert_eq!(first.url.as_str(), "https://x.io/");
        assert_eq!(first.url, second.url);
        assert_eq!(first.columns, 3..11);
        assert_eq!(second.columns, 0..4);
        let cell_size = size(px(8.25), px(18.));
        let bounds = cell_bounds(cell_size, 1, &second.columns);
        assert_eq!(bounds.origin, point(px(0.), px(18.)));
        assert_eq!(bounds.size.width, px(33.));
    }

    #[test]
    fn terminal_golden_grid_maps_fallback_glyphs_boxes_and_highlights() {
        let grid = serde_json::from_str(
            r#"{"size":[2,8],"rows":[
                {"w":true,"cells":[{"t":"┌"},{"t":"─"},{"t":"┐"},{"t":"界","w":"d"},{"w":"c"},
                    {"t":"👩‍💻","w":"d"},{"w":"c"},{"w":"w"}]},
                {"cells":[{"t":"é","v":true},{"t":"└"},{"t":"─"},{"t":"┘"},{"t":"󰆍"},{},{},{}]}
            ]}"#,
        )
        .unwrap();
        let display = prepare(&grid);
        let golden: Vec<Vec<_>> = display
            .rows
            .iter()
            .map(|row| {
                row.cells
                    .iter()
                    .filter_map(|cell| {
                        let glyph = &row.text[cell.bytes.clone()];
                        (!glyph.trim().is_empty())
                            .then(|| (cell.columns.clone(), glyph, box_strokes(glyph)))
                    })
                    .collect()
            })
            .collect();
        assert_eq!(
            golden,
            [
                vec![
                    (0..1, "┌", Some([false, true, false, true])),
                    (1..2, "─", Some([true, true, false, false])),
                    (2..3, "┐", Some([true, false, false, true])),
                    (3..5, "界", None),
                    (5..7, "👩‍💻", None),
                ],
                vec![
                    (0..1, "é", None),
                    (1..2, "└", Some([false, true, true, false])),
                    (2..3, "─", Some([true, true, false, false])),
                    (3..4, "┘", Some([true, false, true, false])),
                    (4..5, "󰆍", None),
                ],
            ]
        );
        let (_, matches) = annotations(&display.rows, "界👩‍💻é");
        assert!(matches!(matches[0].as_slice(), [range] if range == &(3..7)));
        assert!(matches!(matches[1].as_slice(), [range] if range == &(0..1)));
        let selection = Selection(
            Position { row: 1, column: 0 },
            Position { row: 0, column: 4 },
        );
        assert_eq!(grid.selected_text(selection), "界👩‍💻é");
    }

    #[test]
    fn terminal_row_cache_invalidates_only_changed_rows_until_metrics_change() {
        let mut grid: Grid = serde_json::from_str(
            r#"{"size":[3,2],"cursor":[0,0],"rows":[
                {"cells":[{"t":"A"},{}]}, {"cells":[{"t":"B"},{}]}, {"cells":[{"t":"C"},{}]}
            ]}"#,
        )
        .unwrap();
        let mut display = prepare(&grid);
        let previous = display.rows.clone();
        let font = gpui::font("monospace");
        let metrics = size(px(8.25), px(18.));
        grid.cursor = Some((1, 0));
        display.prepare(&grid, COLORS, &font, px(13.), metrics, true);
        assert!(!Rc::ptr_eq(&display.rows[0], &previous[0]));
        assert!(!Rc::ptr_eq(&display.rows[1], &previous[1]));
        assert!(Rc::ptr_eq(&display.rows[2], &previous[2]));
        let point = Position { row: 2, column: 0 };
        display.gesture.borrow_mut().selection = Some(Selection(point, point));
        display.prepare(&grid, COLORS, &font, px(14.), size(px(9.), px(19.)), true);
        assert!(!Rc::ptr_eq(&display.rows[2], &previous[2]));
        assert_eq!(display.selected_text(&grid).as_deref(), Some("C"));
        grid.rows[2].cells[0].text = "D".into();
        assert_eq!(display.selected_text(&grid), None);
        display.prepare(&grid, COLORS, &font, px(14.), size(px(9.), px(19.)), true);
        assert_eq!(display.gesture.borrow().selection, None);
    }

    #[test]
    fn terminal_row_cache_reuses_shifted_rows_across_scroll() {
        let mut grid: Grid = serde_json::from_str(
            r#"{"size":[4,2],"rows":[
                {"cells":[{"t":"A"},{}]},
                {"cells":[{"t":"B"},{}]},
                {"cells":[{"t":"C"},{}]},
                {"cells":[{"t":"D"},{}]}
            ]}"#,
        )
        .unwrap();
        let mut display = prepare(&grid);
        let previous = display.rows.clone();
        // Simulate scrolling up by 1 line: rows B, C, D shift to indices 0, 1, 2 and E enters at 3.
        grid.rows.remove(0);
        grid.rows
            .push(serde_json::from_str(r#"{"cells":[{"t":"E"},{}]}"#).unwrap());
        let font = gpui::font("monospace");
        let metrics = size(px(8.25), px(18.));
        display.prepare(&grid, COLORS, &font, px(13.), metrics, true);
        assert!(Rc::ptr_eq(&display.rows[0], &previous[1]));
        assert!(Rc::ptr_eq(&display.rows[1], &previous[2]));
        assert!(Rc::ptr_eq(&display.rows[2], &previous[3]));
        assert!(!Rc::ptr_eq(&display.rows[3], &previous[0]));
    }

    #[test]
    fn composer_uses_the_last_complete_shell_interval() {
        use ox_host_web::terminal_protocol::PromptMark;
        let mut grid:Grid=serde_json::from_str(r#"{"size":[4,2],"rows":[{"cells":[{"t":"$"},{}]},{"cells":[{"t":"O"},{"t":"K"}]},{"cells":[{"t":"$"},{}]},{"cells":[{},{}]}]}"#).unwrap();
        let display = prepare(&grid);
        grid.rows[0].prompt = PromptMark::Prompt;
        assert!(display.composer_excerpt(&grid).is_none());
        grid.rows[2].prompt = PromptMark::Prompt;
        assert_eq!(display.composer_excerpt(&grid).as_deref(), Some("OK"));
    }
    #[test]
    fn terminal_selection_preserves_hard_breaks_and_printed_spaces() {
        let grid: Grid = serde_json::from_str(
            r#"{"size":[3,4],"rows":[
                {"cells":[{"t":"A"},{"t":" "},{},{}]},
                {"cells":[{},{},{},{}]},
                {"cells":[{"t":"B"},{},{"t":"C"},{}]}
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            grid.selected_text(Selection(
                Position { row: 0, column: 0 },
                Position { row: 2, column: 2 }
            )),
            "A \n\nB C"
        );
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[test]
    fn double_and_triple_clicks_take_the_word_and_the_wrapped_line() {
        let grid: Grid = serde_json::from_str(
            r#"{"size":[3,4],"cursor":null,"rows":[
                {"w":true,"cells":[{"t":"$"},{},{"t":"/"},{"t":"a"}]},
                {"cells":[{"t":"b"},{},{"t":"c"},{}]},
                {"cells":[{"t":"d"},{},{},{}]}
            ]}"#,
        )
        .unwrap();
        let rows = prepare(&grid).rows;
        let at = |row, column| Position { row, column };
        let text = |selection| grid.selected_text(selection);
        assert_eq!(text(word_at(&rows, at(0, 3))), "/ab");
        assert_eq!(text(word_at(&rows, at(1, 2))), "c");
        assert_eq!(text(line_at(&rows, at(1, 0))), "$ /ab c");
        assert_eq!(text(line_at(&rows, at(2, 3))), "d");
    }
}
