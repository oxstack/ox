#[cfg(target_os = "ios")]
use crate::ios_composer;
use crate::{
    catalog, key_transfer, keyboard_on_tap,
    probe::Probe,
    remote::{self, Directory, Folders, Session},
    updates,
};
use gpui::{
    AnyElement, AppContext, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ListAlignment, ListState, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, list,
    prelude::FluentBuilder, px, relative,
};
#[cfg(target_os = "android")]
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
    text::TextView,
};
use ox_desk_core::{
    actions::Action,
    asks::{choice_selected, toggle_choice},
    host_protocol::Scope,
    runtime::RequestId,
    store::{Connection, Store, replica::ReplicaDrafts},
    transcript::{Row, item::Item},
};
use ox_host_web::client::{self, PairedClient};
use std::{
    collections::{BTreeSet, HashMap},
    io,
    path::PathBuf,
    time::Instant,
};

const SIGN_IN_TO_RUNTIME: &str = "Sign in to this runtime on the OX host, then reconnect.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Pair,
    Projects,
    Folders,
    Routes,
    Catalog,
    Sessions,
    Conversation,
    Settings,
    KeyTransfer,
    Updates,
    InputTest,
}

#[cfg(target_os = "ios")]
#[derive(PartialEq, Eq)]
enum ComposerOwner {
    Hidden,
    Probe,
    Conversation(Option<Scope>, Option<String>),
}

#[derive(Clone, PartialEq, Eq)]
struct ReviewedAsk {
    id: RequestId,
    token: String,
}

/// Key transfer review and explicit send state.
///
/// One request is outstanding at a time. `generation` is bumped whenever the
/// screen, the selected destination or the paired host changes, so a reply
/// that describes anything else is dropped instead of shown.
///
/// `chosen` holds only names and scopes copied from `review`; it is cleared
/// whenever a new review arrives. `sending` blocks a second tap while one send
/// is out. A send that errors, and a send the host confirmed, both set `stale`
/// because neither leaves revisions that can authorize another send: an error
/// may hide a write that reached the host, and a confirmed write changes the
/// destination. The screen then refuses to send until a fresh review is read.
#[derive(Default)]
struct KeyTransferState {
    destinations: Option<Vec<key_transfer::Destination>>,
    destinations_error: Option<String>,
    selected: Option<key_transfer::Destination>,
    review: Option<key_transfer::Review>,
    review_error: Option<String>,
    chosen: BTreeSet<key_transfer::Selection>,
    /// The pairing epoch `review` was read under, rechecked before a send.
    review_epoch: u64,
    /// The host's confirmed reply and the request size it answered.
    receipt: Option<(key_transfer::Receipt, usize)>,
    /// A send that the phone could not confirm. The review stays stale.
    send_error: Option<String>,
    /// The review can no longer authorize a send.
    stale: bool,
    busy: bool,
    sending: bool,
    generation: u64,
    request: Option<Task<()>>,
}

impl KeyTransferState {
    fn cancel(&mut self) {
        self.request = None;
        self.busy = false;
        // Dropping the task abandons a send whose outcome is unknown. It is
        // never replayed; returning to the screen reads a fresh review.
        self.sending = false;
        self.generation = self.generation.wrapping_add(1);
    }

    fn reset(&mut self) {
        self.cancel();
        self.destinations = None;
        self.destinations_error = None;
        self.selected = None;
        self.review = None;
        self.review_error = None;
        self.chosen.clear();
        self.review_epoch = 0;
        self.receipt = None;
        self.send_error = None;
        self.stale = false;
    }
}

pub(crate) struct Mobile {
    screen: Screen,
    before_test: Screen,
    probe: Option<Entity<Probe>>,
    pub(crate) catalog: catalog::Catalog,
    address: Entity<InputState>,
    code: Entity<InputState>,
    #[cfg(target_os = "android")]
    composer: Entity<TextareaState>,
    #[cfg(target_os = "ios")]
    composer_owner: ComposerOwner,
    #[cfg(target_os = "ios")]
    composer_epoch: u64,
    #[cfg(target_os = "ios")]
    composer_revision: u64,
    #[cfg(target_os = "ios")]
    probe_text: String,
    #[cfg(target_os = "ios")]
    _composer_events: Task<()>,
    question_fields: Option<(ReviewedAsk, Vec<Entity<InputState>>)>,
    question_subscriptions: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
    pub(crate) client: Option<PairedClient>,
    pub(crate) origin: String,
    pub(crate) updates: updates::Updates,
    key_transfer: KeyTransferState,
    /// Bumped for every paired connection, so a reply for an earlier client
    /// cannot be mistaken for one from the client now on screen.
    pairing_epoch: u64,
    directory: Directory,
    folders: Option<Folders>,
    browsing_unavailable: bool,
    project: Option<PathBuf>,
    scope: Option<Scope>,
    session: Option<Session>,
    drafts: HashMap<Scope, ReplicaDrafts>,
    creating: bool,
    list: ListState,
    list_owner: Option<String>,
    list_len: usize,
    list_prepended: usize,
    busy: bool,
    error: Option<String>,
    request: Option<Task<()>>,
    events: Option<Task<()>>,
    /// Software-keyboard height in physical pixels; zero while it is hidden.
    /// Only the Android host needs this: an edge-to-edge window no longer
    /// resizes for the keyboard. See `crate::android_ime`.
    #[cfg(target_os = "android")]
    keyboard_px: i32,
    #[cfg(target_os = "android")]
    _keyboard_events: Option<Task<()>>,
}

impl Mobile {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("Host address or invitation link"));
        let code = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Pairing code")
                .masked(true)
        });
        #[cfg(target_os = "ios")]
        let composer_task = {
            let events = ios_composer::events();
            cx.spawn_in(window, async move |this, cx| {
                while let Ok(event) = events.recv_async().await {
                    if this
                        .update_in(cx, |app, window, cx| app.composer_event(event, window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        #[cfg(target_os = "android")]
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 5)
                .placeholder("Message")
        });
        let subscriptions = vec![
            cx.subscribe_in(&address, window, |_, _, event, _, _| keyboard(event)),
            cx.subscribe_in(&code, window, |_, _, event, _, _| keyboard(event)),
            #[cfg(target_os = "android")]
            cx.subscribe_in(&composer, window, |this, input, event, _, cx| {
                keyboard(event);
                if matches!(event, InputEvent::Change) {
                    let owner = this.owner().map(str::to_owned);
                    let value = input.read(cx).value().to_string();
                    if let Some(store) = this.store_mut() {
                        store.edit(owner.as_deref(), value);
                    }
                    cx.notify();
                }
            }),
        ];
        let list = ListState::new(0, ListAlignment::Bottom, px(350.));
        list.set_follow_mode(gpui::FollowMode::Tail);
        let catalog = catalog::Catalog::new(window, cx);
        let mut app = Self {
            screen: Screen::Pair,
            before_test: Screen::Pair,
            probe: None,
            catalog,
            address,
            code,
            #[cfg(target_os = "android")]
            composer,
            #[cfg(target_os = "ios")]
            composer_owner: ComposerOwner::Hidden,
            #[cfg(target_os = "ios")]
            composer_epoch: 0,
            #[cfg(target_os = "ios")]
            composer_revision: 0,
            #[cfg(target_os = "ios")]
            probe_text: String::new(),
            #[cfg(target_os = "ios")]
            _composer_events: composer_task,
            question_fields: None,
            question_subscriptions: Vec::new(),
            _subscriptions: subscriptions,
            client: None,
            origin: String::new(),
            updates: updates::Updates::default(),
            key_transfer: KeyTransferState::default(),
            pairing_epoch: 0,
            directory: Directory {
                projects: vec![],
                routes: vec![],
            },
            folders: None,
            browsing_unavailable: false,
            project: None,
            scope: None,
            session: None,
            drafts: HashMap::new(),
            creating: false,
            list,
            list_owner: None,
            list_len: 0,
            list_prepended: 0,
            busy: false,
            error: None,
            request: None,
            events: None,
            #[cfg(target_os = "android")]
            keyboard_px: 0,
            #[cfg(target_os = "android")]
            _keyboard_events: None,
        };
        #[cfg(target_os = "android")]
        {
            // The keyboard inset arrives from the window-insets callback, which
            // has no GPUI integration of its own.
            let (bottom, changes) = crate::android_ime::watch();
            app.keyboard_px = bottom;
            app._keyboard_events = Some(cx.spawn_in(window, async move |this, cx| {
                while let Ok(bottom) = changes.recv_async().await {
                    if this
                        .update_in(cx, |app, _, cx| {
                            app.keyboard_px = bottom;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
            crate::android_ime::install();
        }
        #[cfg(target_os = "ios")]
        if std::env::args_os().any(|arg| arg == "--input-test") {
            app.open_probe(window, cx);
            return app;
        }
        let task = cx.background_spawn(async { remote::cached_client() });
        app.busy = true;
        app.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                match result {
                    Ok(Some((origin, client))) => app.connected(origin, client, window, cx),
                    Ok(None) => cx.notify(),
                    Err(error) => app.failure(error, cx),
                }
            });
        }));
        app
    }

    fn store(&self) -> Option<&Store> {
        self.session.as_ref().map(|session| &session.store)
    }

    fn store_mut(&mut self) -> Option<&mut Store> {
        self.session.as_mut().map(|session| &mut session.store)
    }

    fn owner(&self) -> Option<&str> {
        if self.creating {
            None
        } else {
            self.store().and_then(Store::selected)
        }
    }

    #[cfg(target_os = "ios")]
    fn current_composer_owner(&self) -> ComposerOwner {
        match self.screen {
            Screen::Conversation => {
                ComposerOwner::Conversation(self.scope.clone(), self.owner().map(str::to_owned))
            }
            Screen::InputTest => ComposerOwner::Probe,
            _ => ComposerOwner::Hidden,
        }
    }

    #[cfg(target_os = "ios")]
    fn sync_native_composer(&mut self) {
        let owner = self.current_composer_owner();
        if owner != self.composer_owner {
            self.composer_epoch += 1;
            self.composer_revision = 0;
            self.composer_owner = owner;
        }
        let (visible, conversation, can_submit, running, text) = match &self.composer_owner {
            ComposerOwner::Conversation(_, owner) => {
                let id = owner.as_deref();
                let running = id
                    .and_then(|id| self.store()?.transcript(id))
                    .is_some_and(|transcript| transcript.active_turn().is_some());
                let text = self.store().map_or("", |store| store.draft(id));
                (true, true, self.can_submit(), running, text)
            }
            ComposerOwner::Probe => (true, false, false, false, self.probe_text.as_str()),
            ComposerOwner::Hidden => (false, false, false, false, ""),
        };
        ios_composer::show(
            self.composer_epoch,
            self.composer_revision,
            ios_composer::Controls {
                visible,
                conversation,
                can_submit,
                running,
            },
            text,
        );
    }

    #[cfg(target_os = "ios")]
    fn composer_event(
        &mut self,
        event: ios_composer::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ios_composer::Action as NativeAction;
        if event.epoch != self.composer_epoch
            || self.composer_owner != self.current_composer_owner()
        {
            return;
        }

        self.composer_revision = event.revision;
        match event.action {
            NativeAction::Edit(text) => {
                if self.screen == Screen::InputTest {
                    self.probe_text = text;
                } else {
                    self.edit_conversation(text);
                }
            }
            NativeAction::Submit(text) if self.screen == Screen::Conversation => {
                let has_text = !text.trim().is_empty();
                self.edit_conversation(text);
                if has_text && self.can_submit() {
                    self.submit(window, cx);
                }
            }
            NativeAction::Stop if self.screen == Screen::Conversation => {
                if let Some(owner) = self.owner().map(str::to_owned) {
                    self.action(Action::Stop(owner), window, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    #[cfg(target_os = "ios")]
    fn edit_conversation(&mut self, text: String) {
        let owner = self.owner().map(str::to_owned);
        if let Some(store) = self.store_mut() {
            store.edit(owner.as_deref(), text);
        }
    }

    #[cfg(target_os = "ios")]
    fn continue_new_conversation(&mut self) {
        let (Screen::Conversation, ComposerOwner::Conversation(_, None)) =
            (self.screen, &self.composer_owner)
        else {
            return;
        };
        let Some(id) = self.owner().map(str::to_owned) else {
            return;
        };
        if let Some(store) = self.store_mut() {
            let next_draft = store.draft(None).to_owned();
            if !next_draft.is_empty() {
                store.edit(None, String::new());
                store.edit(Some(&id), next_draft);
            }
        }
        // This is the same visible conversation. Keep accepting edits already
        // sent by UIKit while the host was assigning its new thread ID.
        self.composer_owner = self.current_composer_owner();
    }

    pub(crate) fn failure(&mut self, error: io::Error, cx: &mut Context<Self>) {
        self.error = Some(error.to_string());
        cx.notify();
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
    }

    fn navigate(&mut self, screen: Screen, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen == Screen::Catalog && screen != Screen::Catalog {
            if self.catalog.pending().is_some() {
                self.request = None;
                self.busy = false;
            }
            self.catalog.stop();
        }
        window.blur(cx);
        // An update reply belongs to the screen that asked. Leaving it drops
        // the wait, and coming back asks the host again.
        if self.screen == Screen::Updates && screen != Screen::Updates {
            self.updates.cancel();
        }
        // A key transfer reply belongs to the selected destination and the
        // screen that selected it. Leaving drops the wait and the selection.
        if self.screen == Screen::KeyTransfer && screen != Screen::KeyTransfer {
            self.key_transfer.cancel();
        }
        self.screen = screen;
        self.error = None;
        cx.notify();
    }

    fn start_pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let address = self.address.read(cx).value().to_string();
        let code = self.code.read(cx).value().to_string();
        if address.trim().is_empty() {
            return;
        }
        self.busy = true;
        self.error = None;
        window.blur(cx);
        let task = cx.background_spawn(async move { remote::pair(address, code) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                match result {
                    Ok((origin, client)) => {
                        app.address
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        app.code
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        app.connected(origin, client, window, cx);
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::NotConnected | io::ErrorKind::ConnectionAborted
                        ) =>
                    {
                        app.error = Some(
                            "Couldn’t reach the host. Check that OX is running and your phone is connected to Tailscale, then try again."
                                .into(),
                        );
                        cx.notify();
                    }
                    Err(error) => app.failure(error, cx),
                }
            });
        }));
        cx.notify();
    }

    fn connected(
        &mut self,
        origin: String,
        client: PairedClient,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.origin = origin;
        self.client = Some(client);
        self.pairing_epoch = self.pairing_epoch.wrapping_add(1);
        self.updates.reset();
        self.key_transfer.reset();
        self.folders = None;
        self.browsing_unavailable = false;
        self.navigate(Screen::Projects, window, cx);
        self.refresh_projects(window, cx);
    }

    fn refresh_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        self.error = None;
        let task = cx.background_spawn(async move { remote::directory(client) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                app.busy = false;
                match result {
                    Ok(directory) => app.directory = directory,
                    Err(error) => app.failure(error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Open the host folder picker at the last folder browsed, or at the
    /// host's home directory the first time.
    fn open_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.folders.as_ref().map(|folders| folders.path.clone());
        self.navigate(Screen::Folders, window, cx);
        self.browse(path, None, window, cx);
    }

    /// One page of host folders. `after` continues the current listing; any
    /// other request replaces it, so a slow page cannot merge into a folder
    /// the user has already left.
    fn browse(
        &mut self,
        path: Option<PathBuf>,
        after: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        self.error = None;
        let append = after.is_some();
        let task = cx.background_spawn(async move { remote::folders(client, path, after) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                app.busy = false;
                if app.screen != Screen::Folders {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(folders) => {
                        app.browsing_unavailable = false;
                        match (&mut app.folders, append) {
                            (Some(listing), true) if listing.path == folders.path => {
                                listing.folders.extend(folders.folders);
                                listing.more = folders.more;
                            }
                            _ => app.folders = Some(folders),
                        }
                    }
                    Err(error) => {
                        app.browsing_unavailable = error.kind() == io::ErrorKind::Unsupported;
                        app.failure(error, cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn connect_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.connect(scope, None, window, cx);
    }

    fn connect(
        &mut self,
        scope: Scope,
        opened: Option<catalog::PendingOpen>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        self.error = None;
        let from_catalog = opened.is_some();
        let subscribing = scope.clone();
        let task = cx.background_spawn(async move { remote::subscribe(client, subscribing) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if let Some(opened) = &opened
                    && (app.screen != Screen::Catalog
                        || opened.origin != app.origin
                        || app.catalog.pending() != Some(opened))
                {
                    return;
                }
                app.busy = false;
                let (mut session, incoming) = match result {
                    Ok(connection) => connection,
                    Err(error) => {
                        if from_catalog {
                            app.catalog.clear_pending();
                        }
                        return app.failure(error, cx);
                    }
                };
                let resolved = Scope {
                    project: session.store.profile().project.clone(),
                    route: scope.route,
                };
                if from_catalog
                    && !opened.as_ref().is_some_and(|opened| {
                        opened.scope.project == resolved.project
                            && opened.scope.route == resolved.route
                    })
                {
                    app.catalog.clear_pending();
                    return app.failure(
                        io::Error::other(
                            "That session's project or route changed. Refresh the list.",
                        ),
                        cx,
                    );
                }
                if !app.directory.projects.contains(&resolved.project) {
                    app.directory.projects.push(resolved.project.clone());
                }
                let reconnecting = app.scope.as_ref() == Some(&resolved);
                if reconnecting {
                    if let Some(previous) = app.store_mut() {
                        session.store.recover_from(previous);
                    }
                } else {
                    if let Some(previous_scope) = app.scope.clone()
                        && let Some(drafts) = app.store_mut().and_then(Store::take_replica_drafts)
                    {
                        app.drafts.insert(previous_scope, drafts);
                    }
                    if let Some(drafts) = app.drafts.remove(&resolved) {
                        session.store.restore_replica_drafts(drafts);
                    }
                    app.question_fields = None;
                    app.question_subscriptions.clear();
                }
                app.events = None;
                app.session = Some(session);
                app.scope = Some(resolved);
                if from_catalog {
                    app.creating = false;
                } else if !reconnecting {
                    app.creating = false;
                    app.navigate(Screen::Sessions, window, cx);
                }
                app.events = Some(cx.spawn_in(window, async move |app, cx| {
                    while let Ok(first) = incoming.recv_async().await {
                        let events = std::iter::once(first)
                            .chain(incoming.try_iter().take(255))
                            .collect();
                        if app
                            .update_in(cx, |app, window, cx| {
                                let was_opening = app.store().is_some_and(Store::opening_thread);
                                let old_selection =
                                    app.store().and_then(Store::selected).map(str::to_owned);
                                if let Some(store) = app.store_mut() {
                                    store.drain(events, Instant::now());
                                }
                                if app.creating
                                    && was_opening
                                    && app.store().and_then(Store::selected)
                                        != old_selection.as_deref()
                                {
                                    app.creating = false;
                                    #[cfg(target_os = "ios")]
                                    app.continue_new_conversation();
                                }
                                app.refresh_conversation(window, cx);
                                if from_catalog {
                                    app.advance_catalog_open(window, cx);
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
                app.refresh_conversation(window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn open_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.navigate(Screen::Catalog, window, cx);
        self.catalog.start(client, window, cx);
    }

    /// Retry reads the catalog again on a fresh link; nothing is polled.
    pub(crate) fn retry_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self
            .client
            .clone()
            .filter(|_| !self.busy && self.catalog.pending().is_none())
        else {
            return;
        };
        self.catalog.start(client, window, cx);
    }

    pub(crate) fn open_catalog_row(
        &mut self,
        scope: Scope,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.catalog.pending().is_some() {
            return;
        }
        // Confirm the row is still live in this catalog before subscribing.
        if !self.catalog.row_exists(&scope, &id) {
            self.failure(
                io::Error::other("That session is no longer in the live list."),
                cx,
            );
            return;
        }
        self.catalog
            .begin_open(scope.clone(), id, self.origin.clone());
        self.connect(scope, self.catalog.pending().cloned(), window, cx);
    }

    /// Select the opened thread once the shared subscription reports it, and
    /// only while this catalog screen is still the one in front.
    fn advance_catalog_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.catalog.pending().cloned() else {
            return;
        };
        if self.screen != Screen::Catalog || self.scope.as_ref() != Some(&pending.scope) {
            return;
        }
        let Some(store) = self.store() else {
            return;
        };
        let retry = "Could not open this session. Refresh the live list and try again.";
        let opened = match store.state() {
            Connection::Connecting => return,
            Connection::SignInRequired => Err(SIGN_IN_TO_RUNTIME),
            Connection::Closed(_) => Err(retry),
            Connection::Ready => {
                // Both subscriptions must still describe the same live thread.
                let exists = store
                    .threads()
                    .iter()
                    .any(|thread| thread.id == pending.thread)
                    && self.catalog.row_exists(&pending.scope, &pending.thread);
                exists.then_some(()).ok_or(retry)
            }
        };
        self.catalog.clear_pending();
        match opened {
            Ok(()) => self.open_thread(pending.thread, window, cx),
            Err(message) => self.failure(io::Error::other(message), cx),
        }
    }

    fn refresh_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.owner().map(str::to_owned);
        let (len, prepended) = owner
            .as_deref()
            .and_then(|id| self.store()?.transcript(id))
            .map_or((0, 0), |transcript| {
                (transcript.len(), transcript.prepended())
            });
        if owner != self.list_owner || len < self.list_len || prepended < self.list_prepended {
            self.list.reset(len);
            self.list.scroll_to_end();
        } else if len > self.list_len {
            let added = prepended
                .saturating_sub(self.list_prepended)
                .min(len - self.list_len);
            if added > 0 {
                self.list.splice(0..0, added);
            }
            let end = self.list_len + added;
            if end < len {
                self.list.splice(end..end, len - end);
            }
        }
        if let Some(id) = owner.as_deref()
            && let Some(store) = self.store_mut()
        {
            for index in store.take_remeasure(id) {
                if index < len {
                    self.list.remeasure_items(index..index + 1);
                }
            }
        }
        self.list_owner = owner.clone();
        self.list_len = len;
        self.list_prepended = prepended;
        if self.screen == Screen::Conversation {
            #[cfg(target_os = "android")]
            {
                let value = self
                    .store()
                    .map(|store| store.draft(owner.as_deref()))
                    .unwrap_or_default();
                if self.composer.read(cx).value().as_ref() != value {
                    let value = value.to_owned();
                    self.composer
                        .update(cx, |input, cx| input.set_value(value, window, cx));
                }
            }
            self.refresh_questions(window, cx);
        }
    }

    fn refresh_questions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .ask()
            .filter(|ask| !ask.questions.is_empty())
            .and_then(|ask| {
                self.reviewed_ask(&ask.id)
                    .map(|review| (review, ask.questions.clone()))
            });
        if current.as_ref().map(|(review, _)| review)
            == self.question_fields.as_ref().map(|(review, _)| review)
        {
            return;
        }
        self.question_subscriptions.clear();
        self.question_fields = current.map(|(review, questions)| {
            let fields: Vec<_> = questions
                .iter()
                .map(|question| {
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder("Answer")
                            .masked(question.is_secret)
                    })
                })
                .collect();
            self.question_subscriptions
                .extend(fields.iter().map(|field| {
                    cx.subscribe_in(field, window, |_, _, event, _, cx| {
                        keyboard(event);
                        cx.notify();
                    })
                }));
            (review, fields)
        });
    }

    fn reviewed_ask(&self, id: &RequestId) -> Option<ReviewedAsk> {
        Some(ReviewedAsk {
            id: id.clone(),
            token: self.store()?.command_review_token(id)?.to_owned(),
        })
    }

    fn review_is_current(&mut self, review: &ReviewedAsk, cx: &mut Context<Self>) -> bool {
        if self.screen == Screen::Conversation
            && self.ask().is_some_and(|ask| ask.id == review.id)
            && self
                .store()
                .and_then(|store| store.command_review_token(&review.id))
                == Some(review.token.as_str())
        {
            return true;
        }
        self.failure(
            io::Error::other("This request changed. Review the current request."),
            cx,
        );
        false
    }

    fn ask(&self) -> Option<&ox_desk_core::asks::Ask> {
        let owner = self.owner();
        self.store()?
            .asks()
            .iter()
            .find(|ask| ask.thread.as_deref() == owner)
    }

    fn action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.error = None;
        if let Some(store) = self.store_mut()
            && let Err(error) = store.dispatch(action)
        {
            self.failure(error, cx);
            return false;
        }
        self.refresh_conversation(window, cx);
        cx.notify();
        true
    }

    fn open_thread(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.action(Action::SelectThread(id), window, cx) {
            self.creating = false;
            self.navigate(Screen::Conversation, window, cx);
            self.refresh_conversation(window, cx);
        }
    }

    fn can_submit(&self) -> bool {
        let owner = self.owner();
        self.store().is_some_and(|store| {
            store.can_send(owner) && !store.sending(owner) && store.state() == &Connection::Ready
        })
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.owner().map(str::to_owned);
        let Some(store) = self.store() else { return };
        let draft = store.draft(owner.as_deref());
        use ox_desk_core::slash::Action as Command;
        let action = match store.parse_command(owner.as_deref(), draft) {
            Some(Command::New) => {
                self.creating = true;
                if let Some(store) = self.store_mut() {
                    store.edit(owner.as_deref(), String::new());
                }
                self.refresh_conversation(window, cx);
                cx.notify();
                return;
            }
            Some(Command::Resume) => {
                if let Some(store) = self.store_mut() {
                    store.edit(owner.as_deref(), String::new());
                }
                self.navigate(Screen::Sessions, window, cx);
                return;
            }
            Some(Command::Terminal) => {
                self.failure(
                    io::Error::other("Run this command on the host terminal."),
                    cx,
                );
                return;
            }
            Some(_) => Action::ExecuteCommand(owner),
            None => Action::Submit(owner),
        };
        if self.action(action, window, cx) {
            self.list.scroll_to_end();
        }
    }

    fn forget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        let task = cx.background_spawn(async move { remote::remove(client) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                match result {
                    Ok(warning) => {
                        app.catalog.stop();
                        app.client = None;
                        app.updates.reset();
                        app.key_transfer.reset();
                        app.session = None;
                        app.events = None;
                        app.scope = None;
                        app.drafts.clear();
                        app.question_fields = None;
                        app.question_subscriptions.clear();
                        app.origin.clear();
                        app.directory.projects.clear();
                        app.directory.routes.clear();
                        app.folders = None;
                        app.browsing_unavailable = false;
                        app.navigate(Screen::Pair, window, cx);
                        app.error = warning;
                    }
                    Err(error) => app.failure(error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

pub(crate) fn keyboard(event: &InputEvent) {
    match event {
        InputEvent::Focus => gpui_mobile::show_keyboard(),
        InputEvent::Blur => gpui_mobile::hide_keyboard(),
        _ => {}
    }
}

pub(crate) fn button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).label(label).h(px(44.))
}

pub(crate) fn column() -> gpui::Div {
    div().flex().flex_col().min_h_0().gap_2()
}

pub(crate) fn scroll(id: &'static str) -> gpui::Stateful<gpui::Div> {
    column().id(id).flex_1().overflow_y_scroll()
}

fn key_transfer_section(title: &str, cx: &mut Context<Mobile>) -> gpui::Div {
    div()
        .mt_2()
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(title.to_owned())
}

fn key_transfer_row(
    index: usize,
    row: &key_transfer::Row,
    chosen: bool,
    disabled: bool,
    cx: &mut Context<Mobile>,
) -> gpui::Div {
    let selection = row.selection();
    let mut card = column()
        .p_2()
        .rounded_md()
        .bg(cx.theme().secondary)
        .child(
            Checkbox::new(("key-transfer-row", index))
                .label(row.label())
                .checked(chosen)
                .disabled(disabled || !row.available)
                .on_change(cx.listener(move |app, checked: &bool, _, cx| {
                    app.set_key_transfer_choice(selection.clone(), *checked, cx);
                })),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(row.key.scope.clone()),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(row.status.clone()),
        );
    if !row.available {
        card = card.child(
            div()
                .text_xs()
                .text_color(cx.theme().danger)
                .child("Unavailable on this destination"),
        );
    }
    card
}

async fn fetch_destinations(client: PairedClient) -> io::Result<Vec<key_transfer::Destination>> {
    let request =
        serde_json::to_value(key_transfer::Request::KeyDestinations).map_err(io::Error::other)?;
    let reply = client.settings(request).await?;
    let reply: key_transfer::Destinations =
        serde_json::from_value(reply).map_err(io::Error::other)?;
    Ok(reply.hosts)
}

async fn fetch_review(client: PairedClient, host: String) -> io::Result<key_transfer::Review> {
    let request = serde_json::to_value(key_transfer::Request::ReviewKeyTransfer { host })
        .map_err(io::Error::other)?;
    let reply = client.settings(request).await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

/// Send exactly the request the reviewed rows produced. The paired client
/// retries only a host-busy refusal, which the host returns before the action
/// runs; a timeout or closed connection is returned to the screen and never
/// replayed here.
async fn send_review(
    client: PairedClient,
    request: key_transfer::Request,
) -> io::Result<key_transfer::Receipt> {
    let request = serde_json::to_value(request).map_err(io::Error::other)?;
    let reply = client.settings(request).await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

impl Render for Mobile {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(target_os = "ios")]
        self.sync_native_composer();

        let (title, back) = match self.screen {
            Screen::Pair => ("OX Mobile", None),
            Screen::Projects => ("Projects", None),
            Screen::Folders => ("Choose a folder", Some(Screen::Projects)),
            Screen::Routes => ("Choose a route", Some(Screen::Projects)),
            Screen::Catalog => ("Live sessions", Some(Screen::Projects)),
            Screen::Sessions => ("Sessions", Some(Screen::Projects)),
            Screen::Conversation => ("Conversation", Some(Screen::Sessions)),
            Screen::Settings => ("Host settings", Some(Screen::Projects)),
            Screen::KeyTransfer => ("Review key transfer", Some(Screen::Settings)),
            Screen::Updates => ("Host updates", Some(Screen::Settings)),
            Screen::InputTest => ("Input test", Some(self.before_test)),
        };
        let header = div()
            .flex()
            .justify_between()
            .items_center()
            .gap_1()
            .when_some(back, |header, back| {
                header.child(button("back", "Back").on_click(
                    cx.listener(move |app, _, window, cx| app.navigate(back, window, cx)),
                ))
            })
            .child(
                div()
                    .flex_1()
                    .text_lg()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .when(self.screen == Screen::Projects, |header| {
                header.child(button("settings", "Settings").on_click(
                    cx.listener(|app, _, window, cx| app.navigate(Screen::Settings, window, cx)),
                ))
            });
        let body: AnyElement = match self.screen {
            Screen::Pair => self.pair_screen(cx).into_any_element(),
            Screen::Projects => self.projects_screen(cx).into_any_element(),
            Screen::Folders => self.folders_screen(cx).into_any_element(),
            Screen::Routes => self.routes_screen(cx).into_any_element(),
            Screen::Catalog => self.catalog.screen(cx).into_any_element(),
            Screen::Sessions => self.sessions_screen(cx).into_any_element(),
            Screen::Conversation => self.conversation(cx).into_any_element(),
            Screen::Settings => self.settings_screen(cx).into_any_element(),
            Screen::KeyTransfer => self.key_transfer_screen(cx).into_any_element(),
            Screen::Updates => updates::screen(self, cx).into_any_element(),
            Screen::InputTest => self
                .probe
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
        };
        #[cfg(target_os = "android")]
        let insets = {
            // The host reports the system bars only; keep the content above the
            // software keyboard as well, which an edge-to-edge window no longer
            // does by itself.
            let insets = window.insets().effective();
            gpui::Edges {
                bottom: insets
                    .bottom
                    .max(px(self.keyboard_px as f32 / window.scale_factor())),
                ..insets
            }
        };
        #[cfg(target_os = "ios")]
        let insets = {
            // UIKit already confines the GPUI view to the safe area and keyboard guide.
            let _ = window;
            gpui::Edges::<gpui::Pixels>::default()
        };
        let padding = px(12.);
        column()
            .size_full()
            .pt(insets.top + padding)
            .pr(insets.right + padding)
            .pb(insets.bottom + padding)
            .pl(insets.left + padding)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(header)
            .when_some(self.error.as_ref(), |root, error| {
                root.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                )
            })
            .child(body)
    }
}

impl Mobile {
    fn open_probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.before_test = self.screen;
        #[cfg(target_os = "ios")]
        self.probe_text.clear();
        self.probe = Some(cx.new(|cx| Probe::new(window, cx)));
        self.navigate(Screen::InputTest, window, cx);
    }

    fn pair_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        scroll("pair-form")
            .child("Enable Remote access on the OX host and connect this phone to the same tailnet.")
            .child(keyboard_on_tap(
                Input::new(&self.address).disabled(self.busy),
                self.address.read(cx).focus_handle(cx),
            ))
            .child(keyboard_on_tap(
                Input::new(&self.code).disabled(self.busy),
                self.code.read(cx).focus_handle(cx),
            ))
            .child(div().text_sm().text_color(cx.theme().muted_foreground)
                .child("Paste a pairing link, enter an address and code, or enter the address of a host with an open pairing window."))
            .child(button("pair", if self.busy { "Connecting…" } else { "Pair with host" })
                .primary().disabled(self.busy)
                .on_click(cx.listener(|app, _, window, cx| app.start_pair(window, cx))))
            .child(button("pair-input-test", "Input test").on_click(cx.listener(|app, _, window, cx| app.open_probe(window, cx))))
    }

    fn projects_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        scroll("projects")
            .child(
                button(
                    "refresh-projects",
                    if self.busy {
                        "Loading projects…"
                    } else {
                        "Refresh projects"
                    },
                )
                .disabled(self.busy)
                .on_click(cx.listener(|app, _, window, cx| app.refresh_projects(window, cx))),
            )
            .child(
                button("browse-folders", "Browse host folders")
                    .disabled(self.busy)
                    .on_click(cx.listener(|app, _, window, cx| app.open_browse(window, cx))),
            )
            .child(
                button("live-sessions", "Live sessions")
                    .disabled(self.busy)
                    .on_click(cx.listener(|app, _, window, cx| app.open_catalog(window, cx))),
            )
            .when(self.browsing_unavailable, |view| {
                view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("This host does not offer folder browsing. Update OX on the host, then try again."),
                )
            })
            .when(!self.busy && self.directory.projects.is_empty(), |view| {
                view.child(
                    "No projects are registered on this host yet. Browse host folders to choose one.",
                )
            })
            .children(
                self.directory
                    .projects
                    .iter()
                    .enumerate()
                    .map(|(index, path)| {
                        let project = path.clone();
                        let label = path
                            .file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy()
                            .into_owned();
                        column()
                            .p_2()
                            .rounded_md()
                            .bg(cx.theme().secondary)
                            .child(button(("project", index), label).on_click(cx.listener(
                                move |app, _, window, cx| {
                                    app.project = Some(project.clone());
                                    app.navigate(Screen::Routes, window, cx);
                                },
                            )))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(path.display().to_string()),
                            )
                    }),
            )
    }

    fn folders_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = scroll("host-folders");
        if self.browsing_unavailable {
            return view.child(
                "This host does not offer folder browsing. Update OX on the host, then try again.",
            );
        }
        let Some(folders) = self.folders.as_ref() else {
            return view
                .when(self.busy, |view| view.child("Loading folders…"))
                .when(!self.busy, |view| {
                    view.child("Could not load the host's folders.").child(
                        button("retry-folders", "Try again").on_click(
                            cx.listener(|app, _, window, cx| app.browse(None, None, window, cx)),
                        ),
                    )
                });
        };
        let here = folders.path.clone();
        view.child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(folders.path.display().to_string()),
        )
        .when_some(folders.parent.clone(), |view, parent| {
            view.child(
                button("parent-folder", "Parent folder")
                    .disabled(self.busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.browse(Some(parent.clone()), None, window, cx);
                    })),
            )
        })
        .child(
            button("choose-folder", "Choose this folder")
                .primary()
                .disabled(self.busy)
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.project = Some(here.clone());
                    app.navigate(Screen::Routes, window, cx);
                })),
        )
        .when(self.busy, |view| view.child("Loading folders…"))
        .when(!self.busy && folders.folders.is_empty(), |view| {
            view.child("This folder has no subfolders. Choose this folder to open a project here.")
        })
        .children(folders.folders.iter().enumerate().map(|(index, name)| {
            let path = folders.path.join(name);
            button(("folder", index), name.clone())
                .disabled(self.busy)
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.browse(Some(path.clone()), None, window, cx);
                }))
        }))
        .when(folders.more, |view| {
            let path = folders.path.clone();
            let after = folders.folders.last().cloned().unwrap_or_default();
            view.child(
                button("more-folders", "More folders")
                    .disabled(self.busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.browse(Some(path.clone()), Some(after.clone()), window, cx);
                    })),
            )
        })
    }

    fn routes_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        scroll("routes")
            .when(self.directory.routes.is_empty(), |view| {
                view.child("Configure a runtime on the host, then refresh projects.")
            })
            .children(
                self.directory
                    .routes
                    .iter()
                    .enumerate()
                    .map(|(index, route)| {
                        let route = route.clone();
                        button(("route", index), route.label())
                            .disabled(self.busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if let Some(project) = app.project.clone() {
                                    let scope = Scope {
                                        project,
                                        route: route.clone(),
                                    };
                                    if app.scope.as_ref() == Some(&scope)
                                        && app.store().is_some_and(|store| {
                                            !matches!(store.state(), Connection::Closed(_))
                                        })
                                    {
                                        app.navigate(Screen::Sessions, window, cx);
                                    } else {
                                        app.connect_scope(scope, window, cx);
                                    }
                                }
                            }))
                    }),
            )
    }

    fn sessions_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store();
        scroll("sessions")
            .when_some(self.scope.as_ref(), |view, scope| {
                view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "{} · {}",
                            scope.project.display(),
                            scope.route.label()
                        )),
                )
            })
            .child(self.connection(cx))
            .child(
                button("new-conversation", "New conversation")
                    .primary()
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.creating = true;
                        app.navigate(Screen::Conversation, window, cx);
                        app.refresh_conversation(window, cx);
                    })),
            )
            .when(
                store.is_some_and(|store| store.threads().is_empty()),
                |view| view.child("No conversations on this route yet."),
            )
            .children(store.into_iter().flat_map(Store::threads).map(|thread| {
                let id = thread.id.clone();
                column()
                    .p_2()
                    .rounded_md()
                    .bg(cx.theme().secondary)
                    .child(
                        button(
                            (
                                gpui::ElementId::from("thread"),
                                SharedString::from(id.clone()),
                            ),
                            thread.title().to_owned(),
                        )
                        .on_click(cx.listener(
                            move |app, _, window, cx| app.open_thread(id.clone(), window, cx),
                        )),
                    )
                    .when(!thread.preview.is_empty(), |row| {
                        row.child(
                            div()
                                .text_xs()
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(thread.preview.clone()),
                        )
                    })
            }))
            .when(store.is_some_and(Store::has_more), |view| {
                view.child(
                    button("more-conversations", "Load more conversations").on_click(cx.listener(
                        |app, _, window, cx| {
                            app.action(Action::MoreThreads, window, cx);
                        },
                    )),
                )
            })
    }

    fn settings_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        scroll("host-settings")
            .child(self.origin.clone())
            .child(
                button("key-transfer", "Review key transfer")
                    .disabled(self.client.is_none())
                    .on_click(cx.listener(|app, _, window, cx| app.open_key_transfer(window, cx))),
            )
            .child(button("host-updates", "Host updates").on_click(cx.listener(
                |app, _, window, cx| {
                    app.navigate(Screen::Updates, window, cx);
                    updates::refresh(app, window, cx);
                },
            )))
            .child(
                button("forget-pairing", "Remove paired host")
                    .danger()
                    .disabled(self.busy)
                    .on_click(cx.listener(|app, _, window, cx| app.forget(window, cx))),
            )
            .child(
                button("settings-input-test", "Input test")
                    .on_click(cx.listener(|app, _, window, cx| app.open_probe(window, cx))),
            )
    }

    fn open_key_transfer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Screen::KeyTransfer, window, cx);
        self.key_transfer.reset();
        self.refresh_key_destinations(window, cx);
    }

    /// Ask this exact paired client for its destination list. The list is
    /// metadata only; the host filters out this host itself.
    fn refresh_key_destinations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self
            .client
            .clone()
            .filter(|_| !self.key_transfer.busy && !self.key_transfer.sending)
        else {
            return;
        };
        // A fresh list invalidates the destination chosen from the old one and
        // every choice made against its review.
        self.key_transfer.generation = self.key_transfer.generation.wrapping_add(1);
        self.key_transfer.destinations = None;
        self.key_transfer.selected = None;
        self.key_transfer.review = None;
        self.key_transfer.review_error = None;
        self.key_transfer.chosen.clear();
        self.key_transfer.review_epoch = 0;
        self.key_transfer.receipt = None;
        self.key_transfer.send_error = None;
        self.key_transfer.stale = false;
        self.key_transfer.busy = true;
        self.key_transfer.destinations_error = None;
        let epoch = self.pairing_epoch;
        let origin = self.origin.clone();
        let generation = self.key_transfer.generation;
        let task =
            cx.background_spawn(
                async move { client::runtime()?.block_on(fetch_destinations(client)) },
            );
        self.key_transfer.request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, _, cx| {
                // The host, the pairing or the screen changed while the
                // request was out: this answer describes something else.
                if app.pairing_epoch != epoch
                    || app.origin != origin
                    || app.key_transfer.generation != generation
                {
                    return;
                }
                app.key_transfer.busy = false;
                match result {
                    Ok(hosts) => {
                        app.key_transfer.destinations = Some(hosts);
                        app.key_transfer.destinations_error = None;
                    }
                    Err(error) => app.key_transfer.destinations_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Read the metadata-only review for one destination chosen from the
    /// current list. Nothing is selected for sending and nothing is sent.
    fn select_key_destination(
        &mut self,
        destination: key_transfer::Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.key_transfer.busy || self.key_transfer.sending {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.key_transfer.generation = self.key_transfer.generation.wrapping_add(1);
        let selected_id = destination.id.clone();
        self.key_transfer.selected = Some(destination);
        self.key_transfer.review = None;
        self.key_transfer.review_error = None;
        self.key_transfer.chosen.clear();
        self.key_transfer.review_epoch = 0;
        self.key_transfer.receipt = None;
        self.key_transfer.send_error = None;
        self.key_transfer.stale = false;
        self.key_transfer.busy = true;
        let epoch = self.pairing_epoch;
        let origin = self.origin.clone();
        let generation = self.key_transfer.generation;
        let host = selected_id.clone();
        let task =
            cx.background_spawn(
                async move { client::runtime()?.block_on(fetch_review(client, host)) },
            );
        self.key_transfer.request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, _, cx| {
                if app.pairing_epoch != epoch
                    || app.origin != origin
                    || app.key_transfer.generation != generation
                    || app.key_transfer.selected.as_ref().map(|d| d.id.as_str())
                        != Some(selected_id.as_str())
                {
                    return;
                }
                app.key_transfer.busy = false;
                match result {
                    Ok(review) => {
                        // The choices belong to this exact review; a fresh
                        // review starts from the host's own pre-selection.
                        app.key_transfer.chosen = review.default_selection();
                        app.key_transfer.review = Some(review);
                        app.key_transfer.review_error = None;
                        app.key_transfer.review_epoch = epoch;
                        app.key_transfer.receipt = None;
                        app.key_transfer.send_error = None;
                        app.key_transfer.stale = false;
                    }
                    Err(error) => {
                        app.key_transfer.review = None;
                        app.key_transfer.review_error = Some(error.to_string());
                        app.key_transfer.chosen.clear();
                        app.key_transfer.review_epoch = 0;
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn refresh_key_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(destination) = self.key_transfer.selected.clone() else {
            return;
        };
        self.select_key_destination(destination, window, cx);
    }

    /// Toggle one reviewed row. Only an available row of the review on screen
    /// can enter the selection, and nothing changes while a send is out or the
    /// review is stale.
    fn set_key_transfer_choice(
        &mut self,
        selection: key_transfer::Selection,
        chosen: bool,
        cx: &mut Context<Self>,
    ) {
        if self.key_transfer.sending || self.key_transfer.stale {
            return;
        }
        let Some(review) = self.key_transfer.review.as_ref() else {
            return;
        };
        if !review.allows(&selection) {
            return;
        }
        if chosen {
            self.key_transfer.chosen.insert(selection);
        } else {
            self.key_transfer.chosen.remove(&selection);
        }
        cx.notify();
    }

    /// Send the selected names and scopes through the existing signed
    /// `send_key_transfer` request, using the destination id, pairing and both
    /// revisions from the review on screen. No key value, document, or URL
    /// other than the reviewed key scope is part of the request.
    ///
    /// A device-auth gate is optional and left to the #119 follow-up; this path
    /// adds no authentication of its own and reaches the host only through
    /// `PairedClient::settings`.
    fn send_selected_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.key_transfer.sending || self.key_transfer.busy || self.key_transfer.stale {
            return;
        }
        let Some(review) = self.key_transfer.review.clone() else {
            return;
        };
        let Some(destination) = self.key_transfer.selected.clone() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        // Recheck the exact source client and the reviewed destination now,
        // before anything leaves the phone.
        if self.pairing_epoch != self.key_transfer.review_epoch || destination.id != review.host.id
        {
            self.key_transfer.stale = true;
            self.key_transfer.send_error =
                Some("This review is out of date. Refresh it before sending.".into());
            cx.notify();
            return;
        }
        let (request, requested) =
            match review.send_request(&destination.id, &self.key_transfer.chosen) {
                Ok(plan) => plan,
                Err(error) => {
                    // A stale choice makes the whole review unusable, so the
                    // screen cannot keep offering a send it will not build.
                    if error == key_transfer::SendError::Stale {
                        self.key_transfer.stale = true;
                    }
                    self.key_transfer.send_error = Some(error.message().into());
                    cx.notify();
                    return;
                }
            };
        self.key_transfer.sending = true;
        self.key_transfer.send_error = None;
        self.key_transfer.receipt = None;
        let epoch = self.pairing_epoch;
        let origin = self.origin.clone();
        let generation = self.key_transfer.generation;
        let destination_id = destination.id.clone();
        let task = cx.background_spawn(async move {
            client::runtime()?.block_on(send_review(client, request))
        });
        self.key_transfer.request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, _, cx| {
                // A reply about another pairing, screen or destination is
                // dropped. The send itself is never replayed.
                if app.pairing_epoch != epoch
                    || app.origin != origin
                    || app.key_transfer.generation != generation
                    || app.key_transfer.selected.as_ref().map(|d| d.id.as_str())
                        != Some(destination_id.as_str())
                {
                    return;
                }
                app.key_transfer.sending = false;
                // Whether the host confirmed the send or the phone lost the
                // answer, these revisions cannot authorize another send. A
                // fresh review is required; nothing retries automatically.
                app.key_transfer.stale = true;
                app.key_transfer.chosen.clear();
                match result {
                    Ok(receipt) => app.key_transfer.receipt = Some((receipt, requested)),
                    Err(error) => app.key_transfer.send_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn key_transfer_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.key_transfer.busy;
        let sending = self.key_transfer.sending;
        let stale = self.key_transfer.stale;
        let blocked = busy || sending;
        let mut view = scroll("key-transfer").child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Choose a destination to review which keys are available for transfer."),
        );
        let refresh = button(
            "refresh-key-destinations",
            if busy {
                "Refreshing…"
            } else {
                "Refresh destinations"
            },
        )
        .disabled(blocked)
        .on_click(cx.listener(|app, _, window, cx| {
            app.refresh_key_destinations(window, cx);
        }));
        view = view.child(refresh);

        match (
            &self.key_transfer.destinations,
            &self.key_transfer.destinations_error,
        ) {
            (Some(hosts), _) if hosts.is_empty() => {
                view = view.child(
                    div().text_sm().child(
                        "No destination hosts are paired with this host yet. Pair one on the host, then refresh.",
                    ),
                );
            }
            (Some(hosts), error) => {
                view = view.child(key_transfer_section("Destinations", cx));
                for (index, destination) in hosts.iter().enumerate() {
                    let selected = self
                        .key_transfer
                        .selected
                        .as_ref()
                        .is_some_and(|current| current.id == destination.id);
                    let destination = destination.clone();
                    view = view.child(
                        button(("key-destination", index), destination.label())
                            .selected(selected)
                            .disabled(blocked)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.select_key_destination(destination.clone(), window, cx);
                            })),
                    );
                }
                if let Some(error) = error {
                    view = view.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(error.clone()),
                    );
                }
            }
            (None, Some(error)) => {
                view = view
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(error.clone()),
                    )
                    .child(
                        button("retry-key-destinations", "Try again")
                            .disabled(blocked)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.refresh_key_destinations(window, cx);
                            })),
                    );
            }
            (None, None) if busy => {
                view = view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Reading destinations…"),
                );
            }
            (None, None) => {}
        }

        if let Some(selected) = &self.key_transfer.selected {
            view = view.child(key_transfer_section(&selected.label(), cx));
            if let Some(error) = &self.key_transfer.review_error {
                view = view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                );
            }
            let mut sendable = false;
            if let Some(review) = &self.key_transfer.review {
                if review.rows.is_empty() {
                    view = view.child(
                        div()
                            .text_sm()
                            .child("This host has no configured API keys to copy."),
                    );
                } else {
                    sendable = true;
                    // The same warning the browser settings page shows before
                    // its selection: what the destination can do with a copy.
                    view = view.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(
                                "Anyone with access to the destination’s OX key store can use these keys and incur charges. The originals stay on this host. Revoking the pairing later leaves the copies on the destination.",
                            ),
                    );
                    for (index, row) in review.rows.iter().enumerate() {
                        let chosen = self.key_transfer.chosen.contains(&row.selection());
                        view =
                            view.child(key_transfer_row(index, row, chosen, blocked || stale, cx));
                    }
                    view = view.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{} selected", self.key_transfer.chosen.len())),
                    );
                }
            } else if busy && self.key_transfer.review_error.is_none() {
                view = view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Reading the destination review…"),
                );
            }

            if let Some(error) = &self.key_transfer.send_error {
                view = view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                );
            }
            if let Some((receipt, requested)) = &self.key_transfer.receipt {
                let (message, partial) = receipt.summary(*requested);
                view = view.child(div().text_sm().child(message));
                if partial {
                    view = view.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(
                                "The destination confirmed fewer keys than the review sent. Refresh the review before sending again.",
                            ),
                    );
                }
                if stale {
                    view = view.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Refresh the review before sending again."),
                    );
                }
            }

            // A stale review never offers a send: a failed send may already
            // have reached the host, so only a fresh review can authorize
            // another write.
            if sendable && !stale {
                view = view.child(
                    button(
                        "send-selected-keys",
                        if sending {
                            "Sending…"
                        } else {
                            "Send selected keys"
                        },
                    )
                    .disabled(blocked || self.key_transfer.chosen.is_empty())
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.send_selected_keys(window, cx);
                    })),
                );
            }

            view = view.child(
                button(
                    "refresh-key-review",
                    if busy {
                        "Refreshing…"
                    } else {
                        "Refresh review"
                    },
                )
                .disabled(blocked)
                .on_click(cx.listener(|app, _, window, cx| {
                    app.refresh_key_review(window, cx);
                })),
            );
        }
        view
    }

    fn connection(&self, cx: &mut Context<Self>) -> AnyElement {
        let message = match self.store().map(Store::state) {
            Some(Connection::Connecting) => {
                return div().text_sm().child("Connecting…").into_any_element();
            }
            Some(Connection::SignInRequired) => div().text_sm().child(SIGN_IN_TO_RUNTIME),
            Some(Connection::Closed(reason)) => div()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(reason.clone()),
            _ => return div().into_any_element(),
        };
        column()
            .child(message)
            .child(
                button(
                    "reconnect",
                    if self.busy {
                        "Reconnecting…"
                    } else {
                        "Reconnect"
                    },
                )
                .disabled(self.busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    if let Some(scope) = app.scope.clone() {
                        app.connect_scope(scope, window, cx);
                    }
                })),
            )
            .into_any_element()
    }

    fn conversation(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store();
        let owner = self.owner();
        let transcript = owner.and_then(|id| store?.transcript(id));
        let title = owner
            .and_then(|id| store?.threads().iter().find(|thread| thread.id == id))
            .map_or(
                if owner.is_some() {
                    "Session"
                } else {
                    "New conversation"
                },
                |thread| thread.title(),
            );
        #[cfg(target_os = "android")]
        let running = transcript.is_some_and(|transcript| transcript.active_turn().is_some());
        #[cfg(target_os = "android")]
        let can_send =
            self.can_submit() && store.is_some_and(|store| !store.draft(owner).trim().is_empty());
        let older = owner
            .filter(|_| {
                transcript
                    .is_some_and(|transcript| transcript.has_older() && !transcript.is_loading())
            })
            .map(str::to_owned);
        let weak = cx.weak_entity();
        // Only the opened thread's signed detail projection is read, and only the
        // labels it already carries. A missing or malformed entry leaves the rest
        // of the conversation untouched.
        let memory_activity = owner.and_then(|id| {
            let labels = ox_desk_core::memory::recent_activity_labels(
                store?.session_mark(id, "memory_activity")?,
                3,
            );
            (!labels.is_empty()).then_some(labels)
        });

        column()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title.to_owned()),
            )
            .when_some(memory_activity, |view, labels| {
                view.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().secondary)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("Recent memory activity"),
                        )
                        .children(labels.into_iter().map(|label| {
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(label.to_owned())
                        })),
                )
            })
            .child(self.connection(cx))
            .when_some(store.and_then(Store::notice), |view, notice| {
                view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(notice.to_owned()),
                )
            })
            .when_some(
                transcript.and_then(|transcript| transcript.error()),
                |view, error| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(error.to_owned()),
                    )
                },
            )
            .when_some(older, |view, thread| {
                view.child(button("older", "Load older messages").on_click(cx.listener(
                    move |app, _, window, cx| {
                        app.action(Action::LoadOlder(thread.clone()), window, cx);
                    },
                )))
            })
            .child(
                list(self.list.clone(), move |index, _, cx| {
                    weak.upgrade().map_or_else(
                        || div().into_any_element(),
                        |app| app.read(cx).message_row(index),
                    )
                })
                .min_h_0()
                .flex_1(),
            )
            .when_some(self.ask(), |view, ask| view.child(self.approval(ask, cx)))
            .children({
                #[cfg(target_os = "ios")]
                let controls: [AnyElement; 0] = [];
                #[cfg(target_os = "android")]
                let controls = [
                    keyboard_on_tap(
                        Textarea::new(&self.composer),
                        self.composer.read(cx).focus_handle(cx),
                    )
                    .into_any_element(),
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .when_some(owner.filter(|_| running).map(str::to_owned), |row, id| {
                            row.child(button("stop", "Stop").danger().on_click(cx.listener(
                                move |app, _, window, cx| {
                                    app.action(Action::Stop(id.clone()), window, cx);
                                },
                            )))
                        })
                        .child(
                            button("send", if running { "Steer" } else { "Send" })
                                .primary()
                                .disabled(!can_send)
                                .on_click(cx.listener(|app, _, window, cx| app.submit(window, cx))),
                        )
                        .into_any_element(),
                ];
                controls
            })
    }

    fn approval(&self, ask: &ox_desk_core::asks::Ask, cx: &mut Context<Self>) -> impl IntoElement {
        let review = self.reviewed_ask(&ask.id);
        let mut pane = column()
            .p_2()
            .rounded_md()
            .bg(cx.theme().secondary)
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(ask.title().to_owned()),
            )
            .when(!ask.detail.is_empty(), |card| {
                card.child(div().text_sm().child(ask.detail.clone()))
            });
        if let Some(command) = &ask.command {
            pane = pane.child(div().text_sm().child(command.command.clone()));
        }
        pane = pane.children(ask.decisions().iter().enumerate().map(|(index, decision)| {
            let review = review.clone();
            let label = match &decision.detail {
                Some(detail) => format!("{}. {detail}", decision.label),
                None => decision.label.clone(),
            };
            column()
                .when_some(decision.detail.as_ref(), |choice, detail| {
                    choice.child(div().text_sm().child(detail.clone()))
                })
                .child(
                    button(("decision", index), decision.label.clone())
                        .accessibility_label(label)
                        .disabled(review.is_none())
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if let Some(review) = &review
                                && app.review_is_current(review, cx)
                            {
                                app.action(Action::AnswerAsk(review.id.clone(), index), window, cx);
                            }
                        })),
                )
        }));
        if let Some((form_review, fields)) = self
            .question_fields
            .as_ref()
            .filter(|(form_review, _)| Some(form_review) == review.as_ref())
        {
            let form_review = form_review.clone();
            let ready = fields
                .iter()
                .all(|field| !field.read(cx).value().trim().is_empty());
            pane = pane
                .children(ask.questions.iter().zip(fields).enumerate().map(
                    |(index, (question, field))| {
                        let choices = question.options.as_deref().unwrap_or_default();
                        column()
                            .child(question.question.clone())
                            .children(choices.iter().enumerate().map(|(item, choice)| {
                                let field = field.clone();
                                let label = choice.label.clone();
                                let multi = question.multi_select;
                                let selected =
                                    choice_selected(&field.read(cx).value(), &label, multi);
                                button(("question-choice", index * 100 + item), label.clone())
                                    .selected(selected)
                                    .on_click(cx.listener(move |_, _, window, cx| {
                                        field.update(cx, |input, cx| {
                                            let answer =
                                                toggle_choice(&input.value(), &label, multi);
                                            input.set_value(answer, window, cx)
                                        });
                                        cx.notify();
                                    }))
                            }))
                            .child(keyboard_on_tap(
                                Input::new(field)
                                    .disabled(!choices.is_empty() && !question.is_other),
                                field.read(cx).focus_handle(cx),
                            ))
                    },
                ))
                .child(
                    button("answer-questions", "Send answers")
                        .primary()
                        .disabled(!ready)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if !app.review_is_current(&form_review, cx) {
                                return;
                            }
                            if let Some((_, fields)) = app
                                .question_fields
                                .as_ref()
                                .filter(|(review, _)| review == &form_review)
                            {
                                let values = fields
                                    .iter()
                                    .map(|field| field.read(cx).value().to_string())
                                    .collect();
                                app.action(
                                    Action::AnswerQuestions(form_review.id.clone(), values),
                                    window,
                                    cx,
                                );
                            }
                        })),
                );
        }
        column()
            .id("approval")
            .max_h(relative(0.5))
            .overflow_y_scroll()
            .child(pane.flex_shrink_0())
    }

    fn message_row(&self, index: usize) -> AnyElement {
        let Some(transcript) = self.owner().and_then(|id| self.store()?.transcript(id)) else {
            return div().into_any_element();
        };
        match transcript.row(index) {
            Some(Row::Message(key)) => transcript
                .entry(key)
                .map(|entry| message(&key.item, &entry.item, &entry.output))
                .unwrap_or_else(|| div().into_any_element()),
            Some(Row::Tools(keys)) => column()
                .children(keys.iter().filter_map(|key| {
                    transcript
                        .entry(key)
                        .map(|entry| message(&key.item, &entry.item, &entry.output))
                }))
                .into_any_element(),
            None => div().into_any_element(),
        }
    }
}

fn message(id: &str, item: &Item, output: &str) -> AnyElement {
    let (label, text, markdown) = match item {
        Item::UserMessage { content } => (
            "You",
            content
                .iter()
                .filter_map(|part| part.text.as_deref().or(part.path.as_deref()))
                .collect::<Vec<_>>()
                .join("\n"),
            false,
        ),
        Item::AgentMessage { text, .. } => ("Agent", text.clone(), true),
        Item::Reasoning { summary } => ("Thinking", summary.join("\n"), false),
        Item::Plan { text } => ("Plan", text.clone(), true),
        Item::CommandExecution {
            command,
            status,
            aggregated_output,
            ..
        } => (
            "Command",
            format!(
                "{command}\n{status}\n{}",
                excerpt(if output.is_empty() {
                    aggregated_output.as_deref().unwrap_or_default()
                } else {
                    output
                })
            ),
            false,
        ),
        Item::FileChange { status, changes } => (
            "Files",
            format!(
                "{status}\n{}",
                changes
                    .iter()
                    .map(|change| change.path.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
            false,
        ),
        Item::AgentOperation { tool, status, .. } | Item::ToolCall { tool, status } => {
            ("Tool", format!("{tool} · {status}"), false)
        }
        Item::McpToolCall {
            tool,
            server,
            status,
        } => ("Tool", format!("{server}/{tool} · {status}"), false),
        Item::WebSearch { query } => ("Search", query.clone(), false),
        Item::Unknown { kind, status } => ("Activity", format!("{kind} · {status}"), false),
    };
    column()
        .py_2()
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(label),
        )
        .child(if markdown {
            TextView::markdown(SharedString::from(id.to_owned()), text).into_any_element()
        } else {
            div().text_sm().child(text).into_any_element()
        })
        .into_any_element()
}

fn excerpt(text: &str) -> String {
    match text.char_indices().nth(4_000) {
        Some((end, _)) => format!("{}\n…", &text[..end]),
        None => text.to_owned(),
    }
}
