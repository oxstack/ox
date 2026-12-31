//! Identity and user-facing types shared by native workbench runtimes.
use serde::{Deserialize, Serialize};

#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    #[default]
    Codex,
    Claude,
    Antigravity,
    OpenCode,
    Oxa,
}

impl Runtime {
    pub const ALL: [Self; 5] = [
        Self::Codex,
        Self::Claude,
        Self::Antigravity,
        Self::OpenCode,
        Self::Oxa,
    ];
    pub const ACCOUNT_BACKED: [Self; 3] = [Self::Codex, Self::Claude, Self::Antigravity];

    pub fn routes(aliases: &[String]) -> impl Iterator<Item = Route> + '_ {
        // API-only harnesses require the execution host to advertise their routes.
        Self::ACCOUNT_BACKED.into_iter().flat_map(move |runtime| {
            let aliases = if runtime.supports_api() { aliases } else { &[] };
            std::iter::once(runtime.route(None)).chain(
                aliases
                    .iter()
                    .map(move |alias| runtime.route(Some(alias.clone()))),
            )
        })
    }
    pub fn supports_api(self) -> bool {
        self != Self::Antigravity
    }
    pub fn api_only(self) -> bool {
        matches!(self, Self::OpenCode | Self::Oxa)
    }
    /// Whether a worker can run on this runtime, and its sessions can start and
    /// manage workers with the OX tools. Codex, Claude Code, Antigravity (Terms §6),
    /// and hosted OpenCode all support OX workers.
    pub fn supports_workers(self) -> bool {
        matches!(
            self,
            Self::Codex | Self::Claude | Self::Antigravity | Self::OpenCode
        )
    }
    pub fn route(self, alias: Option<String>) -> Route {
        Route {
            runtime: self,
            billing: alias.map_or(Billing::Subscription, Billing::Api),
        }
    }
    pub fn supports_session_moves(self) -> bool {
        matches!(self, Self::Codex | Self::Claude | Self::OpenCode)
    }
    pub fn executable(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "agy",
            Self::OpenCode => "opencode",
            Self::Oxa => "oxa-host",
        }
    }
    pub fn account(self) -> &'static str {
        match self {
            Self::Codex => "ChatGPT",
            Self::Claude => "Claude",
            Self::Antigravity => "Google",
            Self::OpenCode => "OX API",
            Self::Oxa => "OX API",
        }
    }
    pub fn install_guide(self) -> &'static str {
        match self {
            Self::Codex => "https://developers.openai.com/codex/cli/",
            Self::Claude => "https://code.claude.com/docs/en/setup",
            Self::Antigravity => "https://antigravity.google/docs/cli/",
            Self::OpenCode => "https://opencode.ai/docs/",
            Self::Oxa => "https://github.com/oxstack/oxa",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Antigravity => "Antigravity",
            Self::OpenCode => "OpenCode",
            Self::Oxa => "Oxa",
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    Subscription,
    Api(String),
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Route {
    pub runtime: Runtime,
    pub billing: Billing,
}

pub const ACP_ROUTE_PREFIX: &str = "acp:";

/// The provider prefix identifies the account billed by an OX API model.
pub fn same_api_provider(active: &str, model: &str) -> bool {
    active == model
        || active
            .split_once('/')
            .zip(model.split_once('/'))
            .is_some_and(|((a, _), (b, _))| !a.is_empty() && a == b)
}

impl Route {
    pub const CODEX_SUBSCRIPTION: Self = Self {
        runtime: Runtime::Codex,
        billing: Billing::Subscription,
    };

    pub fn codex_api(alias: String) -> Self {
        Self {
            runtime: Runtime::Codex,
            billing: Billing::Api(alias),
        }
    }

    pub fn acp_profile(name: impl AsRef<str>) -> Self {
        Self {
            runtime: Runtime::Antigravity,
            billing: Billing::Api(format!("{ACP_ROUTE_PREFIX}{}", name.as_ref())),
        }
    }

    pub fn acp_profile_name(&self) -> Option<&str> {
        match (&self.billing, self.runtime) {
            (Billing::Api(tag), Runtime::Antigravity) => tag
                .strip_prefix(ACP_ROUTE_PREFIX)
                .filter(|name| crate::links::acp::validate_profile_name(name).is_ok()),
            _ => None,
        }
    }

    pub fn is_acp_profile(&self) -> bool {
        self.acp_profile_name().is_some()
    }

    pub fn is_api(&self) -> bool {
        matches!(self.billing, Billing::Api(_)) && !self.is_acp_profile()
    }

    pub fn label(&self) -> String {
        if let Some(profile) = self.acp_profile_name() {
            return format!("ACP · {profile}");
        }
        match (&self.billing, self.runtime) {
            (Billing::Subscription, Runtime::Codex) => "ChatGPT subscription".into(),
            (Billing::Subscription, Runtime::Claude) => "Claude subscription".into(),
            (Billing::Subscription, Runtime::Antigravity) => "Google Antigravity".into(),
            (Billing::Api(alias), Runtime::Codex) => format!("OX API · {alias}"),
            (Billing::Api(alias), Runtime::Claude) => format!("Claude Code · OX API · {alias}"),
            (Billing::Api(_), Runtime::Antigravity) => "Antigravity · unsupported route".into(),
            (Billing::Api(alias), Runtime::OpenCode) => format!("OpenCode · OX API · {alias}"),
            (Billing::Api(alias), Runtime::Oxa) => format!("Oxa · OX API · {alias}"),
            (Billing::Subscription, Runtime::Oxa) => "Oxa · unsupported route".into(),
            (Billing::Subscription, Runtime::OpenCode) => "OpenCode · unsupported route".into(),
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum RequestId {
    Number(i64),
    Text(String),
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Access {
    ReadOnly,
    Workspace,
    AutoReview,
    Yolo,
    Configured,
    Default,
    Auto,
    AcceptEdits,
    Plan,
    DontAsk,
    BypassPermissions,
}

impl Access {
    pub fn choices(runtime: Runtime) -> &'static [Self] {
        match runtime {
            Runtime::Codex => &[
                Self::ReadOnly,
                Self::Workspace,
                Self::AutoReview,
                Self::Yolo,
            ],
            Runtime::Claude => &[
                Self::Default,
                Self::Auto,
                Self::AcceptEdits,
                Self::Plan,
                Self::BypassPermissions,
            ],
            Runtime::Antigravity => &[
                Self::Default,
                Self::Auto,
                Self::AcceptEdits,
                Self::Plan,
                Self::Yolo,
            ],
            // `Default` leaves the session to the operator's own OpenCode rules.
            Runtime::OpenCode => &[Self::Default, Self::ReadOnly, Self::Workspace, Self::Yolo],
            Runtime::Oxa => &[Self::ReadOnly, Self::Workspace, Self::Yolo],
        }
    }
    pub fn bypasses_permissions(self) -> bool {
        matches!(self, Self::Yolo | Self::BypassPermissions)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Auto => "Auto",
            Self::AcceptEdits => "Accept edits",
            Self::Plan => "Plan mode",
            Self::DontAsk => "Don't ask",
            Self::BypassPermissions => "YOLO",
            Self::ReadOnly => "Read only",
            Self::Workspace => "Workspace",
            Self::AutoReview => "Auto-review",
            Self::Yolo => "YOLO",
            Self::Configured => "Configured",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Default => "Use the agent’s default permission prompts.",
            Self::Auto => "Let the agent’s classifier review tool actions before they run.",
            Self::AcceptEdits => "Let the agent apply edits without asking about each edit.",
            Self::Plan => "Let the agent explore and plan before making changes.",
            Self::DontAsk => "Deny tools that would prompt; run only pre-approved actions.",
            Self::BypassPermissions => "Bypass permissions: run Claude Code tools without prompts.",
            Self::ReadOnly => "Read files. Ask before writing or running outside the sandbox.",
            Self::Workspace => "Edit the workspace. Ask you before leaving the sandbox.",
            Self::AutoReview => "Edit the workspace. Let Codex review approval requests.",
            Self::Yolo => "Full filesystem and network access. Run commands without approval.",
            Self::Configured => "Use the active Codex permission settings.",
        }
    }
}

/// Stock CLI arguments, with the verified provider and native session identity.
pub fn terminal_args(route: &Route, provider: &str, thread: Option<&str>) -> Vec<String> {
    if route.runtime.api_only() {
        return Vec::new();
    }
    if route.runtime == Runtime::Antigravity {
        let mut args = vec![route.runtime.executable().into()];
        if let Some(id) = thread {
            args.extend(["--resume".into(), id.into()]);
        }
        return args;
    }
    if route.runtime == Runtime::Claude {
        let mut args = vec!["claude".into()];
        match &route.billing {
            // No `--permission-mode`: the terminal starts in Claude Code's own default.
            Billing::Subscription => args.push("--subscription".into()),
            Billing::Api(alias) => args.extend(["--model".into(), alias.clone()]),
        }
        if let Some(id) = thread {
            args.extend(["--resume".into(), id.into()]);
        }
        return args;
    }
    let mut args = crate::codex::launch_args(route, provider);
    args.push("--no-daemon".into());
    if let Some(id) = thread {
        args.extend(["resume".into(), "--".into(), id.into()]);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_has_one_native_account_route() {
        let routes: Vec<_> = Runtime::routes(&["test/model".into()]).collect();
        assert_eq!(routes.len(), 5);
        assert_eq!(routes[4], Runtime::Antigravity.route(None));
        assert_eq!(
            serde_json::to_value(Runtime::Antigravity).unwrap(),
            "antigravity"
        );
    }
}
