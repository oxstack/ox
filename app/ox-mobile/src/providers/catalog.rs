//! One explicit catalog read for a saved provider and its reviewed endpoint.
use ox_desk_core::settings_protocol::Request;
use std::collections::BTreeMap;

const MAX_REPORTED_IDS: usize = 1024;
const MAX_ID_BYTES: usize = 200;

#[derive(Clone, PartialEq, Eq)]
struct Target {
    id: String,
    revision: String,
    endpoint: String,
}

impl Target {
    fn new(id: &str, revision: &str, endpoints: &BTreeMap<String, String>) -> Option<Self> {
        let endpoint = endpoints.get(id)?;
        let url = url::Url::parse(endpoint).ok()?;
        if revision.is_empty()
            || !matches!(url.scheme(), "https" | "http")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.as_str() != endpoint
        {
            return None;
        }
        Some(Self {
            id: id.to_owned(),
            revision: revision.to_owned(),
            endpoint: endpoint.clone(),
        })
    }

    fn request(&self) -> Request {
        Request::DiscoverProviderModels {
            id: self.id.clone(),
            revision: self.revision.clone(),
            expected_catalog_endpoint: self.endpoint.clone(),
        }
    }
}

fn reported_ids(reply: serde_json::Value) -> Option<Vec<String>> {
    let ids = serde_json::from_value::<Vec<String>>(reply).ok()?;
    (ids.len() <= MAX_REPORTED_IDS
        && ids.iter().all(|id| {
            !id.is_empty()
                && id.len() <= MAX_ID_BYTES
                && !id.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        }))
    .then_some(ids)
}

/// Positions of the reported IDs that contain every word of the filter.
fn matching(ids: &[String], filter: &str) -> Vec<usize> {
    let filter = filter.to_lowercase();
    let words: Vec<_> = filter.split_whitespace().collect();
    ids.iter()
        .enumerate()
        .filter(|(_, id)| {
            let id = id.to_lowercase();
            words.iter().all(|word| id.contains(word))
        })
        .map(|(index, _)| index)
        .collect()
}

#[cfg(any(target_os = "ios", target_os = "android"))]
mod native {
    use super::{Target, matching, reported_ids};
    use crate::arcade::{self, Palette};
    use crate::keyboard_on_tap;
    use crate::mobile::keyboard;
    use crate::mobile::scroll_rows::mobile_list;
    use crate::providers::{ProviderView, Providers, button, column};
    use gpui::{
        AnyElement, App, AppContext as _, Context, Entity, Focusable as _, IntoElement as _,
        ListAlignment, ListState, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
        Subscription, Task, WeakEntity, Window, div, prelude::FluentBuilder as _, px, rgb,
    };
    use gpui_component::{
        ActiveTheme as _, Disableable as _,
        button::Button,
        input::{Input, InputEvent, InputState},
    };
    use ox_host_web::client::{self, PairedClient};
    use std::io;

    enum ResultView {
        Empty,
        Ids(Vec<String>),
        Failed,
    }

    pub(in crate::providers) struct Screen {
        owner: WeakEntity<Providers>,
        client: PairedClient,
        target: Target,
        list: ListState,
        request: Option<Task<()>>,
        result: Option<ResultView>,
        filter: Entity<InputState>,
        /// Positions in the reported IDs that the filter leaves on the list.
        shown: Vec<usize>,
        _filter_events: Subscription,
    }

    impl Providers {
        fn catalog_target(&self, id: &str) -> Option<Target> {
            if self.busy
                || !self.loaded
                || !self.registry_readable
                || self.model_editor.is_some()
                || self.provider_editor.is_some()
                || self.legacy_editor.is_some()
                || !self.rows.iter().any(|provider| provider.id == id)
            {
                return None;
            }
            Target::new(id, &self.revision, &self.catalog_endpoints)
        }

        pub(in crate::providers) fn catalog_entry(
            &self,
            provider: &ProviderView,
            cx: &mut Context<Self>,
        ) -> Option<Button> {
            let target = self.catalog_target(&provider.id)?;
            Some(
                button(format!("provider-catalog-{}", target.id), "Model catalog")
                    .accessibility_label(format!("Model catalog for {}", target.id))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if view.catalog.is_some()
                            || view.catalog_target(&target.id).as_ref() != Some(&target)
                        {
                            return;
                        }
                        let owner = cx.weak_entity();
                        let client = view.client.clone();
                        let target = target.clone();
                        view.catalog =
                            Some(cx.new(|cx| Screen::new(owner, client, target, window, cx)));
                        window.blur(cx);
                        cx.notify();
                    })),
            )
        }
    }

    impl Screen {
        fn new(
            owner: WeakEntity<Providers>,
            client: PairedClient,
            target: Target,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> Self {
            let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter models"));
            let filter_events = cx.subscribe_in(&filter, window, |view, _, event, window, cx| {
                keyboard(event, window, cx);
                if matches!(event, InputEvent::Change) {
                    view.show_matches(cx);
                }
                cx.notify();
            });
            Self {
                owner,
                client,
                target,
                list: ListState::new(1, ListAlignment::Top, px(350.)),
                request: None,
                result: None,
                filter,
                shown: Vec::new(),
                _filter_events: filter_events,
            }
        }

        fn show_matches(&mut self, cx: &Context<Self>) {
            self.shown = match &self.result {
                Some(ResultView::Ids(ids)) => matching(ids, &self.filter.read(cx).value()),
                _ => Vec::new(),
            };
            self.list.reset(1 + self.shown.len());
        }

        fn is_current(&self, cx: &Context<Self>) -> bool {
            self.owner.upgrade().is_some_and(|owner| {
                let owner = owner.read(cx);
                owner.catalog.as_ref().map(Entity::entity_id) == Some(cx.entity().entity_id())
                    && owner.catalog_target(&self.target.id).as_ref() == Some(&self.target)
            })
        }

        fn back(&self, cx: &mut Context<Self>) {
            let screen = cx.entity().entity_id();
            let _ = self.owner.update(cx, |owner, cx| {
                if owner.catalog.as_ref().map(Entity::entity_id) == Some(screen) {
                    owner.catalog = None;
                    cx.notify();
                }
            });
        }

        fn discover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            if self.request.is_some() || !self.is_current(cx) {
                return;
            }
            self.result = None;
            self.show_matches(cx);
            let request = self.target.request();
            let client = self.client.clone();
            let lookup = cx.background_spawn(async move {
                let runtime = client::runtime()?;
                let request = serde_json::to_value(request).map_err(io::Error::other)?;
                let reply = runtime.block_on(client.settings(request))?;
                reported_ids(reply)
                    .ok_or_else(|| io::Error::other("Unexpected model catalog reply"))
            });
            self.request = Some(cx.spawn_in(window, async move |view, cx| {
                let result = lookup.await;
                let _ = view.update_in(cx, |this, _, cx| {
                    if !this.is_current(cx) {
                        return;
                    }
                    this.request = None;
                    this.result = Some(match result {
                        Ok(ids) if ids.is_empty() => ResultView::Empty,
                        Ok(ids) => ResultView::Ids(ids),
                        Err(_) => ResultView::Failed,
                    });
                    this.show_matches(cx);
                    cx.notify();
                });
            }));
            cx.notify();
        }

        fn row(&self, index: usize, screen: &Entity<Self>, cx: &App) -> AnyElement {
            if index > 0 {
                if let Some(ResultView::Ids(ids)) = &self.result
                    && let Some(id) = self
                        .shown
                        .get(index - 1)
                        .and_then(|&position| ids.get(position))
                {
                    return self.model_row(index, id, cx);
                }
                return div().into_any_element();
            }
            let discover = screen.downgrade();
            let dismiss_error = screen.downgrade();
            let loading = self.request.is_some();
            let palette = Palette::get(cx);
            let failed = matches!(self.result, Some(ResultView::Failed));
            let status = match &self.result {
                Some(ResultView::Empty) => Some("No models reported.".to_owned()),
                Some(ResultView::Ids(ids)) if self.shown.is_empty() => {
                    Some(format!("No match in {} reported models.", ids.len()))
                }
                Some(ResultView::Ids(ids)) => Some(format!(
                    "{} of {} reported models. Tap one to add it to this provider.",
                    self.shown.len(),
                    ids.len()
                )),
                Some(ResultView::Failed) => Some(
                    "Could not discover models. Check the connection or refresh Providers before trying again."
                        .to_owned(),
                ),
                None => None,
            };
            column()
                .pb_2()
                .child(
                    div()
                        .text_sm()
                        .child(format!("Provider: {}", self.target.id)),
                )
                .child(wrapped(self.target.endpoint.clone(), cx))
                .child(
                    arcade::primary_keycap(
                        button(
                            "discover-provider-models",
                            if loading {
                                "Discovering…"
                            } else {
                                "Discover models"
                            },
                        )
                        .w_full(),
                        palette,
                    )
                    .disabled(loading)
                    .on_click(move |_, window, cx| {
                        let _ = discover.update(cx, |view, cx| view.discover(window, cx));
                    }),
                )
                .children(status.map(|text| {
                    if failed {
                        arcade::banner_dismiss(
                            palette,
                            crate::arcade::Tone::Error,
                            "DISCOVERY ERROR",
                            text,
                            "dismiss-provider-catalog-error",
                            move |_, _, cx| {
                                let _ = dismiss_error.update(cx, |view, cx| {
                                    view.result = None;
                                    view.list.reset(1);
                                    cx.notify();
                                });
                            },
                            cx,
                        )
                    } else {
                        div()
                            .text_sm()
                            .whitespace_normal()
                            .text_color(rgb(palette.muted))
                            .child(text)
                    }
                }))
                .into_any_element()
        }
    }

    impl Screen {
        fn model_row(&self, index: usize, id: &str, cx: &App) -> AnyElement {
            let palette = Palette::get(cx);
            let saved = self
                .owner
                .upgrade()
                .is_some_and(|owner| owner.read(cx).has_static_model(&self.target.id, id));
            let (owner, target, model) = (self.owner.clone(), self.target.clone(), id.to_owned());
            div()
                .pb_2()
                .child(
                    arcade::tappable_card(("reported-model", index), palette, false)
                        .on_click(move |_, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            let _ = owner.update(cx, |view, cx| {
                                view.open_reported_model(
                                    &target.id,
                                    &target.revision,
                                    &model,
                                    window,
                                    cx,
                                );
                            });
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(wrapped(id.to_owned(), cx).flex_1())
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_sm()
                                        .text_color(rgb(palette.accent))
                                        .child(if saved { "Edit" } else { "Add" }),
                                ),
                        ),
                )
                .into_any_element()
        }
    }

    fn wrapped(text: String, cx: &App) -> gpui::Div {
        div()
            .w_full()
            .min_w_0()
            .text_sm()
            .whitespace_normal()
            .font_family(cx.theme().mono_font_family.clone())
            .child(text)
    }

    impl gpui::Render for Screen {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
            let screen = cx.weak_entity();
            let palette = Palette::get(cx);
            column()
                .min_h_0()
                .flex_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(arcade::section_rule(
                            palette,
                            "MODEL CATALOG",
                            cx,
                        )))
                        .child(
                            button("close-model-catalog", "Close")
                                .on_click(cx.listener(|view, _, _, cx| view.back(cx))),
                        ),
                )
                .when(matches!(self.result, Some(ResultView::Ids(_))), |view| {
                    view.child(keyboard_on_tap(
                        Input::new(&self.filter).min_h(px(arcade::TOUCH_TARGET)),
                        self.filter.read(cx).focus_handle(cx),
                    ))
                })
                .child(mobile_list(self.list.clone(), move |index, _, cx| {
                    screen.upgrade().map_or_else(
                        || div().into_any_element(),
                        |screen| screen.read(cx).row(index, &screen, cx),
                    )
                }))
        }
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(super) use native::Screen;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_exact_advertised_endpoint_and_revision_form_a_discovery_request() {
        let endpoint = "https://example.test/v1/models/user?output_modalities=text";
        let endpoints = BTreeMap::from([("saved".to_owned(), endpoint.to_owned())]);
        assert!(Target::new("saved", "r1", &BTreeMap::new()).is_none());
        assert!(Target::new("other", "r1", &endpoints).is_none());
        assert!(Target::new("saved", "", &endpoints).is_none());
        let target = Target::new("saved", "r1", &endpoints).unwrap();
        assert!(Target::new("saved", "r2", &endpoints).as_ref() != Some(&target));
        assert_eq!(
            serde_json::to_value(target.request()).unwrap(),
            json!({
                "action": "discover_provider_models",
                "id": "saved",
                "revision": "r1",
                "expected_catalog_endpoint": endpoint,
            })
        );
        for malformed in [
            "",
            "file:///private",
            "https://user:secret@example.test/catalog",
            "https://example.test/catalog#fragment",
        ] {
            let endpoints = BTreeMap::from([("saved".to_owned(), malformed.to_owned())]);
            assert!(Target::new("saved", "r1", &endpoints).is_none());
        }
    }

    #[test]
    fn the_filter_keeps_ids_with_every_word_in_any_case() {
        let ids = ["openai/GPT-5", "openai/gpt-5-mini", "qwen/qwen3-coder"].map(str::to_owned);
        assert_eq!(matching(&ids, " "), [0, 1, 2]);
        assert_eq!(matching(&ids, "gpt"), [0, 1]);
        assert_eq!(matching(&ids, "mini OPENAI"), [1]);
        assert!(matching(&ids, "claude").is_empty());
    }

    #[test]
    fn discovery_accepts_only_a_bounded_list_of_reported_ids() {
        assert_eq!(reported_ids(json!([])), Some(vec![]));
        assert_eq!(
            reported_ids(json!(["vendor/model", "model:preview"])),
            Some(vec!["vendor/model".into(), "model:preview".into()])
        );
        for malformed in [
            json!(3),
            json!({"models":[]}),
            json!([""]),
            json!(["with\nnewline"]),
            json!(["a".repeat(MAX_ID_BYTES + 1)]),
            json!(vec!["model"; MAX_REPORTED_IDS + 1]),
        ] {
            assert!(reported_ids(malformed).is_none());
        }
    }
}
