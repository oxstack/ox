mod calendar;
pub(crate) mod github;

use ox_desk_core::routines::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) use calendar::Calendar;

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Routines {
    pub definitions: BTreeMap<String, RoutineDefinition>,
    pub runs: Vec<Execution>,
    #[serde(default)]
    pub revisions: BTreeMap<String, Vec<RoutineDefinition>>,
    calendar_cursor: BTreeMap<String, i64>,
    pub leads: BTreeMap<String, Lead>,
}

impl Routines {
    pub(crate) fn is_empty(&self) -> bool {
        self.definitions.is_empty()
    }

    pub(crate) fn claim(
        &mut self,
        definition: RoutineDefinition,
        occurrence: String,
        scheduled_at: i64,
        event: Option<RoutineEvent>,
    ) -> Option<String> {
        if self.runs.iter().any(|execution| {
            execution.run.routine == definition.id && execution.run.occurrence == occurrence
        }) {
            return None;
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.runs.push(Execution {
            run: RoutineRun {
                id: id.clone(),
                routine: definition.id.clone(),
                revision: definition.revision,
                occurrence,
                scheduled_at,
                status: RoutineStatus::Queued,
                thread: None,
                folder: definition.folder.clone(),
                attempts: Vec::new(),
                event,
                error: None,
                output: None,
                gate_exit_code: None,
                previous_thread: None,
                can_recover: false,
                recovered_from: None,
            },
            definition,
            baseline_turn: None,
            sent: false,
            cancelling: false,
            checkpoint: None,
            recovery_checkpoint: None,
            last_action: None,
            preflight_phase: None,
            preflight_attempt: None,
            preflight_completed_folder: None,
        });
        Some(id)
    }

    #[cfg(test)]
    pub(crate) fn save(
        &mut self,
        definition: RoutineDefinition,
        owner: &str,
        caller: &str,
        now: i64,
    ) -> Result<String, String> {
        let gate_authorizer = is_valid_gate_authorizer(Some(caller)).then_some(caller);
        self.save_with_gate_authorizer(definition, owner, caller, gate_authorizer, now)
    }

    pub(crate) fn save_with_gate_authorizer(
        &mut self,
        mut definition: RoutineDefinition,
        owner: &str,
        caller: &str,
        gate_authorizer: Option<&str>,
        now: i64,
    ) -> Result<String, String> {
        let old = self.definitions.get(&definition.id);
        if definition.id.is_empty() && definition.revision == 0 {
            definition.id = uuid::Uuid::new_v4().to_string();
        } else if old.is_none_or(|old| old.revision != definition.revision) {
            return Err(
                "The routine changed on its owner. Review the current revision and try again."
                    .into(),
            );
        }
        let needs_gate_authority = requires_gate_command_authority(&definition, old);
        let verified_authorizer = if needs_gate_authority {
            Some(
                gate_authorizer
                    .filter(|authorizer| is_valid_gate_authorizer(Some(authorizer)))
                    .ok_or_else(|| missing_gate_authority_error(caller))?,
            )
        } else {
            None
        };
        definition.gate_command = normalize_gate(definition.gate_command.as_deref());
        validate(&definition)?;
        if definition.gate_command.is_none() {
            definition.gate_timeout_seconds = None;
            definition.gate_authorized_by = None;
        } else if let Some(authorizer) = verified_authorizer {
            definition.gate_authorized_by = Some(authorizer.to_owned());
        } else {
            let preserved = old.and_then(|o| o.gate_authorized_by.clone());
            if definition.enabled
                && !definition.archived
                && !is_valid_gate_authorizer(preserved.as_deref())
            {
                return Err(missing_gate_authority_error(caller));
            }
            definition.gate_authorized_by = preserved;
        }
        if old.is_none_or(|old| old.schedule != definition.schedule || !old.enabled || old.archived)
            || !definition.enabled
            || definition.archived
        {
            self.calendar_cursor.insert(definition.id.clone(), now);
        }
        if !definition.enabled || definition.archived {
            for execution in self
                .runs
                .iter_mut()
                .filter(|execution| execution.run.routine == definition.id)
            {
                if execution.run.status == RoutineStatus::Queued {
                    execution.run.status = RoutineStatus::Cancelled;
                    execution.preflight_phase = None;
                    execution.preflight_attempt = None;
                    execution.preflight_completed_folder = None;
                }
            }
        }
        definition.revision = definition
            .revision
            .checked_add(1)
            .ok_or("Routine revision exhausted.")?;
        definition.owner = owner.into();
        definition.updated_at = now;
        definition.updated_by = caller.into();
        let id = definition.id.clone();
        self.revisions
            .entry(id.clone())
            .or_default()
            .push(definition.clone());
        self.definitions.insert(id.clone(), definition);
        Ok(id)
    }

    pub(crate) fn calendar(&mut self, now: i64, previous_poll: Option<i64>) {
        for definition in self.definitions.values().cloned().collect::<Vec<_>>() {
            let Some(schedule) = definition
                .schedule
                .as_ref()
                .filter(|_| definition.enabled && !definition.archived)
            else {
                continue;
            };
            let Ok(calendar) = Calendar::new(schedule) else {
                continue;
            };
            let Some(due) = calendar.latest(now) else {
                continue;
            };
            let cursor = self
                .calendar_cursor
                .entry(definition.id.clone())
                .or_insert(definition.updated_at);
            if due <= *cursor {
                continue;
            }
            *cursor = due;
            // A normal deadline poll may arrive a few seconds after the occurrence.
            // A restart or a suspended owner takes the configured catch-up branch.
            if schedule.skip_missed
                && previous_poll.is_none_or(|previous| now.saturating_sub(previous) > 15)
            {
                continue;
            }
            for execution in self
                .runs
                .iter_mut()
                .filter(|execution| execution.run.routine == definition.id)
            {
                if execution.run.status == RoutineStatus::Queued
                    && execution.run.occurrence.starts_with("time:")
                {
                    execution.run.status = RoutineStatus::Cancelled;
                    execution.run.error = Some("Superseded by a newer scheduled wake.".into());
                    execution.preflight_phase = None;
                    execution.preflight_attempt = None;
                    execution.preflight_completed_folder = None;
                }
            }
            self.claim(definition, format!("time:{due}"), due, None);
        }
    }

    pub(crate) fn emit(&mut self, event: &RoutineEvent, now: i64) -> Result<Vec<String>, String> {
        if [&event.source, &event.name, &event.id]
            .iter()
            .any(|value| value.trim().is_empty())
        {
            return Err("An event needs a source, name and stable ID.".into());
        }
        let occurrence = format!("event:{}", serde_json::json!([event.source, event.id]));
        let eligible = self
            .definitions
            .values()
            .filter(|definition| {
                definition.enabled
                    && !definition.archived
                    && definition.project == event.project
                    && definition.event.as_ref().is_some_and(|subscription| {
                        subscription.name == event.name
                            && subscription.source == event.source
                            && subscription.matches.iter().all(|(field, expected)| {
                                if field.starts_with('/') {
                                    event.payload.pointer(field) == Some(expected)
                                } else {
                                    event.payload.get(field) == Some(expected)
                                }
                            })
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        Ok(eligible
            .into_iter()
            .filter_map(|definition| {
                self.claim(definition, occurrence.clone(), now, Some(event.clone()))
            })
            .collect())
    }

    pub(crate) fn get(&self, id: &str) -> Option<&Execution> {
        self.runs.iter().find(|entry| entry.run.id == id)
    }

    pub(crate) fn get_mut(&mut self, id: &str) -> Option<&mut Execution> {
        self.runs.iter_mut().find(|entry| entry.run.id == id)
    }
}

pub(crate) fn normalize_gate(cmd: Option<&str>) -> Option<String> {
    cmd.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Build the YOLO-qualified `gate_authorized_by` stamp for an agent caller that
/// passed `AgentScope::may_write_gate` (`verified_level == Some(Level::Yolo)`),
/// keeping `updated_by` unchanged while distinguishing verified YOLO gate
/// authorizations from legacy non-YOLO agent stamps during pre-spawn revalidation.
pub(crate) fn agent_gate_authorizer(caller: &str) -> String {
    if let Some(id) = caller.strip_prefix("terminal-agent:") {
        return format!("terminal-agent:yolo:{id}");
    }
    if let Some(id) = caller.strip_prefix("agent:") {
        return format!("agent:yolo:{id}");
    }
    if let Some(rest) = caller.strip_prefix("linked:")
        && let Some((source, rest)) = rest.split_once(':')
        && let Some((device, role)) = rest.split_once(':')
    {
        return format!("linked:{source}:{device}:yolo:{role}");
    }
    format!("agent:yolo:{caller}")
}

pub(crate) fn is_linked_operator_caller(caller: &str) -> bool {
    let Some(rest) = caller.strip_prefix("linked:") else {
        return false;
    };
    let Some((source, rest)) = rest.split_once(':') else {
        return false;
    };
    let Some((device, role)) = rest.split_once(':') else {
        return false;
    };
    !source.is_empty() && !device.is_empty() && role == "local-operator"
}

pub(crate) fn is_valid_gate_authorizer(authorizer: Option<&str>) -> bool {
    let Some(authorizer) = authorizer.filter(|s| !s.is_empty()) else {
        return false;
    };
    if authorizer == "local-operator"
        || authorizer
            .strip_prefix("local-client-")
            .is_some_and(|id| !id.is_empty())
        || authorizer
            .strip_prefix("device:")
            .is_some_and(|id| !id.is_empty())
        || authorizer
            .strip_prefix("terminal-agent:yolo:")
            .is_some_and(|id| !id.is_empty())
        || authorizer
            .strip_prefix("agent:yolo:")
            .is_some_and(|id| !id.is_empty())
    {
        return true;
    }
    if let Some(rest) = authorizer.strip_prefix("linked:")
        && let Some((source, rest)) = rest.split_once(':')
        && let Some((device, role)) = rest.split_once(':')
        && !source.is_empty()
        && !device.is_empty()
    {
        return role == "local-operator"
            || role
                .strip_prefix("yolo:")
                .is_some_and(|yolo_role| !yolo_role.is_empty());
    }
    false
}

fn missing_gate_authority_error(caller: &str) -> String {
    if caller.starts_with("device:") {
        return "Saving or modifying a routine gate_command from a paired device requires terminal access on this host.".into();
    }
    if is_linked_operator_caller(caller) {
        return "Saving or modifying a routine gate_command over a host link requires command access (may_run_commands) on this host.".into();
    }
    "Routine gate commands run on the host outside the workspace sandbox and require a verified YOLO session (Level::Yolo), or saving from OX Desktop, ox routine, or a paired device with terminal access.".into()
}

/// Preserve omitted `gate_command` (with its recorded `gate_timeout_seconds` and
/// `gate_authorized_by`) and `checkout` when an older editor submits a revision
/// update without advertising [`ROUTINE_GATES_CAPABILITY`].
pub(crate) fn preserve_legacy_omissions(
    definition: &mut RoutineDefinition,
    old: Option<&RoutineDefinition>,
    client_supports_gates: bool,
) {
    if client_supports_gates {
        return;
    }
    let Some(old) = old else {
        return;
    };
    if normalize_gate(definition.gate_command.as_deref()).is_none() {
        definition.gate_command.clone_from(&old.gate_command);
        definition.gate_timeout_seconds = old.gate_timeout_seconds;
        definition
            .gate_authorized_by
            .clone_from(&old.gate_authorized_by);
    }
    if definition.checkout == RoutineCheckout::Folder {
        definition.checkout = old.checkout;
    }
}

/// Whether saving `definition` authors, modifies, removes, or alters the execution
/// context (working directory, checkout mode, gate timeout, triggers, or enabling)
/// of an executable `gate_command` and therefore requires command/YOLO authority.
pub(crate) fn requires_gate_command_authority(
    definition: &RoutineDefinition,
    old: Option<&RoutineDefinition>,
) -> bool {
    let new_gate = normalize_gate(definition.gate_command.as_deref());
    let old_gate = old.and_then(|o| normalize_gate(o.gate_command.as_deref()));
    if new_gate != old_gate {
        return true;
    }
    let Some(old) = old.filter(|_| new_gate.is_some()) else {
        return definition.gate_timeout_seconds.is_some();
    };
    definition.folder != old.folder
        || definition.checkout != old.checkout
        || definition.gate_timeout_seconds != old.gate_timeout_seconds
        || (!old.enabled && definition.enabled)
        || (old.archived && !definition.archived)
        || definition.schedule != old.schedule
        || definition.event != old.event
        || (definition.enabled
            && !definition.archived
            && !is_valid_gate_authorizer(old.gate_authorized_by.as_deref()))
}

pub(crate) fn validate(definition: &RoutineDefinition) -> Result<(), String> {
    if definition.title.trim().is_empty() || definition.instructions.trim().is_empty() {
        return Err("Give the routine a title and tell the agent what to do.".into());
    }
    if definition
        .gate_command
        .as_ref()
        .is_some_and(|cmd| cmd.len() > 8 * 1024)
    {
        return Err("Keep the gate command under 8 KB.".into());
    }
    if definition.checkout == RoutineCheckout::Worktree && definition.continuing {
        return Err(
            "Per-run worktrees start a fresh checkout on every run, so choose a fresh thread instead of a continuing thread."
                .into(),
        );
    }
    if let Some(schedule) = &definition.schedule {
        Calendar::new(schedule)?;
    }
    if let Some(event) = &definition.event
        && (event.source.trim().is_empty() || event.name.trim().is_empty())
    {
        return Err("An event subscription needs both a source and name.".into());
    }
    for route in std::iter::once(&definition.primary).chain(definition.backup.iter()) {
        let runtime = route.route.runtime;
        if !ox_desk_core::runtime::Access::choices(runtime).contains(&route.access) {
            return Err(format!(
                "Choose an access mode supported by {}.",
                runtime.name()
            ));
        }
        if route.route.is_api() && !runtime.supports_api() {
            return Err(format!("{} does not support API billing.", runtime.name()));
        }
    }
    Ok(())
}

pub(crate) const GATE_RESTART_ERROR: &str = "The host restarted while running the routine gate command, so its external outcome is unknown. Review any side effects before running the routine again.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub(crate) enum PreflightPhase {
    WorktreeProvisioning,
    GateStarted,
    Ready { folder: std::path::PathBuf },
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Execution {
    pub run: RoutineRun,
    pub definition: RoutineDefinition,
    pub baseline_turn: Option<String>,
    pub sent: bool,
    pub cancelling: bool,
    #[serde(default)]
    pub checkpoint: Option<String>,
    #[serde(default)]
    pub recovery_checkpoint: Option<Checkpoint>,
    #[serde(default)]
    pub last_action: Option<String>,
    #[serde(skip)]
    pub preflight_phase: Option<PreflightPhase>,
    #[serde(skip)]
    pub preflight_attempt: Option<String>,
    #[serde(skip)]
    pub preflight_completed_folder: Option<std::path::PathBuf>,
}

impl Execution {
    pub(crate) fn scope(&self) -> Option<ox_desk_core::host_protocol::Scope> {
        Some(ox_desk_core::host_protocol::Scope {
            project: self.run.folder.clone()?,
            route: self.run.attempts.last()?.route.route.clone(),
        })
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Checkpoint {
    pub(crate) text: String,
    pub(crate) sensitivity: ox_memory::Sensitivity,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Lead {
    pub scope: ox_desk_core::host_protocol::Scope,
    pub thread: String,
    pub route: RoutineRoute,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub folder: Option<std::path::PathBuf>,
    #[serde(default)]
    pub checkpoint: Option<String>,
    #[serde(default)]
    pub checkpoint_sensitivity: Option<ox_memory::Sensitivity>,
    #[serde(default)]
    pub retired: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub predecessors: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::durable::Ledger;
    use ox_desk_core::runtime::{Access, Route};

    fn definition(title: &str) -> RoutineDefinition {
        RoutineDefinition {
            id: String::new(),
            revision: 0,
            title: title.into(),
            enabled: true,
            archived: false,
            owner: String::new(),
            project: None,
            folder: None,
            checkout: RoutineCheckout::Folder,
            gate_command: None,
            gate_timeout_seconds: None,
            gate_authorized_by: None,
            schedule: None,
            event: None,
            instructions: format!("Perform the {title} task."),
            primary: RoutineRoute {
                route: Route::CODEX_SUBSCRIPTION,
                access: Access::ReadOnly,
                model: None,
            },
            backup: None,
            continuing: false,
            updated_at: 0,
            updated_by: String::new(),
        }
    }

    #[test]
    fn legacy_clients_can_decode_routines_when_an_interval_exists() {
        use ox_desk_core::host_protocol::{ROUTINE_INTERVAL_VERSION, Server};

        let mut interval = definition("interval");
        interval.id = "interval".into();
        interval.schedule = Some(RoutineSchedule {
            timezone: "UTC".into(),
            skip_missed: false,
            time: RoutineTime::Interval { hours: 1 },
        });
        let frame = |version| {
            let packet = crate::transport::encode_for(
                Server::Routines {
                    id: "routine-test".into(),
                    response: RoutineResponse {
                        definitions: vec![interval.clone(), definition("manual")],
                        next_by_routine: [("interval".into(), 3600)].into(),
                        ..Default::default()
                    },
                },
                version,
                None,
            )
            .unwrap()
            .unwrap();
            serde_json::from_slice::<Server>(&packet).unwrap()
        };
        assert!(matches!(
            frame(ROUTINE_INTERVAL_VERSION - 1),
            Server::Routines { response, .. }
                if response.definitions.len() == 1 && response.definitions[0].title == "manual"
                    && response.next_by_routine.is_empty()
        ));
        assert!(matches!(
            frame(ROUTINE_INTERVAL_VERSION),
            Server::Routines { response, .. }
                if response.definitions.len() == 2 && response.next_by_routine["interval"] == 3600
        ));
    }

    #[test]
    fn calendar_coalesces_missed_wakes_and_preserves_the_claimed_revision() {
        let dir = tempfile::tempdir().unwrap();
        let mut ledger = Ledger::open(dir.path()).unwrap();
        let mut digest = definition("digest");
        digest.schedule = Some(RoutineSchedule {
            timezone: "UTC".into(),
            time: RoutineTime::Daily { hour: 0, minute: 0 },
            skip_missed: false,
        });
        let mut skip = digest.clone();
        skip.title = "skip".into();
        skip.schedule.as_mut().unwrap().skip_missed = true;
        let mut id = String::new();
        ledger
            .change(|data| {
                id = data.routines.save(digest, "owner", "phone", 1).unwrap();
                data.routines.save(skip, "owner", "phone", 1).unwrap();
                data.routines.calendar(4 * 86_400 + 5, None);
            })
            .unwrap();
        assert_eq!(ledger.data.routines.runs.len(), 1);
        assert_eq!(
            ledger.data.routines.runs[0].run.occurrence,
            format!("time:{}", 4 * 86_400)
        );
        drop(ledger);

        let mut ledger = Ledger::open(dir.path()).unwrap();
        ledger
            .change(|data| {
                let mut edited = data.routines.definitions[&id].clone();
                edited.instructions = "Use the updated instruction.".into();
                data.routines
                    .save(edited, "owner", "agent", 4 * 86_400 + 10)
                    .unwrap();
                data.routines.calendar(4 * 86_400 + 10, None);
            })
            .unwrap();
        assert_eq!(ledger.data.routines.runs.len(), 1);
        assert_eq!(
            ledger.data.routines.runs[0].definition.instructions,
            "Perform the digest task."
        );
        ledger
            .change(|data| data.routines.calendar(5 * 86_400, Some(5 * 86_400 - 1)))
            .unwrap();
        assert_eq!(ledger.data.routines.runs.len(), 3);
        assert_eq!(
            ledger.data.routines.runs[0].run.status,
            RoutineStatus::Cancelled
        );
        let latest_digest = ledger
            .data
            .routines
            .runs
            .iter()
            .rev()
            .find(|entry| entry.run.routine == id)
            .unwrap();
        assert_eq!(
            latest_digest.definition.instructions,
            "Use the updated instruction."
        );
        assert_eq!(latest_digest.run.revision, 2);
    }

    #[test]
    fn events_keep_distinct_occurrences_and_filter_payload_and_project() {
        let mut routines = Routines::default();
        for (title, project, expected) in [
            ("digest", "p1", "high"),
            ("agenda", "p1", "high"),
            ("other workspace", "p2", "high"),
            ("low", "p1", "low"),
        ] {
            let mut routine = definition(title);
            routine.project = Some(project.into());
            routine.event = Some(RoutineSubscription {
                source: "monitor".into(),
                name: "pressure".into(),
                matches: [("/sample/level".into(), serde_json::json!(expected))].into(),
            });
            routines.save(routine, "owner", "device", 1).unwrap();
        }
        let mut event = RoutineEvent {
            source: "monitor".into(),
            name: "pressure".into(),
            id: "first".into(),
            project: Some("p1".into()),
            payload: serde_json::json!({"sample":{"level":"high"}}),
        };
        assert_eq!(routines.emit(&event, 2).unwrap().len(), 2);
        assert!(routines.emit(&event, 3).unwrap().is_empty());
        event.id = "second".into();
        assert_eq!(routines.emit(&event, 4).unwrap().len(), 2);
        assert_eq!(routines.runs.len(), 4);
    }
}
