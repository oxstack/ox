//! Plain text the reader can select, drawn exactly as written.
use crate::literal_text;
use gpui::{
    App, Hsla, IntoElement, ParentElement as _, RenderOnce, SharedString, StyleRefinement,
    Styled as _, Window, div, px, transparent_black,
};
use gpui_component::text::{TextView, TextViewStyle};

/// Text views carry the phone's selection handles and Copy menu, and share one
/// reading order with the replies around them. `gpui_base::SelectableText` has
/// neither: a long press only highlights it.
#[derive(IntoElement)]
pub(crate) struct LiteralText {
    id: SharedString,
    text: SharedString,
}

pub(crate) fn selectable(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
) -> LiteralText {
    LiteralText {
        id: id.into(),
        text: text.into(),
    }
}

impl RenderOnce for LiteralText {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        // A text view styles fenced text as a code card. This is the text of
        // the element around it.
        let text = window.text_style();
        let clear: Hsla = transparent_black();
        let block = StyleRefinement::default()
            .p_0()
            .border_0()
            .bg(clear)
            .font_family(text.font_family)
            .text_size(text.font_size)
            .line_height(text.line_height)
            .text_color(text.color);
        let style = TextViewStyle::default().code_block(block);
        div().w_full().min_w_0().min_h(px(1.)).children(
            literal_text::blocks(&self.text)
                .into_iter()
                .enumerate()
                .map(|(index, source)| {
                    TextView::markdown(SharedString::from(format!("{}-{index}", self.id)), source)
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .style(style.clone())
                }),
        )
    }
}
