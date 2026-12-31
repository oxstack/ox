use super::{Mobile, Screen, SessionOpen};
use crate::{
    arcade::{self, Palette, Tone},
    linked_worker_open::{self, Parent, Target},
    move_open, remote, route_picker,
};
use flume::Receiver;
use gpui::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder, px, rgb,
};
use ox_desk_core::{links::LinkEvent, origin::LinkedWorkerSummary, store::Connection};
use ox_host_web::client::PairedClient;
use uuid::Uuid;

const UNAVAILABLE: &str = "Could not open this worker on its linked host.";
const PAIR: &str = "Pair this phone with the worker host before opening the conversation.";

#[derive(Clone)]
struct Source {
    pairing: String,
    identity: String,
    parent: Parent,
}

#[derive(Clone)]
pub(super) struct Opening {
    id: Uuid,
    source: Source,
    pub target: Target,
    origin: String,
    saved: remote::MovePairing,
}

impl Opening {
    pub fn subscribe(&self) -> std::io::Result<remote::VerifiedSession> {
        remote::subscribe_worker(&self.source.parent, &self.target, &self.origin, &self.saved)
    }
}

impl Mobile {
    /// Only a worker with the existing verified opening path gets a disclosure.
    pub(super) fn linked_worker_row(
        &self,
        worker: &LinkedWorkerSummary,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let palette = Palette::get(cx);
        let title = worker
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("Worker");
        let route =
            route_picker::conversation_model_label(&worker.route, worker.actual_model.as_deref());
        let active = ox_desk_core::worker_roster::linked_active(&worker.status);
        let open = Target::read(worker)
            .zip(self.linked_worker_source())
            .filter(|(target, source)| source.parent.host != target.host);
        let badge = match worker.status.as_str() {
            "waiting_for_operator" => Some((Tone::Warning, "NEEDS YOU")),
            "running" => Some((Tone::Success, "LIVE")),
            _ => None,
        };
        let mut meta = format!("{route} · #{}", worker.job);
        if badge.is_none() {
            meta = format!("{} · {meta}", worker.status_label());
        }
        let body = div()
            .flex()
            .flex_col()
            .min_w_0()
            .min_h(px(arcade::TOUCH_TARGET))
            .flex_shrink_0()
            .justify_center()
            .px(px(12.))
            .py(px(5.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(arcade::cartridge(
                        palette,
                        arcade::cartridge_for_route(&worker.route),
                        active,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.fg))
                            .child(title.to_owned()),
                    )
                    .when_some(badge, |row, (tone, label)| {
                        row.child(arcade::status_pill(palette, tone, label, cx))
                    })
                    .when(open.is_some(), |row| {
                        row.child(div().text_color(rgb(palette.muted)).child("›"))
                    }),
            )
            .child(
                div()
                    .pl(px(22.))
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .min_w_0()
                    .truncate()
                    .child(meta),
            );
        let Some((target, source)) = open else {
            return body.into_any_element();
        };
        body.id(SharedString::from(format!(
            "open-linked-worker-{}-{}",
            target.host, target.job
        )))
        .active(move |style| style.bg(rgb(arcade::pressed_card_bg(palette))))
        .aria_label(format!(
            "Open worker {title} on {}, {}, job {}",
            worker.name,
            worker.status_label(),
            worker.job
        ))
        .on_click(cx.listener(move |app, _, window, cx| {
            app.open_linked_worker(&source, target.clone(), window, cx);
        }))
        .into_any_element()
    }

    pub(super) fn take_over_linked(
        &mut self,
        worker: &LinkedWorkerSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((target, source)) = Target::read(worker).zip(self.linked_worker_source())
            && source.parent.host != target.host
        {
            self.open_linked_worker(&source, target, window, cx)
        }
    }
    fn linked_worker_source(&self) -> Option<Source> {
        let session = self.session.as_ref()?;
        let scope = self.scope.as_ref()?;
        if self.screen != Screen::LinkedWorkers
            || !self.linked_workers_current()
            || session.store.state() != &Connection::Ready
            || session.store.profile().project.as_os_str() != scope.project.as_os_str()
            || session.store.profile().route != scope.route
        {
            return None;
        }
        Some(Source {
            pairing: self.pairing.clone()?,
            identity: self.client.as_ref()?.local_pairing_id().to_owned(),
            parent: Parent {
                host: linked_worker_open::host_id(session.host_id.as_deref()?)?,
                scope: scope.clone(),
                thread: self.owner()?.to_owned(),
            },
        })
    }

    fn linked_worker_current(&self, source: &Source, target: &Target) -> bool {
        self.linked_worker_source().is_some_and(|current| {
            current.pairing == source.pairing
                && current.identity == source.identity
                && current.parent.host == source.parent.host
                && current.parent.thread == source.parent.thread
                && move_open::same_scope(&current.parent.scope, &source.parent.scope)
        }) && target.still_listed(&self.linked_workers())
    }

    fn open_linked_worker(
        &mut self,
        rendered: &Source,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.linked_worker_current(rendered, &target) {
            return;
        }
        let Some((client, source)) = self.client.clone().zip(self.linked_worker_source()) else {
            return;
        };
        let id = Uuid::new_v4();
        let source_origin = self.origin.clone();
        self.linked_worker_request = Some(id);
        self.busy = true;
        self.notice = None;
        self.error = None;
        let pending_source = source.clone();
        let pending_target = target.clone();
        let lookup = cx.background_spawn(async move {
            let origin = remote::worker_link_origin(&client, &target).map_err(|_| UNAVAILABLE)?;
            if origin == source_origin {
                return Err(UNAVAILABLE);
            }
            let saved = remote::move_pairing(&origin)
                .map_err(|_| UNAVAILABLE)?
                .ok_or(PAIR)?;
            Ok(Opening {
                id,
                source,
                target,
                origin,
                saved,
            })
        });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = lookup.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.linked_worker_request != Some(id) {
                    return;
                }
                app.busy = false;
                if app.linked_worker_current(&pending_source, &pending_target) {
                    match result {
                        Ok(opening) => {
                            app.connect(
                                opening.target.scope.clone(),
                                SessionOpen::LinkedWorker(Box::new(opening)),
                                window,
                                cx,
                            );
                            return;
                        }
                        Err(message) => app.error = Some(message.into()),
                    }
                }
                app.linked_worker_request = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn cancel_linked_worker_open(&mut self) {
        if self.linked_worker_request.take().is_some() {
            self.busy = false;
            self.request = None;
        }
    }

    pub(super) fn finish_linked_worker_open(&mut self, opening: &Opening) -> bool {
        if self.linked_worker_request != Some(opening.id) {
            return false;
        }
        self.linked_worker_request = None;
        self.busy = false;
        self.linked_worker_current(&opening.source, &opening.target)
    }

    pub(super) fn linked_worker_unavailable(&mut self, cx: &mut Context<Self>) {
        self.error = Some(UNAVAILABLE.into());
        cx.notify();
    }

    pub(super) fn adopt_linked_worker(
        &mut self,
        opening: &Opening,
        remote: (PairedClient, remote::Directory),
        (session, incoming): (&mut remote::Session, &Receiver<LinkEvent>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<LinkEvent> {
        if !opening.saved.still_saved(&opening.origin) {
            return None;
        }
        let first = incoming.try_recv().ok()?;
        if !opening
            .target
            .select(&opening.source.parent, &first, &mut session.store)
        {
            return None;
        }
        let (client, directory) = remote;
        self.adopt_host(
            opening.saved.pairing.clone(),
            opening.origin.clone(),
            client,
            opening.saved.identity.clone(),
            window,
            cx,
        );
        self.temporary_host = true;
        self.project = Some(opening.target.scope.project.clone());
        self.directory = directory;
        Some(first)
    }
}
