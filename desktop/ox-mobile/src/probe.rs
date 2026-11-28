use gpui::{
    App, AppContext, Context, Entity, Focusable as _, ParentElement as _, Render, Styled as _,
    Subscription, Window, div,
};
use gpui_component::{
    IndexPath,
    input::{InputEvent, Textarea, TextareaState},
    list::{List, ListDelegate, ListItem, ListState},
};
use ox_desk_core::transcript::item::Item;

struct Fixtures {
    messages: Vec<Item>,
    selected: Option<IndexPath>,
}

impl ListDelegate for Fixtures {
    type Item = ListItem;

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.messages.len()
    }

    fn set_selected_index(
        &mut self,
        selected: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) {
        self.selected = selected;
    }

    fn render_item(
        &mut self,
        index: IndexPath,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let Item::AgentMessage { text, .. } = self.messages.get(index.row)? else {
            return None;
        };
        let label = text.clone();
        Some(
            ListItem::new(index.row)
                .selected(self.selected == Some(index))
                .accessibility_label(label.clone())
                .child(label),
        )
    }
}

pub(crate) struct Probe {
    input: Entity<TextareaState>,
    list: Entity<ListState<Fixtures>>,
    _input_subscription: Subscription,
}

impl Probe {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 4)
                .placeholder("Type, dictate or paste a prompt")
        });
        let input_subscription = cx.subscribe_in(&input, window, |_, _, event, _, _| match event {
            InputEvent::Focus => gpui_mobile::show_keyboard(),
            InputEvent::Blur => gpui_mobile::hide_keyboard(),
            _ => {}
        });
        let messages = (1..=240)
            .map(|number| Item::AgentMessage {
                text: format!("Fixture message {number} · 验证 👩🏽‍💻"),
                is_update: false,
            })
            .collect();
        let list = cx.new(|cx| {
            ListState::new(
                Fixtures {
                    messages,
                    selected: None,
                },
                window,
                cx,
            )
            .searchable(false)
        });
        Self {
            input,
            list,
            _input_subscription: input_subscription,
        }
    }
}

impl Render for Probe {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .gap_2()
            .p_3()
            .child(div().flex_1().min_h_0().child(List::new(&self.list)))
            .child(crate::keyboard_on_tap(
                Textarea::new(&self.input),
                self.input.read(cx).focus_handle(cx),
            ))
    }
}
