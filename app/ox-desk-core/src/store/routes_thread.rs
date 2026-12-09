//! The operator's explicit model choice belongs to one thread on one billing provider.
use super::{Pending, Route, Store};
use crate::runtime::Billing;
use crate::{changed::Changed, codex::request::Call};
use serde::Deserialize;
use std::io;

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Effort {
    pub reasoning_effort: String,
    #[serde(default)]
    pub description: String,
}
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ModelInfo {
    pub label: String,
    pub input_modalities: Option<Vec<String>>,
    pub efforts: Vec<Effort>,
    pub default_effort: Option<String>,
    pub default_tier: Option<String>,
    /// Position in the runtime's own model list: that order is its preferred one.
    #[serde(default)]
    pub rank: Option<u32>,
    /// The runtime marks this entry as its default model.
    #[serde(default)]
    pub is_default: bool,
    /// The concrete model id a symbolic entry such as Claude's `default` resolves to.
    #[serde(default)]
    pub resolved: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Options {
    pub model: String,
    pub effort: Option<String>,
    pub tier: Option<String>,
}
#[derive(Clone, Debug, serde::Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", schemars(rename = "ModelChoice"))]
pub enum Choice {
    Model(String),
    Effort(String),
    Speed(Option<String>),
}

impl Store {
    /// Reserve the next-session settings for an independent host dispatch.
    pub fn swap_draft_launch_settings(
        &mut self,
        access: Option<crate::runtime::Access>,
        options: Option<Options>,
    ) -> (Option<crate::runtime::Access>, Option<Options>) {
        (
            std::mem::replace(&mut self.next_preset, access),
            std::mem::replace(&mut self.next_options, options),
        )
    }

    pub fn thread_route(&self, id: Option<&str>) -> Route {
        if let Some(remote) = self.remote() {
            return id
                .and_then(|id| remote.routes.get(id))
                .unwrap_or(&self.profile.route)
                .clone();
        }
        if self.is_session_scoped() || self.is_antigravity() || self.is_opencode() {
            return self.profile.route.clone();
        }
        let Billing::Api(alias) = &self.profile.route.billing else {
            return Route::CODEX_SUBSCRIPTION;
        };
        let current = match id {
            Some(id) => self.authorized_models.get(id),
            None => self.next_options.as_ref().map(|options| &options.model),
        };
        Route::codex_api(current.unwrap_or(alias).clone())
    }
    pub fn options(&self, thread: Option<&str>) -> Options {
        if let Some(r) = self.remote() {
            return match thread {
                Some(id) => r.options.get(id).cloned().unwrap_or_else(|| Options {
                    model: self
                        .catalog
                        .get(id)
                        .and_then(|row| row.model.clone())
                        .unwrap_or_default(),
                    ..Options::default()
                }),
                None => self.next_options.clone().unwrap_or_default(),
            };
        }
        if self.is_opencode()
            && let Billing::Api(alias) = &self.profile.route.billing
        {
            return Options {
                model: alias.clone(),
                ..Options::default()
            };
        }
        let mut caps = self.command_caps(thread);
        if caps.model.is_empty()
            && self.is_session_scoped()
            && let Billing::Api(alias) = &self.profile.route.billing
        {
            // The billing route already identifies the model before stock sends its schema.
            caps.model.clone_from(alias);
        }

        match thread {
            Some(id) => {
                let transcript = self.transcript(id);
                Options {
                    model: self
                        .resume_models
                        .get(id)
                        .cloned()
                        .or_else(|| transcript.and_then(|t| t.model.clone()))
                        .or_else(|| self.catalog.get(id).and_then(|row| row.model.clone()))
                        .unwrap_or(caps.model),
                    effort: transcript.and_then(|t| t.effort.clone()),
                    tier: transcript.and_then(|t| t.tier.clone()),
                }
            }
            None => self.draft_launch_options().unwrap_or(Options {
                model: caps.model,
                effort: None,
                tier: caps.tier,
            }),
        }
    }
    /// Read and save this harness's start model in `file` (`crate::start_models`).
    /// `None`, the default, keeps nothing: new sessions start as the stock client does.
    pub fn set_start_models_file(&mut self, file: Option<std::path::PathBuf>) {
        self.start_models = file;
    }
    /// Mark the launches that follow as automated (workers, handoffs, routines) or not,
    /// returning the previous mark. An automated launch without a model of its own
    /// never takes the saved start model, which belongs to a person's new conversations.
    pub fn set_automated_launch(&mut self, automated: bool) -> bool {
        std::mem::replace(&mut self.automated_launch, automated)
    }
    /// What the next new session launches with: the draft's own choice, else the
    /// harness's saved start model. `None` launches it as its stock client would.
    pub(super) fn draft_launch_options(&self) -> Option<Options> {
        self.next_options
            .clone()
            .or_else(|| self.saved_start_options())
    }
    /// The saved start model of this harness, while this route can still launch it.
    fn saved_start_options(&self) -> Option<Options> {
        let runtime = self.profile.route.runtime;
        if self.automated_launch
            || self.remote().is_some()
            || self.profile.route.is_api()
            || !crate::start_models::applies(runtime)
        {
            return None;
        }
        let model = crate::start_models::read_at(self.start_models.as_deref()?, runtime)?;
        let caps = self.command_caps(None);
        let info = caps.models.get(&model);
        match runtime {
            // Both pass any model name at launch, as their terminal clients accept.
            crate::runtime::Runtime::Claude | crate::runtime::Runtime::Antigravity => {
                if !crate::claude_models::valid_model(&model) {
                    return None;
                }
                Some(Options {
                    model,
                    ..Options::default()
                })
            }
            // Codex names its models in its own list. Before that list arrives the
            // saved name is used as is; once it has arrived it must be listed.
            crate::runtime::Runtime::Codex => {
                if !caps.models.is_empty() && info.is_none() {
                    return None;
                }
                Some(Options {
                    effort: info.and_then(|i| i.default_effort.clone()),
                    tier: info.and_then(|i| i.default_tier.clone()),
                    model,
                })
            }
            crate::runtime::Runtime::OpenCode => None,
        }
    }
    /// The model a person's `action` explicitly chooses for the new-conversation
    /// draft: the model picker, or `/model <id>` sent from the composer
    /// (`ExecuteCommand`), the palette (`PaletteCommand`) or a client's native
    /// command (`NativeCommand`). Read it before the action runs, since running the
    /// composer's command clears the draft, and save it with `remember_start_model`
    /// only once the action succeeded.
    pub fn draft_model_choice(&self, action: &crate::actions::Action) -> Option<String> {
        use crate::actions::Action;
        let command = |text: &str| match self.parse_command(None, text) {
            Some(crate::slash::Action::Native(crate::slash::NativeCommand::Model(model))) => {
                Some(model)
            }
            _ => None,
        };
        match action {
            Action::ModelOptions(None, Choice::Model(model)) => Some(model.clone()),
            Action::PaletteCommand(None, text) | Action::NativeCommand(None, text) => command(text),
            Action::ExecuteCommand(None) => command(self.draft(None)),
            _ => None,
        }
    }
    /// Save an explicit choice of model for a new conversation as this harness's
    /// start model. Choosing the harness's own default clears it, so the next new
    /// session again starts the way its stock client does.
    pub fn remember_start_model(&mut self, model: &str) -> io::Result<()> {
        let runtime = self.profile.route.runtime;
        let Some(file) = self.start_models.clone() else {
            return Ok(());
        };
        if self.remote().is_some()
            || self.profile.route.is_api()
            || !crate::start_models::applies(runtime)
        {
            return Ok(());
        }
        let stock = model == "default"
            || self
                .command_caps(None)
                .models
                .get(model)
                .is_some_and(|m| m.is_default);
        crate::start_models::write_at(&file, runtime, (!stock).then_some(model))
    }
    pub fn same_model_route(&self, model: &str) -> bool {
        match &self.profile.route.billing {
            Billing::Subscription => true,
            Billing::Api(active)
                if self.profile.route.runtime == crate::runtime::Runtime::OpenCode =>
            {
                active == model
            }
            Billing::Api(active)
                if self.is_session_scoped() || self.profile.provider == "codeox" =>
            {
                crate::runtime::same_api_provider(active, model)
            }
            Billing::Api(_) => true, // One directly configured legacy Responses provider.
        }
    }
    pub(super) fn expected_alias(&self, thread: &str) -> Option<&str> {
        if let Some(remote) = self.remote()
            && let Some(route) = remote.routes.get(thread)
        {
            return match &route.billing {
                Billing::Api(alias) => Some(alias),
                Billing::Subscription => None,
            };
        }
        match &self.profile.route.billing {
            Billing::Subscription => None,
            Billing::Api(default) => Some(self.authorized_models.get(thread).unwrap_or(default)),
        }
    }
    pub fn changing_options(&self, id: &str) -> bool {
        if let Some(r) = self.remote() {
            return r.changing.contains(id)
                || r.unconfirmed_options.values().any(|thread| thread == id);
        }
        if self.is_antigravity() {
            return self.antigravity_configuring(id);
        }
        self.pending
            .values()
            .any(|(_, p)| matches!(p,Pending::Options(owner,_) if owner==id))
    }
    pub fn choose(&mut self, owner: Option<&str>, choice: Choice) -> io::Result<()> {
        if self.remote().is_some() {
            return self
                .dispatch_remote(crate::actions::Action::ModelOptions(
                    owner.map(str::to_owned),
                    choice,
                ))
                .map(|_| ());
        }
        if !(self.can_send(owner) || owner.is_some_and(|id| self.can_configure_saved_claude(id)))
            || owner.is_some_and(|id| self.changing_options(id))
        {
            return Err(io::Error::other("Wait for the pending thread settings."));
        }
        if self.is_antigravity() {
            return self.antigravity_choose(owner, choice);
        }
        if self.is_session_scoped() {
            return self.claude_choose(owner, choice);
        }
        let caps = self.command_caps(owner);
        if owner.is_some() && !caps.methods.contains("thread/settings/update") {
            return Err(io::Error::other(
                "The installed runtime cannot change model settings on an open thread.",
            ));
        }
        let mut next = self.options(owner);
        match choice {
            Choice::Model(id) => {
                // `/model default` names the model Codex marks as its default.
                let id = if id == "default" && !caps.models.contains_key(&id) {
                    caps.models
                        .iter()
                        .find(|(_, m)| m.is_default)
                        .map_or(id, |(default, _)| default.clone())
                } else {
                    id
                };
                let info = caps
                    .models
                    .get(&id)
                    .ok_or_else(|| io::Error::other("This model is unavailable."))?;
                if !self.same_model_route(&id) {
                    return Err(io::Error::other(
                        "Open a new session on this model’s billing route.",
                    ));
                }
                next = Options {
                    model: id,
                    effort: info.default_effort.clone(),
                    tier: info.default_tier.clone(),
                };
            }
            Choice::Effort(id) => {
                if !caps
                    .models
                    .get(&next.model)
                    .is_some_and(|m| m.efforts.iter().any(|e| e.reasoning_effort == id))
                {
                    return Err(io::Error::other(
                        "This model does not advertise that reasoning effort.",
                    ));
                }
                next.effort = Some(id);
            }
            Choice::Speed(tier) => {
                if !caps.speed {
                    return Err(io::Error::other(
                        "The installed runtime does not support changing speed.",
                    ));
                }
                if tier.as_deref().is_some_and(|id| {
                    !caps
                        .catalog
                        .get(&next.model)
                        .is_some_and(|tiers| tiers.iter().any(|t| t.id == id))
                }) {
                    return Err(io::Error::other(
                        "This model does not advertise that speed.",
                    ));
                }
                next.tier = tier;
            }
        }
        if let Some(id) = owner {
            self.request(
                Call::Options {
                    thread: id.into(),
                    options: next.clone(),
                },
                Pending::Options(id.into(), next),
            )?;
        } else {
            self.next_options = Some(next);
        }
        Ok(())
    }
    pub(super) fn apply_options(&mut self, id: &str, next: Options) {
        if let Some(t) = self.transcripts.get_mut(id).filter(|t| t.is_ready()) {
            if self.profile.route.is_api() {
                self.authorized_models.insert(id.into(), next.model.clone());
            }
            if let Some(row) = self.catalog.get_mut(id) {
                row.model = Some(next.model.clone());
                self.catalog_revision += 1;
                self.changed.mark(Changed::THREADS);
            }
            t.error = None;
            t.model = Some(next.model);
            t.effort = next.effort;
            t.tier = next.tier;
            t.send_options = true;
        }
    }
}

/// Every way a person chooses a new conversation's model, run as the host runs them.
#[cfg(test)]
pub(crate) mod draft_model_paths {
    use super::{Choice, Store};
    use crate::{actions::Action, runtime::Runtime};
    use std::path::Path;

    /// What `ox-host`'s `Engine::act` does with a person's action: read the draft
    /// model choice first, then save it only if the action succeeded.
    fn act_as_person(store: &mut Store, action: Action) -> std::io::Result<()> {
        let model = store.draft_model_choice(&action);
        store.dispatch(action)?;
        if let Some(model) = model {
            store.remember_start_model(&model)?;
        }
        Ok(())
    }

    /// The draft's model through `path`: the picker, or `/model <model>` from the
    /// palette, a client's native command or the composer.
    fn choose(store: &mut Store, path: &str, model: &str) -> std::io::Result<()> {
        let command = format!("/model {model}");
        let action = match path {
            "picker" => Action::ModelOptions(None, Choice::Model(model.into())),
            "palette" => Action::PaletteCommand(None, command),
            "native" => Action::NativeCommand(None, command),
            "composer" => {
                store.edit(None, command);
                Action::ExecuteCommand(None)
            }
            _ => unreachable!(),
        };
        act_as_person(store, action)
    }

    /// For every path: a successful choice saves `chosen` as `runtime`'s start model,
    /// `/model default` (or the picker's Default) clears it again, and a choice the
    /// harness refuses (`refused`) saves nothing. A command aimed at an open thread is
    /// never a draft choice.
    pub(crate) fn every_path_saves_and_clears_the_start_model(
        mut open: impl FnMut(&Path) -> Store,
        runtime: Runtime,
        chosen: &str,
        refused: &str,
    ) {
        for path in ["picker", "palette", "native", "composer"] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join(crate::start_models::FILE);
            let saved = || crate::start_models::read_at(&file, runtime);
            let mut store = open(dir.path());
            store.set_start_models_file(Some(file.clone()));

            choose(&mut store, path, chosen).unwrap_or_else(|e| panic!("{path}: {e}"));
            assert_eq!(saved().as_deref(), Some(chosen), "{path} saves");
            assert_eq!(store.options(None).model, chosen, "{path} applies");

            assert!(choose(&mut store, path, refused).is_err(), "{path} refuses");
            assert_eq!(saved().as_deref(), Some(chosen), "{path}: refused, kept");

            choose(&mut store, path, "default").unwrap_or_else(|e| panic!("{path}: {e}"));
            assert_eq!(saved(), None, "{path}: default clears");

            for owned in [
                Action::PaletteCommand(Some("thread".into()), format!("/model {chosen}")),
                Action::NativeCommand(Some("thread".into()), format!("/model {chosen}")),
                Action::ExecuteCommand(Some("thread".into())),
                Action::ModelOptions(Some("thread".into()), Choice::Model(chosen.into())),
            ] {
                assert_eq!(store.draft_model_choice(&owned), None, "{owned:?}");
            }
            for other in ["/status", "/new", "hello"] {
                let action = Action::PaletteCommand(None, other.into());
                assert_eq!(store.draft_model_choice(&action), None, "{other}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        codex::{history::ReadThread, notice::Notification},
        links::codex::{Launch, Link},
        store::{Connection, Profile},
    };
    use serde_json::json;

    fn api_store() -> Store {
        let project = std::env::temp_dir();
        let link = Link::spawn(
            Launch {
                executable: "/bin/cat".into(),
                arguments: vec![],
                directory: project.clone(),
                path: "/usr/bin:/bin".into(),
            },
            |_| {},
        )
        .unwrap();
        let mut store = Store::open(
            Profile {
                project,
                route: Route::codex_api("first/demo".into()),
                provider: "codeox".into(),
            },
            link,
        )
        .unwrap();
        store.state = Connection::Ready;
        store
    }

    #[test]
    fn cold_api_history_requires_saved_model_and_child_binding_requires_known_parent() {
        let mut store = api_store();
        let mut row: crate::codex::history::ThreadRow = serde_json::from_value(json!({
            "id":"root","cwd":store.profile.project,"modelProvider":"codeox"
        }))
        .unwrap();
        store.checked_read(
            "root",
            ReadThread {
                guardian: false,
                thread: Box::new(row.clone()),
            },
        );
        assert!(
            store
                .transcript("root")
                .unwrap()
                .error()
                .unwrap()
                .contains("unknown")
        );
        assert!(!store.can_send(Some("root")));

        row.id = "child".into();
        row.parent_thread_id = Some("root".into());
        store.record_lineage(&row);
        assert!(!store.authorized_models.contains_key("child"));
        store
            .authorized_models
            .insert("root".into(), "first/alternate".into());
        store.record_lineage(&row);
        assert_eq!(store.expected_alias("child"), Some("first/alternate"));
        row.id = "foreign".into();
        row.model = Some("second/demo".into());
        store.record_lineage(&row);
        assert!(!store.authorized_models.contains_key("foreign"));
    }

    #[test]
    fn a_late_model_acknowledgement_does_not_change_a_closed_owner() {
        let mut store = api_store();
        let thread = store.transcripts.entry("root".into()).or_default();
        thread.ready = true;
        thread.verified = true;
        thread.model = Some("first/demo".into());
        store
            .notification(Notification::Closed("root".into()))
            .unwrap();
        store.apply_options(
            "root",
            Options {
                model: "first/alternate".into(),
                ..Default::default()
            },
        );
        assert!(!store.can_send(Some("root")));
        assert_eq!(store.options(Some("root")).model, "first/demo");
        assert!(
            store
                .transcript("root")
                .unwrap()
                .error()
                .unwrap()
                .contains("closed")
        );
    }
}
