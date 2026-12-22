//! A host's starting mode. The default preserves the operator's interface settings.
use crate::{
    modes::{Decision, Level, ModeRequest, Resolved},
    runtime::Runtime,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum HostPolicy {
    #[default]
    FollowInterface,
    AlwaysRead,
    AlwaysWrite,
    AlwaysClassifier,
    AlwaysYolo,
    YoloAsksEveryTime,
}

impl HostPolicy {
    pub const ALL: [Self; 6] = [
        Self::FollowInterface,
        Self::AlwaysRead,
        Self::AlwaysWrite,
        Self::AlwaysClassifier,
        Self::AlwaysYolo,
        Self::YoloAsksEveryTime,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::FollowInterface => "Follow interface",
            Self::AlwaysRead => "Default: Read",
            Self::AlwaysWrite => "Default: Write",
            Self::AlwaysClassifier => "Default: Auto-review",
            Self::AlwaysYolo => "Default: YOLO",
            Self::YoloAsksEveryTime => "YOLO asks every time",
        }
    }
    /// The name of this policy as a choice for how new sessions start.
    pub fn choice_label(self) -> &'static str {
        match (self, self.starting_level()) {
            (_, Some(level)) => level.choice_label(),
            (Self::YoloAsksEveryTime, None) => self.label(),
            (_, None) => "Use per-agent defaults",
        }
    }
    /// What each agent's own starting mode means under this policy.
    pub fn precedence(self) -> String {
        match (self, self.starting_level()) {
            (_, Some(level)) => format!(
                "New sessions on this host start in {}. The choices for each agent apply only with Use per-agent defaults.",
                level.choice_label()
            ),
            (Self::YoloAsksEveryTime, None) => "New sessions on this host start in YOLO, and OX asks you before each one uses it. The choices for each agent apply only with Use per-agent defaults.".into(),
            (_, None) => "Each agent starts in the mode chosen for it below.".into(),
        }
    }
    /// Whether this policy decides the starting mode instead of each agent's own.
    pub fn overrides_agents(self) -> bool {
        self != Self::FollowInterface
    }
    /// What a YOLO launch does when an incoming link permits that mode.
    pub fn linked_yolo_description(self) -> &'static str {
        match self {
            Self::FollowInterface | Self::AlwaysYolo => {
                "This link can start YOLO workers when the parent has YOLO permission."
            }
            Self::YoloAsksEveryTime => {
                "YOLO workers from this link ask for approval here before starting."
            }
            Self::AlwaysRead => {
                "This host defaults inherited workers from this link to Read; explicit YOLO requests run when the link and parent permit YOLO."
            }
            Self::AlwaysWrite => {
                "This host defaults inherited workers from this link to Write; explicit YOLO requests run when the link and parent permit YOLO."
            }
            Self::AlwaysClassifier => {
                "This host defaults inherited workers from this link to Auto-review; explicit YOLO requests run when the link and parent permit YOLO."
            }
        }
    }
    pub fn parse(input: &str) -> io::Result<Self> {
        let name = input.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        let name = match name.as_str() {
            "follow" => "follow_interface",
            "default_read" => "always_read",
            "default_write"
            | "default_workspace"
            | "default_accept_edits"
            | "always_workspace"
            | "always_accept_edits" => "always_write",
            "default_classifier"
            | "default_auto_review"
            | "default_auto"
            | "always_auto_review"
            | "always_auto" => "always_classifier",
            "default_yolo" => "always_yolo",
            other => other,
        };
        serde_json::from_value(serde_json::Value::String(name.into())).map_err(|_| io::Error::other(
            "Choose follow-interface, default-read, default-write, default-classifier, default-yolo or yolo-asks-every-time (or always-* aliases)."
        ))
    }
    pub fn save(self, dir: &Path) -> io::Result<()> {
        self.save_checked(dir, None)
    }

    pub fn save_if_current(self, dir: &Path, before: Self) -> io::Result<()> {
        self.save_checked(dir, Some(before))
    }

    fn save_checked(self, dir: &Path, before: Option<Self>) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(dir.join("host-mode-policy.lock"))?;
        lock.lock()?;
        if let Some(before) = before
            && Self::read(dir)? != before
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "The host's starting mode changed. Refresh it and choose again.",
            ));
        }
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(temp.as_file_mut(), &self)?;
        temp.as_file().sync_all()?;
        temp.persist(dir.join("host-mode-policy.json"))?;
        fs::File::open(dir)?.sync_all()
    }

    pub fn read(dir: &Path) -> io::Result<Self> {
        match fs::File::open(dir.join("host-mode-policy.json")) {
            Ok(file) => Ok(serde_json::from_reader(file)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn starting_level(self) -> Option<Level> {
        match self {
            Self::FollowInterface | Self::YoloAsksEveryTime => None,
            Self::AlwaysRead => Some(Level::Read),
            Self::AlwaysWrite => Some(Level::Write),
            Self::AlwaysClassifier => Some(Level::Classifier),
            Self::AlwaysYolo => Some(Level::Yolo),
        }
    }

    /// The caller's authority has already been checked (`original` is already
    /// bounded by `ceiling`). A policy sets the default starting mode when the
    /// request is `Inherit`; an explicit `ModeRequest::Level(_)` stands.
    pub fn child_start(
        self,
        original: Resolved,
        request: ModeRequest,
        ceiling: Level,
        runtime: Runtime,
    ) -> Resolved {
        if matches!(request, ModeRequest::Level(_)) {
            return original;
        }
        let Some(start) = self.starting_level() else {
            return original;
        };
        let start = start.min(ceiling);
        Resolved::new(start, runtime, Decision::HostPolicy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modes;

    #[test]
    fn a_host_start_respects_both_the_stamp_and_an_agents_lower_request() {
        let rt = Runtime::Claude;
        for ceiling in [Level::Read, Level::Write, Level::Classifier, Level::Yolo] {
            for req in [ModeRequest::Level(Level::Read), ModeRequest::Inherit] {
                let original = modes::resolve(Some(ceiling), req, rt).unwrap();
                let start = HostPolicy::AlwaysYolo.child_start(original, req, ceiling, rt);
                assert_eq!(start.level, original.level);
                assert_eq!(start.access, start.level.preset(rt));
                if req == ModeRequest::Inherit {
                    assert_eq!(start.decision, Decision::HostPolicy);
                }
                assert_eq!(
                    HostPolicy::FollowInterface.child_start(original, req, ceiling, rt),
                    original
                );
            }
        }
        let req = ModeRequest::Inherit;
        let original = modes::resolve(Some(Level::Yolo), req, rt).unwrap();
        assert_eq!(
            HostPolicy::AlwaysWrite
                .child_start(original, req, Level::Yolo, rt)
                .level,
            Level::Write
        );
    }

    #[test]
    fn explicit_requests_within_ceiling_stand_over_default_host_policies() {
        for rt in Runtime::ALL {
            for policy in [
                HostPolicy::AlwaysRead,
                HostPolicy::AlwaysWrite,
                HostPolicy::AlwaysClassifier,
                HostPolicy::AlwaysYolo,
            ] {
                // Inherit uses the host default (bounded by ceiling).
                let inherited =
                    modes::resolve(Some(Level::Yolo), ModeRequest::Inherit, rt).unwrap();
                let defaulted =
                    policy.child_start(inherited, ModeRequest::Inherit, Level::Yolo, rt);
                assert_eq!(
                    defaulted.level,
                    policy.starting_level().unwrap().for_runtime(rt),
                    "inherit on {rt:?} under {policy:?}"
                );
                assert_eq!(
                    defaulted.decision,
                    if defaulted.level == policy.starting_level().unwrap() {
                        Decision::HostPolicy
                    } else {
                        Decision::Capped
                    }
                );

                // An explicit request within the ceiling (including YOLO) is preserved.
                let explicit =
                    modes::resolve(Some(Level::Yolo), ModeRequest::Level(Level::Yolo), rt).unwrap();
                let resolved =
                    policy.child_start(explicit, ModeRequest::Level(Level::Yolo), Level::Yolo, rt);
                assert_eq!(
                    resolved, explicit,
                    "explicit YOLO on {rt:?} under {policy:?}"
                );

                // A lower link/parent ceiling still caps inherited AlwaysYolo.
                let capped_inherit =
                    modes::resolve(Some(Level::Write), ModeRequest::Inherit, rt).unwrap();
                let capped = HostPolicy::AlwaysYolo.child_start(
                    capped_inherit,
                    ModeRequest::Inherit,
                    Level::Write,
                    rt,
                );
                assert_eq!(capped.level, Level::Write);
            }
        }
    }

    #[test]
    fn a_choice_says_when_it_replaces_each_agents_own_mode() {
        for policy in HostPolicy::ALL {
            assert_eq!(
                policy.overrides_agents(),
                policy != HostPolicy::FollowInterface
            );
        }
        assert_eq!(HostPolicy::AlwaysWrite.choice_label(), "Workspace");
        assert_eq!(
            HostPolicy::FollowInterface.choice_label(),
            "Use per-agent defaults"
        );
        assert!(HostPolicy::AlwaysRead.precedence().contains("Read only"));
        assert!(
            HostPolicy::YoloAsksEveryTime
                .precedence()
                .contains("start in YOLO")
        );
    }

    #[test]
    fn only_a_missing_policy_defaults_to_follow_interface() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            HostPolicy::read(dir.path()).unwrap(),
            HostPolicy::FollowInterface
        );
        fs::write(dir.path().join("host-mode-policy.json"), "broken").unwrap();
        assert!(HostPolicy::read(dir.path()).is_err());
    }

    #[test]
    fn concurrent_edits_cannot_both_replace_the_same_starting_mode() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let barrier = std::sync::Barrier::new(2);
        let (write, classifier) = std::thread::scope(|scope| {
            let write = scope.spawn(|| {
                barrier.wait();
                HostPolicy::AlwaysWrite.save_if_current(dir, HostPolicy::FollowInterface)
            });
            let classifier = scope.spawn(|| {
                barrier.wait();
                HostPolicy::AlwaysClassifier.save_if_current(dir, HostPolicy::FollowInterface)
            });
            (write.join().unwrap(), classifier.join().unwrap())
        });
        let (applied, refused) = match (write, classifier) {
            (Ok(()), Err(error)) => (HostPolicy::AlwaysWrite, error),
            (Err(error), Ok(())) => (HostPolicy::AlwaysClassifier, error),
            other => panic!("expected one successful edit: {other:?}"),
        };
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(HostPolicy::read(dir).unwrap(), applied);
    }

    #[test]
    fn parse_accepts_both_default_and_legacy_always_aliases_with_stable_wire_format() {
        for (input, expected, wire, label) in [
            (
                "follow-interface",
                HostPolicy::FollowInterface,
                "\"follow_interface\"",
                "Follow interface",
            ),
            (
                "default-read",
                HostPolicy::AlwaysRead,
                "\"always_read\"",
                "Default: Read",
            ),
            (
                "always-read",
                HostPolicy::AlwaysRead,
                "\"always_read\"",
                "Default: Read",
            ),
            (
                "default-write",
                HostPolicy::AlwaysWrite,
                "\"always_write\"",
                "Default: Write",
            ),
            (
                "always-write",
                HostPolicy::AlwaysWrite,
                "\"always_write\"",
                "Default: Write",
            ),
            (
                "default-classifier",
                HostPolicy::AlwaysClassifier,
                "\"always_classifier\"",
                "Default: Auto-review",
            ),
            (
                "default-auto-review",
                HostPolicy::AlwaysClassifier,
                "\"always_classifier\"",
                "Default: Auto-review",
            ),
            (
                "always-classifier",
                HostPolicy::AlwaysClassifier,
                "\"always_classifier\"",
                "Default: Auto-review",
            ),
            (
                "default-yolo",
                HostPolicy::AlwaysYolo,
                "\"always_yolo\"",
                "Default: YOLO",
            ),
            (
                "always-yolo",
                HostPolicy::AlwaysYolo,
                "\"always_yolo\"",
                "Default: YOLO",
            ),
            (
                "yolo-asks-every-time",
                HostPolicy::YoloAsksEveryTime,
                "\"yolo_asks_every_time\"",
                "YOLO asks every time",
            ),
        ] {
            let parsed = HostPolicy::parse(input).unwrap();
            assert_eq!(parsed, expected, "{input}");
            assert_eq!(serde_json::to_string(&parsed).unwrap(), wire, "{input}");
            assert_eq!(parsed.label(), label, "{input}");
        }
    }
}
