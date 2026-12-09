//! The reasoning-effort and speed rows the host advertises for one
//! conversation's current model.
//!
//! The host publishes its exact `Capabilities` and the thread's confirmed
//! `Options`; this module turns those into rows and answers whether a row is
//! still advertised. Nothing here draws, chooses or defaults by itself: an
//! effort row exists only for an advertised effort, and speed offers
//! `Default` only when the host advertises speed support. All of it is tested
//! on the build machine.
//!
//! The same screen serves the new-conversation draft before its first
//! message: its model is the one the host launches the first turn on.
use ox_desk_core::{
    host_protocol::Scope,
    slash::Capabilities,
    store::routes_thread::{Choice, Options},
};

/// The exact conversation the options screen was opened for: the pairing, the
/// scope (which carries the route) and the thread, or `None` for the draft of a
/// new conversation. Any of them changing means the open screen describes
/// something else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Binding {
    pairing_id: String,
    scope: Scope,
    thread: Option<String>,
}

impl Binding {
    pub(crate) fn new(pairing_id: String, scope: Scope, thread: Option<String>) -> Self {
        Self {
            pairing_id,
            scope,
            thread,
        }
    }
    /// The open thread, or `None` for the new-conversation draft.
    pub(crate) fn thread(&self) -> Option<&str> {
        self.thread.as_deref()
    }
    /// Whether the screen still describes what the app shows: the same pairing,
    /// scope and thread, or still the draft (`owner` is `None`).
    pub(crate) fn matches(
        &self,
        pairing_id: &str,
        scope: Option<&Scope>,
        owner: Option<&str>,
    ) -> bool {
        self.pairing_id == pairing_id && scope == Some(&self.scope) && owner == self.thread()
    }
}

/// One advertised setting row, in the order the host published it.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    /// The host's advertised label for this choice.
    pub(crate) label: String,
    /// The host's advertised description, empty when it reported none.
    pub(crate) description: String,
    /// The exact action value the row submits.
    pub(crate) choice: Choice,
    /// Whether the confirmed conversation options already hold this choice.
    pub(crate) selected: bool,
}

/// The model whose settings the host advertised, falling back to the schema's
/// current model before a thread reports one.
pub(crate) fn current_model<'a>(options: &'a Options, schema: &'a Capabilities) -> &'a str {
    if options.model.is_empty() {
        &schema.model
    } else {
        &options.model
    }
}

/// The exact efforts the current model advertises, in the host's order.
///
/// There is deliberately no synthetic `Default` effort: the host protocol has
/// no effort equivalent of `Speed(None)`, so the phone must not invent one.
pub(crate) fn efforts(caps: &Capabilities, model: &str, options: &Options) -> Vec<Row> {
    caps.model_info(model)
        .into_iter()
        .flat_map(|info| &info.efforts)
        .map(|effort| Row {
            label: effort.reasoning_effort.clone(),
            description: effort.description.clone(),
            choice: Choice::Effort(effort.reasoning_effort.clone()),
            selected: options.effort.as_deref() == Some(effort.reasoning_effort.as_str()),
        })
        .collect()
}

/// The exact speeds the host advertises for the current model.
///
/// `Default` is the host's own `Speed(None)`, shown first only when the host
/// advertises speed support. The catalog tiers follow in the host's order.
pub(crate) fn speeds(caps: &Capabilities, model: &str, options: &Options) -> Vec<Row> {
    if !caps.speed {
        return Vec::new();
    }
    let mut rows = vec![Row {
        label: "Default".into(),
        description: String::new(),
        choice: Choice::Speed(None),
        selected: options.tier.is_none(),
    }];
    rows.extend(
        caps.catalog
            .get(model)
            .into_iter()
            .flatten()
            .map(|tier| Row {
                label: if tier.name.is_empty() {
                    tier.id.clone()
                } else {
                    tier.name.clone()
                },
                description: tier.description.clone(),
                choice: Choice::Speed(Some(tier.id.clone())),
                selected: options.tier.as_deref() == Some(tier.id.as_str()),
            }),
    );
    rows
}

/// Whether the host still advertises this exact choice for `model`.
///
/// This mirrors the core's own validation: an effort must be listed for the
/// model, and a speed only exists at all when the host advertises speed.
pub(crate) fn advertised(caps: &Capabilities, model: &str, choice: &Choice) -> bool {
    match choice {
        Choice::Effort(id) => caps
            .model_info(model)
            .is_some_and(|info| info.efforts.iter().any(|e| e.reasoning_effort == *id)),
        Choice::Speed(None) => caps.speed,
        Choice::Speed(Some(id)) => {
            caps.speed
                && caps
                    .catalog
                    .get(model)
                    .is_some_and(|tiers| tiers.iter().any(|tier| tier.id == *id))
        }
        Choice::Model(id) => caps.models.contains_key(id),
    }
}

/// Whether the confirmed options already hold this exact choice.
pub(crate) fn selected(options: &Options, choice: &Choice) -> bool {
    match choice {
        Choice::Effort(id) => options.effort.as_deref() == Some(id.as_str()),
        Choice::Speed(tier) => options.tier.as_deref() == tier.as_deref(),
        Choice::Model(id) => options.model == *id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        slash::Tier,
        store::routes_thread::{Effort, ModelInfo},
    };
    use std::{collections::HashMap, sync::Arc};

    fn effort(id: &str, description: &str) -> Effort {
        Effort {
            reasoning_effort: id.into(),
            description: description.into(),
        }
    }

    fn tier(id: &str, name: &str, description: &str) -> Tier {
        Tier {
            id: id.into(),
            name: name.into(),
            description: description.into(),
        }
    }

    fn capabilities(
        speed: bool,
        model: &str,
        efforts: Vec<Effort>,
        tiers: Vec<Tier>,
    ) -> Capabilities {
        Capabilities {
            speed,
            model: model.into(),
            models: Arc::new(HashMap::from([(
                model.into(),
                ModelInfo {
                    label: "Test model".into(),
                    efforts,
                    ..ModelInfo::default()
                },
            )])),
            catalog: Arc::new(HashMap::from([(model.into(), tiers)])),
            ..Capabilities::default()
        }
    }

    fn options(model: &str, effort: Option<&str>, tier: Option<&str>) -> Options {
        Options {
            model: model.into(),
            effort: effort.map(str::to_owned),
            tier: tier.map(str::to_owned),
        }
    }

    fn scope(route: ox_desk_core::runtime::Route) -> Scope {
        Scope {
            project: "/project".into(),
            route,
        }
    }

    #[test]
    fn a_draft_binding_matches_only_the_draft_of_its_scope() {
        use ox_desk_core::runtime::Runtime;
        let claude = scope(Runtime::Claude.route(None));
        let draft = Binding::new("pair".into(), claude.clone(), None);
        assert_eq!(draft.thread(), None);
        assert!(draft.matches("pair", Some(&claude), None));
        // The first message opened a thread: the screen no longer describes the draft.
        assert!(!draft.matches("pair", Some(&claude), Some("thread")));
        // The draft moved to another harness before its first message.
        let codex = scope(Runtime::Codex.route(None));
        assert!(!draft.matches("pair", Some(&codex), None));
        assert!(!draft.matches("other", Some(&claude), None));

        let thread = Binding::new("pair".into(), claude.clone(), Some("thread".into()));
        assert_eq!(thread.thread(), Some("thread"));
        assert!(thread.matches("pair", Some(&claude), Some("thread")));
        assert!(!thread.matches("pair", Some(&claude), None));
    }

    #[test]
    fn efforts_keep_the_host_order_labels_and_descriptions() {
        let caps = capabilities(
            false,
            "test",
            vec![effort("low", "Quick"), effort("high", "Deep")],
            vec![],
        );
        let rows = efforts(&caps, "test", &options("test", Some("high"), None));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "low");
        assert_eq!(rows[0].description, "Quick");
        assert!(!rows[0].selected);
        assert!(matches!(&rows[0].choice, Choice::Effort(id) if id == "low"));
        assert_eq!(rows[1].label, "high");
        assert_eq!(rows[1].description, "Deep");
        assert!(rows[1].selected);
    }

    #[test]
    fn efforts_never_invent_a_default_or_a_row_for_an_unlisted_model() {
        let caps = capabilities(false, "test", vec![], vec![]);
        assert!(efforts(&caps, "test", &options("test", None, None)).is_empty());
        assert!(efforts(&caps, "other", &options("test", None, None)).is_empty());
    }

    #[test]
    fn speed_exists_only_when_the_host_advertises_it() {
        let tiers = vec![tier("fast", "Fast", "Lower latency")];
        let unsupported = capabilities(false, "test", vec![], tiers.clone());
        assert!(speeds(&unsupported, "test", &options("test", None, None)).is_empty());

        let supported = capabilities(true, "test", vec![], tiers);
        let rows = speeds(&supported, "test", &options("test", None, None));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "Default");
        assert!(rows[0].selected);
        assert!(matches!(rows[0].choice, Choice::Speed(None)));
        assert_eq!(rows[1].label, "Fast");
        assert_eq!(rows[1].description, "Lower latency");
        assert!(!rows[1].selected);
        assert!(matches!(&rows[1].choice, Choice::Speed(Some(id)) if id == "fast"));
    }

    #[test]
    fn a_confirmed_tier_selects_only_its_advertised_row() {
        let caps = capabilities(
            true,
            "test",
            vec![],
            vec![tier("fast", "Fast", ""), tier("slow", "Slow", "")],
        );
        let rows = speeds(&caps, "test", &options("test", None, Some("fast")));
        assert!(!rows[0].selected, "Default is not selected when a tier is");
        assert!(rows[1].selected);
        assert!(!rows[2].selected);
    }

    #[test]
    fn advertised_matches_only_the_hosts_exact_list() {
        let caps = capabilities(
            true,
            "test",
            vec![effort("high", "")],
            vec![tier("fast", "Fast", "")],
        );
        assert!(advertised(&caps, "test", &Choice::Effort("high".into())));
        assert!(!advertised(&caps, "test", &Choice::Effort("medium".into())));
        assert!(advertised(&caps, "test", &Choice::Speed(None)));
        assert!(advertised(
            &caps,
            "test",
            &Choice::Speed(Some("fast".into()))
        ));
        assert!(!advertised(
            &caps,
            "test",
            &Choice::Speed(Some("other".into()))
        ));

        let no_speed = capabilities(false, "test", vec![effort("high", "")], vec![]);
        assert!(!advertised(&no_speed, "test", &Choice::Speed(None)));
    }

    #[test]
    fn selected_compares_the_confirmed_options_exactly() {
        let settings = options("test", Some("high"), None);
        assert!(selected(&settings, &Choice::Effort("high".into())));
        assert!(!selected(&settings, &Choice::Effort("low".into())));
        assert!(selected(&settings, &Choice::Speed(None)));
        assert!(!selected(&settings, &Choice::Speed(Some("fast".into()))));
        assert!(selected(&settings, &Choice::Model("test".into())));
        assert!(!selected(&settings, &Choice::Model("other".into())));
    }

    #[test]
    fn current_model_prefers_the_threads_reported_model() {
        let caps = capabilities(false, "schema", vec![], vec![]);
        assert_eq!(current_model(&options("", None, None), &caps), "schema");
        assert_eq!(
            current_model(&options("thread", None, None), &caps),
            "thread"
        );
    }

    #[test]
    fn efforts_and_advertised_support_claude_resolved_default_and_antigravity() {
        let mut models = HashMap::new();
        models.insert(
            "default".into(),
            ModelInfo {
                label: "Opus 5.5 (default)".into(),
                efforts: vec![effort("low", "Low"), effort("high", "High")],
                resolved: Some("claude-opus-5-5".into()),
                is_default: true,
                ..ModelInfo::default()
            },
        );
        let claude_caps = Capabilities {
            provider: "claude-subscription".into(),
            model: "default".into(),
            models: Arc::new(models),
            ..Capabilities::default()
        };
        let resolved_opts = options("claude-opus-5-5", Some("high"), None);
        let rows = efforts(&claude_caps, "claude-opus-5-5", &resolved_opts);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "low");
        assert!(!rows[0].selected);
        assert_eq!(rows[1].label, "high");
        assert!(rows[1].selected);
        assert!(advertised(
            &claude_caps,
            "claude-opus-5-5",
            &Choice::Effort("low".into())
        ));
        assert!(!advertised(
            &claude_caps,
            "claude-opus-5-5",
            &Choice::Effort("max".into())
        ));

        let agy_caps = capabilities(
            false,
            "gemini-4-neon",
            vec![effort("low", "Low"), effort("xhigh", "Extra high")],
            vec![],
        );
        let agy_opts = options("gemini-4-neon", Some("xhigh"), None);
        let agy_rows = efforts(&agy_caps, "gemini-4-neon", &agy_opts);
        assert_eq!(agy_rows.len(), 2);
        assert!(agy_rows[1].selected);
        assert!(speeds(&agy_caps, "gemini-4-neon", &agy_opts).is_empty());
        assert!(advertised(
            &agy_caps,
            "gemini-4-neon",
            &Choice::Effort("xhigh".into())
        ));
    }
}
