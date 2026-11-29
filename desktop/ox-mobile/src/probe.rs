use gpui::{
    App, AppContext, Context, Entity, ParentElement as _, Render, Styled as _, Window, div,
};
#[cfg(target_os = "android")]
use gpui::{Focusable as _, Subscription};
#[cfg(target_os = "android")]
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use gpui_component::{
    IndexPath,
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
    #[cfg(target_os = "android")]
    input: Entity<TextareaState>,
    list: Entity<ListState<Fixtures>>,
    #[cfg(target_os = "android")]
    _input_subscription: Subscription,
}

impl Probe {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        #[cfg(target_os = "android")]
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 4)
                .placeholder("Type, dictate or paste a prompt")
        });
        #[cfg(target_os = "android")]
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
            #[cfg(target_os = "android")]
            input,
            list,
            #[cfg(target_os = "android")]
            _input_subscription: input_subscription,
        }
    }
}

impl Render for Probe {
    fn render(&mut self, _: &mut Window, _cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let view = div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .gap_2()
            .p_3()
            .child(div().flex_1().min_h_0().child(List::new(&self.list)));
        #[cfg(target_os = "android")]
        let view = view.child(crate::keyboard_on_tap(
            Textarea::new(&self.input),
            self.input.read(_cx).focus_handle(_cx),
        ));
        view
    }
}
