use gpui::{
    App, Bounds, CursorStyle, Font, FontStyle, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Pixels, Role, SharedString, Size, StatefulInteractiveElement, Styled, TextAlign,
    TextRun, UnderlineStyle, canvas, div, fill, point, px, rgb, size,
};
use ox_host_web::terminal_protocol::{CellWidth, Grid, web_links};
use std::{collections::HashMap, ops::Range};

pub(crate) fn cell_advance(cx: &App, font: &Font, font_size: Pixels) -> Pixels {
    cx.text_system()
        .advance(cx.text_system().resolve_font(font), font_size, 'M')
        .map_or(font_size * 0.6, |advance| advance.width)
        .max(px(1.))
}

fn color(value: Option<[u8; 3]>, default: u32) -> u32 {
    value.map_or(default, |[r, g, b]| u32::from_be_bytes([0, r, g, b]))
}

struct Cell {
    columns: Range<usize>,
    bytes: Range<usize>,
    foreground: u32,
    background: u32,
    bold: bool,
    italic: bool,
}

struct Link {
    columns: Range<usize>,
    url: SharedString,
}

#[derive(Default)]
struct Row {
    cells: Vec<Cell>,
    links: Vec<Link>,
}

fn grid_contents(grid: &Grid, [foreground, background, accent]: [u32; 3]) -> (String, Vec<Row>) {
    let mut text = String::new();
    let mut rows = Vec::with_capacity(grid.rows.len());
    for (y, row) in grid.rows.iter().enumerate() {
        let mut cells = Vec::with_capacity(row.cells.len());
        for (x, cell) in row.cells.iter().enumerate() {
            if cell.width == CellWidth::Continuation {
                continue;
            }
            let end = x + if cell.width == CellWidth::Double {
                2
            } else {
                1
            };
            let columns = x..end.min(row.cells.len());
            let caret = grid.cursor.is_some_and(|(row, col)| {
                usize::from(row) == y && columns.contains(&usize::from(col))
            });
            let mut fg = color(cell.foreground, foreground);
            let mut bg = color(cell.background, background);
            if cell.inverse {
                std::mem::swap(&mut fg, &mut bg);
            }
            if caret {
                fg = background;
                bg = accent;
            }
            let start = text.len();
            text.push_str(if cell.text.is_empty() {
                " "
            } else {
                &cell.text
            });
            cells.push(Cell {
                columns,
                bytes: start..text.len(),
                foreground: fg,
                background: bg,
                bold: cell.bold,
                italic: cell.italic,
            });
        }
        if !row.wrapped {
            text.push('\n');
        }
        rows.push(Row {
            cells,
            ..Row::default()
        });
    }
    let links = web_links(&text);
    let mut links = links.iter().peekable();
    for row in &mut rows {
        let Some(last) = row.cells.last() else {
            continue;
        };
        while let Some((range, url)) = links.peek() {
            if range.start >= last.bytes.end {
                break;
            }
            let start = row
                .cells
                .partition_point(|cell| cell.bytes.end <= range.start);
            let end = row
                .cells
                .partition_point(|cell| cell.bytes.start < range.end);
            if start < end {
                row.links.push(Link {
                    columns: row.cells[start].columns.start..row.cells[end - 1].columns.end,
                    url: url.as_str().into(),
                });
            }
            if range.end > last.bytes.end {
                break;
            }
            links.next();
        }
    }
    (text, rows)
}

fn cell_bounds(cells: Size<Pixels>, y: usize, columns: &Range<usize>) -> Bounds<Pixels> {
    Bounds {
        origin: point(cells.width * columns.start, cells.height * y),
        size: size(cells.width * columns.len(), cells.height),
    }
}

pub(crate) fn view(
    grid: &Grid,
    colors: [u32; 3],
    font: Font,
    font_size: Pixels,
    cell_size: Size<Pixels>,
) -> impl IntoElement + use<> {
    let (text, rows) = grid_contents(grid, colors);
    let [_, background, accent] = colors;
    let cols = usize::from(grid.size.1);
    let mut view = div()
        .relative()
        .flex_shrink_0()
        .w(cell_size.width * cols)
        .h(cell_size.height * rows.len());

    for (y, row) in rows.iter().enumerate() {
        for (index, link) in row.links.iter().enumerate() {
            let bounds = cell_bounds(cell_size, y, &link.columns);
            let url = link.url.clone();
            view = view.child(
                div()
                    .id(("terminal-link", y * cols + index))
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .role(Role::Link)
                    .aria_label(url.clone())
                    .cursor(CursorStyle::PointingHand)
                    .on_click(move |_, _, cx| cx.open_url(url.as_str())),
            );
        }
    }

    view.child(
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                let mask = window.content_mask().bounds;
                let mut shapes = HashMap::new();
                for (y, row) in rows.iter().enumerate() {
                    let mut row_bounds = cell_bounds(cell_size, y, &(0..cols));
                    row_bounds.origin += bounds.origin;
                    if !row_bounds.intersects(&mask) {
                        continue;
                    }

                    for (index, cell) in row.cells.iter().enumerate() {
                        if cell.background == background {
                            continue;
                        }
                        // Paint adjacent cells of the same color in one quad.
                        if index > 0
                            && row.cells[index - 1].background == cell.background
                            && row.cells[index - 1].columns.end == cell.columns.start
                        {
                            continue;
                        }
                        let mut columns = cell.columns.clone();
                        for next in &row.cells[index + 1..] {
                            if next.background != cell.background
                                || next.columns.start != columns.end
                            {
                                break;
                            }
                            columns.end = next.columns.end;
                        }
                        let mut rect = cell_bounds(cell_size, y, &columns);
                        rect.origin += bounds.origin;
                        window.paint_quad(fill(rect, rgb(cell.background)));
                    }

                    for cell in &row.cells {
                        let glyph = &text[cell.bytes.clone()];
                        if glyph == " " {
                            continue;
                        }
                        let mut rect = cell_bounds(cell_size, y, &cell.columns);
                        rect.origin += bounds.origin;
                        if !rect.intersects(&mask) {
                            continue;
                        }
                        // Shape a complete grapheme with fallback, then anchor it to its grid cell.
                        let line = shapes
                            .entry((glyph, cell.bold, cell.italic, cell.foreground))
                            .or_insert_with(|| {
                                let mut font = font.clone();
                                if cell.bold {
                                    font.weight = FontWeight::BOLD;
                                }
                                if cell.italic {
                                    font.style = FontStyle::Italic;
                                }
                                window.text_system().shape_line(
                                    glyph.into(),
                                    font_size,
                                    &[TextRun {
                                        len: glyph.len(),
                                        font,
                                        color: rgb(cell.foreground).into(),
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    }],
                                    None,
                                )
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
                    }

                    for link in &row.links {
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
            },
        )
        .size_full(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLORS: [u32; 3] = [0xffffff, 0x112233, 0xaabbcc];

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
        let (text, rows) = grid_contents(&grid, COLORS);
        let cells = &rows[0].cells;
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
        let (_, rows) = grid_contents(&grid, COLORS);
        let wide_cursor = &rows[0].cells[0];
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
        let (_, rows) = grid_contents(&grid, COLORS);
        let first = &rows[0].links[0];
        let second = &rows[1].links[0];
        assert_eq!(first.url.as_str(), "https://x.io/");
        assert_eq!(first.url, second.url);
        assert_eq!(first.columns, 3..11);
        assert_eq!(second.columns, 0..4);
        let cell_size = size(px(8.25), px(18.));
        let bounds = cell_bounds(cell_size, 1, &second.columns);
        assert_eq!(bounds.origin, point(px(0.), px(18.)));
        assert_eq!(bounds.size.width, px(33.));
    }
}
