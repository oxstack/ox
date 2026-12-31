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
        let mut execution = Execution {
            step_job: None,
            step_sensitivity: BTreeMap::new(),
            run: RoutineRun {
                step_results: Vec::new(),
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
        };
        execution.prepare_step();
        self.runs.push(execution);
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
        definition.steps = definition.ordered_steps()?;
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
        if !definition.has_gate() {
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
    client_supports_steps: bool,
) {
    let Some(old) = old else {
        return;
    };
    // Resolve omitted steps before checking the caller's route and access ceilings.
    if !client_supports_steps && definition.steps.is_empty() {
        definition.steps.clone_from(&old.steps);
    }
    if client_supports_gates {
        return;
    }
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
    if definition.has_step_gate() || old.is_some_and(RoutineDefinition::has_step_gate) {
        return true;
    }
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
    definition.ordered_steps()?;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_job: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub step_sensitivity: BTreeMap<String, ox_memory::Sensitivity>,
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

impl Execution {
    fn prepare_step(&mut self) {
        let index = self.run.step_results.len();
        let d = &mut self.definition;
        if d.steps.is_empty() {
            return;
        }
        if index == 0 {
            for s in &mut d.steps {
                s.route.get_or_insert_with(|| d.primary.route.clone());
                s.access = Some(s.resolved_access(&d.primary));
                s.instructions = format!("{}\n\n{}\n{}", d.instructions, s.name, s.instructions);
            }
            d.continuing = false;
            d.backup = None;
        }
        let step = &d.steps[index];
        let route = step
            .route
            .clone()
            .unwrap_or_else(|| d.primary.route.clone());
        if route != d.primary.route {
            d.primary.model = None
        }
        d.primary.route = route;
        d.primary.access = step.access.unwrap_or(d.primary.access);
        d.instructions = step.instructions.clone();
        for result in &self.run.step_results {
            if step.after.contains(&result.name) {
                d.instructions.push_str(&format!(
                    "\n\nOutput from {}:\n{}",
                    result.name, result.output
                ));
            }
        }
        d.gate_command = match (d.gate_command.take(), step.gate_command.clone()) {
            (Some(global), Some(step)) if index == 0 => {
                Some(format!("( {global}\n) && ( {step}\n)"))
            }
            (global, step) => step.or(global.filter(|_| index == 0)),
        };
    }
    // Compare against the source ceiling at execution, even after a host configuration change.
    pub(crate) fn check_step_inputs(&self) -> Result<(), String> {
        let Some(step) = self.definition.steps.get(self.run.step_results.len()) else {
            return Ok(());
        };
        let ceiling =
            ox_desk_core::memory::route_sensitivity_ceiling(&self.definition.primary.route);
        for name in &step.after {
            let Some(level) = self.step_sensitivity.get(name) else {
                return Err(format!("Missing source sensitivity for step {name}"));
            };
            if *level > ceiling
                || (*level == ox_memory::Sensitivity::LocalOnly
                    && (step.placement.is_some()
                        || step.host.as_deref().is_some_and(|h| h != "parent")))
            {
                return Err(format!(
                    "Cannot send sensitive output of {name} to {}",
                    step.name
                ));
            }
        }
        Ok(())
    }
    pub(crate) fn complete_step(&mut self, output: String) {
        let step = &self.definition.steps[self.run.step_results.len()];
        self.step_sensitivity
            .entry(step.name.clone())
            .or_insert_with(|| {
                ox_desk_core::memory::route_sensitivity_ceiling(&self.definition.primary.route)
            });
        let run = &mut self.run;
        run.output = Some(output.clone());
        run.step_results.push(StepResult {
            name: self.definition.steps[run.step_results.len()].name.clone(),
            output,
            attempts: run.attempts.clone(),
        });
        if run.step_results.len() == self.definition.steps.len() {
            return;
        }
        run.status = RoutineStatus::Queued;
        run.attempts.clear();
        run.thread = None;
        run.gate_exit_code = None;
        self.step_job = None;
        self.sent = false;
        self.baseline_turn = None;
        self.preflight_completed_folder = None;
        self.definition.folder = run.folder.clone();
        self.definition.checkout = RoutineCheckout::Folder;
        self.prepare_step()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::durable::Ledger;
    use ox_desk_core::runtime::{Access, Route};

    fn definition(title: &str) -> RoutineDefinition {
        RoutineDefinition {
            steps: vec![],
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
    fn step_graph_is_ordered_authorized_and_durable() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap().join("state");
        ox_host_service::private_directory(&dir).unwrap();
        let mut ledger = Ledger::open(&dir).unwrap();
        let mut d = definition("pipeline");
        let step = |name: &str, after: &[&str]| RoutineStep {
            name: name.into(),
            route: None,
            host: None,
            placement: None,
            instructions: "verify".into(),
            access: None,
            gate_command: None,
            after: after.iter().map(|s| s.to_string()).collect(),
        };
        d.steps = vec![
            step("join", &["left", "right"]),
            step("left", &["join"]),
            step("right", &[]),
        ];
        assert!(d.ordered_steps().unwrap_err().contains("Cycle"));
        d.steps[1] = step("left", &["unknown"]);
        assert!(d.ordered_steps().unwrap_err().contains("Unknown"));
        d.steps[1] = step("right", &[]);
        assert!(d.ordered_steps().is_err());
        d.steps[1] = step("left", &[]);
        let mut invalid = d.clone();
        invalid.steps[1].host = Some("bad host".into());
        assert!(invalid.ordered_steps().is_err());
        invalid.steps[1].host = None;
        invalid.steps[1].placement = Some("-option".into());
        assert!(invalid.ordered_steps().is_err());
        invalid.steps[1].placement = None;
        invalid.steps[1].instructions = "x".repeat(65537);
        assert!(invalid.ordered_steps().is_err());
        invalid.steps[1].instructions = "test".into();
        invalid.steps[0].name = "x".repeat(129);
        assert!(invalid.ordered_steps().is_err());
        d.steps[1].gate_command = Some("true".into());
        assert!(
            ledger
                .data
                .routines
                .save_with_gate_authorizer(d.clone(), "host", "agent", None, 1)
                .is_err()
        );
        d.steps[1].gate_command = None;
        ledger
            .change(|data| {
                let id = data
                    .routines
                    .save(d.clone(), "host", "operator", 1)
                    .unwrap();
                let def = data.routines.definitions[&id].clone();
                assert_eq!(def.steps[2].name, "join");
                let run = data.routines.claim(def, "once".into(), 1, None).unwrap();
                let e = data.routines.get_mut(&run).unwrap();
                let first = crate::action_journal::routine_dispatch(e);
                e.complete_step("one".into());
                assert_ne!(first, crate::action_journal::routine_dispatch(e));
                assert!(!e.definition.instructions.contains("one"));
                e.complete_step("two".into());
                assert!(e.check_step_inputs().is_ok());
                e.step_sensitivity
                    .insert("left".into(), ox_memory::Sensitivity::LocalOnly);
                e.definition.steps[2].host = Some("linked".into());
                assert!(e.check_step_inputs().is_err());
                assert!(
                    e.definition.instructions.contains("one")
                        && e.definition.instructions.contains("two")
                );
            })
            .unwrap();
        let file = dir.join(crate::durable::LEDGER);
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        for def in json["routines"]["definitions"]
            .as_object_mut()
            .unwrap()
            .values_mut()
        {
            def.as_object_mut().unwrap().remove("steps_aware_revision");
            def.as_object_mut().unwrap().remove("steps");
        }
        let run = &mut json["routines"]["runs"][0];
        run.as_object_mut().unwrap().remove("step_sensitivity");
        run["definition"]
            .as_object_mut()
            .unwrap()
            .remove("steps_aware_revision");
        run["definition"].as_object_mut().unwrap().remove("steps");
        run["run"].as_object_mut().unwrap().remove("step_results");
        std::fs::write(file, serde_json::to_vec(&json).unwrap()).unwrap();
        let restored = Ledger::open(&dir).unwrap();
        assert_eq!(
            restored
                .data
                .routines
                .definitions
                .values()
                .next()
                .unwrap()
                .steps
                .len(),
            3
        );
        assert_eq!(restored.data.routines.runs[0].run.step_results.len(), 2);
        assert!(restored.data.routines.runs[0].check_step_inputs().is_err());
    }
    #[test]
    fn legacy_step_edit_invalidates_authority_and_capable_clear_survives_pruning() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = &tmp.path().join("state");
        ox_host_service::private_directory(dir).unwrap();
        let mut ledger = Ledger::open(dir).unwrap();
        let mut d = definition("legacy");
        d.steps.push(RoutineStep {
            name: "check".into(),
            instructions: "run".into(),
            route: None,
            access: None,
            host: None,
            placement: None,
            after: vec![],
            gate_command: Some("true".into()),
        });
        ledger
            .change(|data| {
                let id = data.routines.save(d, "host", "local-operator", 1).unwrap();
                let def = data.routines.definitions[&id].clone();
                assert!(def.gate_authorized_by.is_some());
                data.routines.claim(def, "once".into(), 1, None).unwrap();
            })
            .unwrap();
        let file = dir.join(crate::durable::LEDGER);
        let mut raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let def = raw["routines"]["definitions"]
            .as_object_mut()
            .unwrap()
            .values_mut()
            .next()
            .unwrap();
        def.as_object_mut().unwrap().remove("steps");
        def.as_object_mut().unwrap().remove("steps_aware_revision");
        def["revision"] = 2.into();
        def["folder"] = "/legacy-edit".into();
        std::fs::write(file, serde_json::to_vec(&raw).unwrap()).unwrap();
        let mut ledger = Ledger::open(dir).unwrap();
        let old = ledger
            .data
            .routines
            .definitions
            .values()
            .next()
            .unwrap()
            .clone();
        assert!(old.has_step_gate());
        assert_eq!(old.gate_authorized_by, None);
        let mut clear = old.clone();
        clear.steps.clear();
        preserve_legacy_omissions(&mut clear, Some(&old), true, true);
        ledger
            .change(|data| {
                data.routines
                    .save(clear, "host", "local-operator", 3)
                    .unwrap();
            })
            .unwrap();
        let mut ledger = Ledger::open(dir).unwrap();
        assert!(ledger.data.routines.definitions[&old.id].steps.is_empty());
        ledger
            .change(|data| {
                data.routines = Default::default();
            })
            .unwrap();
        assert!(
            crate::engine::review_guide::read_records(&dir.join(crate::durable::STEPS))
                .unwrap()
                .is_empty()
        );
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
