use crate::appearance::Palette;
use gpui::{
    AnyElement, ElementId, FontStyle, FontWeight, HighlightStyle, InteractiveText, IntoElement,
    StyledText, UnderlineStyle, px, rgb,
};
use std::ops::Range;

fn color(value: Option<[u8; 3]>, default: u32) -> u32 {
    value.map_or(default, |[r, g, b]| u32::from_be_bytes([0, r, g, b]))
}

pub(super) fn linked_text(id: impl Into<ElementId>, text: String, p: Palette) -> AnyElement {
    let links = ox_host_web::terminal_protocol::web_links(&text);
    render_text(id, text, Vec::new(), links, p)
}

fn render_text(
    id: impl Into<ElementId>,
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    links: Vec<(Range<usize>, String)>,
    p: Palette,
) -> AnyElement {
    let (ranges, urls): (Vec<_>, Vec<_>) = links.into_iter().unzip();
    let link_styles = ranges.iter().cloned().map(|range| {
        (
            range,
            HighlightStyle {
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(rgb(p.accent).into()),
                    wavy: false,
                }),
                ..Default::default()
            },
        )
    });
    let text =
        StyledText::new(text).with_highlights(gpui::combine_highlights(highlights, link_styles));
    if urls.is_empty() {
        return text.into_any_element();
    }
    InteractiveText::new(id, text)
        .on_click(ranges, move |index, _, cx| {
            cx.open_url(urls[index].as_str())
        })
        .into_any_element()
}

pub(super) fn rows(grid: &ox_pty::Grid, p: Palette) -> Vec<AnyElement> {
    let mut visible_text = String::new();
    let rows: Vec<_> = grid
        .rows
        .iter()
        .enumerate()
        .map(|(y, row)| {
            let mut text = String::new();
            let mut ranges: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
            for (x, cell) in row.cells.iter().enumerate() {
                if cell.width == ox_pty::CellWidth::Continuation {
                    continue;
                }
                let caret = grid.cursor == Some((y as u16, x as u16));
                let mut fg = color(cell.foreground, p.fg);
                let mut bg = color(cell.background, p.bg);
                if cell.inverse {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if caret {
                    fg = p.bg;
                    bg = p.accent;
                }
                let start = text.len();
                text.push_str(if cell.text.is_empty() {
                    " "
                } else {
                    &cell.text
                });
                let style = HighlightStyle {
                    color: (fg != p.fg).then(|| rgb(fg).into()),
                    background_color: (bg != p.bg).then(|| rgb(bg).into()),
                    font_weight: cell.bold.then_some(FontWeight::BOLD),
                    font_style: cell.italic.then_some(FontStyle::Italic),
                    ..Default::default()
                };
                if style == HighlightStyle::default() {
                    continue;
                }
                if let Some((r, prev)) = ranges.last_mut()
                    && *prev == style
                    && r.end == start
                {
                    r.end = text.len();
                } else {
                    ranges.push((start..text.len(), style));
                }
            }
            let start = visible_text.len();
            visible_text.push_str(&text);
            if !row.wrapped {
                visible_text.push('\n');
            }
            (start, text, ranges)
        })
        .collect();
    let links = ox_host_web::terminal_protocol::web_links(&visible_text);
    rows.into_iter()
        .enumerate()
        .map(|(y, (start, text, highlights))| {
            let row_links = links
                .iter()
                .filter_map(|(range, url)| {
                    let from = range.start.max(start);
                    let to = range.end.min(start + text.len());
                    (from < to).then(|| (from - start..to - start, url.clone()))
                })
                .collect();
            render_text(("terminal-row", y), text, highlights, row_links, p)
        })
        .collect()
}
