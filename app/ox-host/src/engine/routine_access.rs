//! Scope routine requests issued by agents before touching the owner's ledger.

use super::*;
use ox_desk_core::{
    host_protocol::Project,
    routines::{RoutineDefinition, RoutineRequest, RoutineResponse},
};
use ox_host_web::{
    linked_jobs::{self, JobRequest, Operation, VerifiedJob},
    paired_hosts::{self, SavedHost},
};

struct AgentScope {
    level: Option<Level>,
    verified_level: Option<Level>,
    may_author_gate: bool,
    project: Option<Project>,
    folder: PathBuf,
}

impl AgentScope {
    fn may_see(&self, definition: &RoutineDefinition) -> bool {
        if let Some(project) = &self.project {
            return definition.project.as_deref() == Some(project.id.as_str())
                || (definition.project.is_none()
                    && definition.folder.as_ref().is_some_and(|folder| {
                        project.folders.iter().any(|root| folder.starts_with(root))
                    }));
        }
        definition.project.is_none()
            && definition
                .folder
                .as_ref()
                .is_some_and(|folder| folder.starts_with(&self.folder))
    }

    fn may_write(&self) -> Result<Level, String> {
        self.level
            .filter(|level| *level >= Level::Write)
            .ok_or_else(|| {
                "Managing routines requires a session allowed to write in this project.".into()
            })
    }

    fn may_write_gate(&self) -> Result<Level, String> {
        if !self.may_author_gate {
            return Err(
                "Saving or modifying a routine gate_command over a host link requires command access (may_run_commands) on this host."
                    .into(),
            );
        }
        self.verified_level
            .filter(|level| *level >= Level::Yolo)
            .ok_or_else(|| {
                "Routine gate commands run on the host outside the workspace sandbox and require a verified YOLO session (Level::Yolo), or saving from OX Desktop, ox routine, or a paired device with terminal access."
                    .into()
            })
    }

    fn has_gate_authority(&self) -> bool {
        self.may_write_gate().is_ok()
    }

    fn check_routes(&self, definition: &RoutineDefinition) -> Result<(), String> {
        let ceiling = self.may_write()?;
        for target in definition.execution_routes() {
            if !ceiling.allows(target.route.runtime, target.access) {
                return Err("The routine agent would have more access than this session.".into());
            }
        }
        Ok(())
    }

    fn bind_definition(
        &self,
        definition: &mut RoutineDefinition,
        current: Option<&RoutineDefinition>,
    ) -> Result<(), String> {
        if (!definition.enabled || definition.archived)
            && !crate::routines::requires_gate_command_authority(definition, current)
            && current.is_some_and(|current| {
                current.folder == definition.folder
                    && current.project == definition.project
                    && current.checkout == definition.checkout
                    && current.instructions == definition.instructions
                    && current.steps == definition.steps
                    && current.primary == definition.primary
                    && current.backup == definition.backup
            })
        {
            // A routine can be paused while its working directory is unavailable.
            self.may_write()?;
            crate::routines::validate(definition)?;
            return Ok(());
        }
        // Any agent-created, modified, removed, or re-targeted gate_command (or
        // gate_timeout_seconds change) runs outside the workspace sandbox and
        // requires verified Level::Yolo (plus command authority on linked hosts).
        if crate::routines::requires_gate_command_authority(definition, current) {
            self.may_write_gate()?;
        }
        self.check_routes(definition)?;
        let folder = definition.folder.get_or_insert_with(|| self.folder.clone());
        *folder = folder
            .canonicalize()
            .map_err(|_| "Choose an existing working folder on the owner.")?;
        let project = self.project.as_ref();
        if definition.project.is_none() {
            definition.project = project.map(|project| project.id.clone());
        }
        let allowed = match project {
            Some(project) => {
                definition.project.as_deref() == Some(project.id.as_str())
                    && project.folders.iter().any(|root| folder.starts_with(root))
            }
            None => definition.project.is_none() && folder.starts_with(&self.folder),
        };
        if !allowed {
            return Err("Choose a working folder in this session's project.".into());
        }
        if crate::routines::requires_gate_command_authority(definition, current) {
            self.may_write_gate()?;
        }
        crate::routines::validate(definition)?;
        Ok(())
    }
}

impl Engine {
    /// An agent's routine request checked by the engine that runs the agent.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn engine_routine(
        &mut self,
        client: u64,
        key: String,
        request: RoutineRequest,
        level: Option<Level>,
        unverified_terminal: bool,
        routine_gates: bool,
        project: Option<Box<Project>>,
        folder: PathBuf,
        identity: String,
    ) -> io::Result<()> {
        let scope = AgentScope {
            level,
            verified_level: (!unverified_terminal).then_some(level).flatten(),
            may_author_gate: true,
            project: project.map(|p| *p),
            folder,
        };
        let result = self
            .scoped_routine(
                request,
                &scope,
                &identity,
                routine_gates,
                self.client_supports_steps(client),
            )
            .and_then(serialize);
        self.answer(Replier::Client(client, key), result)
    }

    pub(super) fn client_supports_steps(&self, id: u64) -> bool {
        self.clients
            .get(&id)
            .and_then(|c| c.peer.capabilities.as_ref())
            .is_some_and(|caps| caps.contains(wire::MULTI_STAGE_ROUTINES_CAPABILITY))
    }
    pub(super) fn routine_client(
        &mut self,
        client: u64,
        key: String,
        host: Option<String>,
        mut request: RoutineRequest,
    ) -> io::Result<()> {
        let client_supports_gates = self
            .clients
            .get(&client)
            .and_then(|c| c.peer.capabilities.as_ref())
            .is_some_and(|caps| caps.contains(ox_desk_core::routines::ROUTINE_GATES_CAPABILITY));
        if self.owns_routines(host.as_deref()) {
            if let RoutineRequest::Save { definition } = &mut request {
                let current = (!definition.id.is_empty())
                    .then(|| self.ledger.data.routines.definitions.get(&definition.id))
                    .flatten();
                crate::routines::preserve_legacy_omissions(
                    definition,
                    current,
                    client_supports_gates,
                    self.client_supports_steps(client),
                );
            }
            let caller = format!("local-client-{client}");
            let response =
                self.routine_request_with_gate_authorizer(request, &caller, Some(caller.as_str()));
            return self.reply(client, Server::Routines { id: key, response });
        }
        let result = self.remote_routine(
            host.as_deref().unwrap(),
            request,
            None,
            client_supports_gates,
            self.client_supports_steps(client),
        );
        let tx = self.tx.clone();
        thread::spawn(move || {
            let response = match result.and_then(send) {
                Ok(response) => response,
                Err(error) => RoutineResponse {
                    owner: host.unwrap_or_default(),
                    error: Some(error),
                    ..Default::default()
                },
            };
            let _ = tx.send(Message::Discovered(
                client,
                Box::new(Server::Routines { id: key, response }),
            ));
        });
        Ok(())
    }

    pub(super) fn routine_agent(
        &mut self,
        caller: &Caller,
        host: Option<String>,
        request: RoutineRequest,
        reply: Replier,
    ) -> io::Result<()> {
        let client_supports_steps = match &reply {
            Replier::Client(id, _) => self.client_supports_steps(*id),
            Replier::Channel(_) => true,
        };
        let client_supports_gates = match (&reply, caller) {
            (Replier::Client(client_id, _), Caller::External(ext)) => {
                ext.verified_level.is_some()
                    || self
                        .clients
                        .get(client_id)
                        .and_then(|c| c.peer.capabilities.as_ref())
                        .is_some_and(|caps| {
                            caps.contains(ox_desk_core::routines::ROUTINE_GATES_CAPABILITY)
                        })
            }
            _ => true,
        };
        let read_only = matches!(
            request,
            RoutineRequest::List { .. }
                | RoutineRequest::Get { .. }
                | RoutineRequest::Preview { .. }
        );
        let result = self.agent_routine_scope(caller, read_only);
        let (scope, identity) = match result {
            Ok(resolved) => resolved,
            Err(error) => return self.answer(reply, Err(error)),
        };
        if self.owns_routines(host.as_deref())
            && let Some(owner) = self.routine_owner.clone()
        {
            // One engine keeps the schedule, so a routine never runs twice.
            let tx = self.tx.clone();
            thread::spawn(move || {
                let result = forward_routine(
                    &owner,
                    request,
                    scope,
                    identity,
                    client_supports_gates,
                    client_supports_steps,
                );
                let _ = tx.send(Message::RoutineAgentReply(reply, result));
            });
            return Ok(());
        }
        if self.owns_routines(host.as_deref()) {
            let result = self
                .scoped_routine(
                    request,
                    &scope,
                    &identity,
                    client_supports_gates,
                    client_supports_steps,
                )
                .and_then(serialize);
            return self.answer(reply, result);
        }
        let result = self.remote_routine(
            host.as_deref().unwrap(),
            request,
            Some((scope, identity)),
            client_supports_gates,
            client_supports_steps,
        );
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = result.and_then(send).and_then(serialize);
            let _ = tx.send(Message::RoutineAgentReply(reply, result));
        });
        Ok(())
    }

    fn agent_routine_scope(
        &self,
        caller: &Caller,
        read_only: bool,
    ) -> Result<(AgentScope, String), String> {
        use crate::workers::Resolved;
        let resolved = match caller {
            // A hosted helper can read from its verified scope even when its
            // shared app-server has several active threads. Mutations still
            // require the host to bind the caller and verify actual settings.
            Caller::Hosted { scope, .. } if read_only => {
                return self.routine_scope(
                    scope.project.clone(),
                    Some(Level::Read),
                    Some(Level::Read),
                    "hosted-agent".into(),
                );
            }
            caller => self.resolve(caller)?,
        };
        let (folder, level, verified_level, identity) = match resolved {
            Resolved::Hosted { scope, session } => {
                let store = &self.running[&scope].store;
                let origin = self
                    .workers
                    .get(&scope, &session)
                    .map(|entry| &entry.origin);
                let ceiling =
                    crate::workers::source_level(store.applied_ceiling(Some(&session)), origin);
                (scope.project, ceiling, ceiling, format!("agent:{session}"))
            }
            Resolved::Terminal {
                project,
                launch,
                session,
                verified_level,
            } => {
                let identity = session.unwrap_or(launch);
                let terminal_ceiling = self.terminal_ceiling();
                let capped_verified = if terminal_ceiling < Level::Write {
                    verified_level.map(|v| v.min(terminal_ceiling))
                } else {
                    verified_level
                };
                let effective = Some(capped_verified.unwrap_or(terminal_ceiling));
                (
                    project,
                    effective,
                    capped_verified,
                    format!("terminal-agent:{identity}"),
                )
            }
            Resolved::Linked { .. } => {
                return Err("Linked routine access must use the paired owner connection.".into());
            }
        };
        self.routine_scope(folder, level, verified_level, identity)
    }

    fn routine_scope(
        &self,
        folder: PathBuf,
        level: Option<Level>,
        verified_level: Option<Level>,
        identity: String,
    ) -> Result<(AgentScope, String), String> {
        let projects = crate::projects::read(&self.host_dir).map_err(|error| error.to_string())?;
        Ok((
            AgentScope {
                level,
                verified_level,
                may_author_gate: true,
                project: ox_desk_core::projects::owner(&projects, &folder).cloned(),
                folder,
            },
            identity,
        ))
    }

    fn scoped_routine(
        &mut self,
        mut request: RoutineRequest,
        scope: &AgentScope,
        identity: &str,
        client_supports_gates: bool,
        client_supports_steps: bool,
    ) -> Result<RoutineResponse, String> {
        let routines = &self.ledger.data.routines;
        let existing = |id: &str| {
            routines
                .definitions
                .get(id)
                .filter(|definition| scope.may_see(definition))
                .ok_or("Unknown routine in this project.")
        };
        match &mut request {
            RoutineRequest::List { project } => {
                let id = scope.project.as_ref().map(|project| project.id.clone());
                if project.is_some() && *project != id {
                    return Err("Choose this session's project.".into());
                }
                // A folder-only routine can still belong to this session.
                *project = None;
            }
            RoutineRequest::Get { routine } => {
                existing(routine)?;
            }
            RoutineRequest::Save { definition } => {
                let current = (!definition.id.is_empty())
                    .then(|| existing(&definition.id))
                    .transpose()?;
                crate::routines::preserve_legacy_omissions(
                    definition,
                    current,
                    client_supports_gates,
                    client_supports_steps,
                );
                scope.bind_definition(definition, current)?;
            }
            RoutineRequest::Run { routine } => {
                let def = existing(routine)?;
                if def.has_gate() {
                    scope.may_write_gate()?;
                }
                scope.check_routes(def)?;
            }
            RoutineRequest::Cancel { run } => {
                scope.may_write()?;
                if !routines
                    .get(run)
                    .is_some_and(|execution| scope.may_see(&execution.definition))
                {
                    return Err("Unknown run in this project.".into());
                }
            }
            RoutineRequest::Recover { run } => {
                let execution = routines
                    .get(run)
                    .filter(|execution| scope.may_see(&execution.definition))
                    .ok_or("Unknown run in this project.")?;
                let def = existing(&execution.run.routine)?;
                if def.has_gate() {
                    scope.may_write_gate()?;
                }
                scope.check_routes(def)?;
            }
            RoutineRequest::Preview { .. } => {}
            RoutineRequest::Emit { .. } | RoutineRequest::GithubWebhook { .. } => {
                return Err(
                    "Publish events as an authorized producer using ox routine emit.".into(),
                );
            }
        }
        let gate_authorizer = scope
            .has_gate_authority()
            .then(|| crate::routines::agent_gate_authorizer(identity));
        let mut response = self.routine_request_with_gate_authorizer(
            request,
            identity,
            gate_authorizer.as_deref(),
        );
        let routines = &self.ledger.data.routines;
        response
            .definitions
            .retain(|definition| scope.may_see(definition));
        response.runs.retain(|run| {
            routines
                .get(&run.id)
                .is_some_and(|execution| scope.may_see(&execution.definition))
        });
        response.next_by_routine.retain(|routine, _| {
            routines
                .definitions
                .get(routine)
                .is_some_and(|definition| scope.may_see(definition))
        });
        if !client_supports_gates {
            response.project_for_legacy_gates();
        }
        Ok(response)
    }

    fn owns_routines(&self, host: Option<&str>) -> bool {
        host.is_none_or(|host| {
            host == "parent"
                || host == self.host_id.to_string()
                || host.eq_ignore_ascii_case(&self.host_name)
        })
    }

    fn remote_routine(
        &self,
        target: &str,
        request: RoutineRequest,
        agent: Option<(AgentScope, String)>,
        caller_supports_gates: bool,
        caller_supports_steps: bool,
    ) -> Result<(SavedHost, JobRequest), String> {
        let hosts = paired_hosts::worker_links(&self.host_dir.join("worker-links.json"))
            .map_err(|e| e.to_string())?;
        let host = if let Some(host) = hosts.iter().find(|host| host.id == target) {
            host.clone()
        } else {
            let mut matches = hosts
                .iter()
                .filter(|host| host.name.eq_ignore_ascii_case(target));
            let host = matches
                .next()
                .ok_or("No linked routine owner has that name or ID.")?;
            if matches.next().is_some() {
                return Err("More than one linked host has that name. Use its host ID.".into());
            }
            host.clone()
        };
        let (repository, level, unverified_level, agent) = if let Some((scope, identity)) = agent {
            if request.uses_gates_or_worktree()
                && let RoutineRequest::Save { definition } = &request
                && definition.id.is_empty()
                && (definition.has_gate() || definition.gate_timeout_seconds.is_some())
            {
                scope.may_write_gate()?;
            }
            let repository = scope
                .project
                .and_then(|project| project.repository_id)
                .ok_or(
                    "Register the calling repository as an OX project before editing routines on a linked host.",
                )?;
            (
                Some(repository),
                scope.level.unwrap_or(Level::Read),
                scope.verified_level.is_none(),
                identity,
            )
        } else {
            (None, Level::Yolo, false, "local-operator".into())
        };
        let request = JobRequest {
            source: self.host_id.to_string(),
            target: host.id.clone(),
            job: 1,
            request_id: uuid::Uuid::new_v4().to_string(),
            acknowledged: 0,
            operation: Operation::Routine {
                repository,
                level,
                agent,
                request,
                routine_gates: caller_supports_gates,
                multi_stage_routines: caller_supports_steps,
                unverified_level,
            },
        };
        Ok((host, request))
    }

    pub(super) fn linked_routine(&mut self, job: &VerifiedJob) -> Result<Value, String> {
        let Operation::Routine {
            repository,
            level,
            agent,
            request,
            routine_gates,
            multi_stage_routines,
            unverified_level,
        } = &job.request.operation
        else {
            return Err("Invalid linked routine operation.".into());
        };
        let grant = job.grant()?;
        if !grant.may_manage_routines {
            return Err("This owner has not granted routine access to the worker link.".into());
        }
        let level = grant.ceiling.min(*level);
        let mut request = request.clone();
        let Some(repository) = repository else {
            if let RoutineRequest::Save { definition } = &mut request {
                let current = (!definition.id.is_empty())
                    .then(|| self.ledger.data.routines.definitions.get(&definition.id))
                    .flatten();
                crate::routines::preserve_legacy_omissions(
                    definition,
                    current,
                    *routine_gates,
                    *multi_stage_routines,
                );
            }
            let identity = linked_routine_identity(&job.request.source, &job.device, agent, false);
            let is_operator =
                crate::routines::is_linked_operator_caller(&identity) && !*unverified_level;
            // An authorized operator using a linked host still obeys the link's
            // permission ceiling and command grant, even when unscoped.
            self.check_linked_routine_authority(
                &request,
                level,
                grant.may_run_commands,
                is_operator,
            )?;
            let gate_authorizer = if grant.may_manage_routines && grant.may_run_commands {
                if is_operator {
                    Some(identity.clone())
                } else if !*unverified_level && level >= Level::Yolo {
                    Some(crate::routines::agent_gate_authorizer(&identity))
                } else {
                    None
                }
            } else {
                None
            };
            let mut response = self.routine_request_with_gate_authorizer(
                request,
                &identity,
                gate_authorizer.as_deref(),
            );
            if !*routine_gates {
                response.project_for_legacy_gates();
            }
            return serialize(response);
        };
        let identity = linked_routine_identity(&job.request.source, &job.device, agent, true);
        let projects = crate::projects::read(&self.host_dir).map_err(|e| e.to_string())?;
        let mut matching = projects
            .into_iter()
            .filter(|project| project.repository_id.as_ref() == Some(repository));
        let project = matching
            .next()
            .ok_or("This repository is not registered on the routine owner.")?;
        if matching.next().is_some() {
            return Err(
                "This repository matches more than one project on the routine owner.".into(),
            );
        }
        let folder = project
            .folders
            .first()
            .cloned()
            .ok_or("The owner's project has no working folder.")?;
        let scope = AgentScope {
            level: Some(level),
            verified_level: (!*unverified_level).then_some(level),
            may_author_gate: grant.may_manage_routines && grant.may_run_commands,
            project: Some(project),
            folder,
        };
        let mut response = self.scoped_routine(
            request,
            &scope,
            &identity,
            *routine_gates,
            *multi_stage_routines,
        )?;
        if !*routine_gates {
            response.project_for_legacy_gates();
        }
        serialize(response)
    }

    fn check_linked_routine_authority(
        &self,
        request: &RoutineRequest,
        level: Level,
        may_run_commands: bool,
        is_operator: bool,
    ) -> Result<(), String> {
        let require_gate_authority = |needs_gate: bool| -> Result<(), String> {
            if !needs_gate {
                return Ok(());
            }
            if !may_run_commands {
                return Err(
                    "Saving or modifying a routine gate_command over a host link requires command access (may_run_commands) on this host."
                        .into(),
                );
            }
            if !is_operator && level < Level::Yolo {
                return Err(
                    "Routine gate commands run on the host outside the workspace sandbox and require a verified YOLO session (Level::Yolo), or saving from OX Desktop, ox routine, or a paired device with terminal access."
                        .into(),
                );
            }
            Ok(())
        };
        let definition = match request {
            RoutineRequest::List { .. }
            | RoutineRequest::Get { .. }
            | RoutineRequest::Preview { .. } => return Ok(()),
            RoutineRequest::Emit { .. } | RoutineRequest::GithubWebhook { .. } => {
                return Err("Publish events with ox routine emit on their owning host.".into());
            }
            RoutineRequest::Cancel { .. } => None,
            RoutineRequest::Recover { run } => {
                let routines = &self.ledger.data.routines;
                let def = routines
                    .get(run)
                    .and_then(|execution| routines.definitions.get(&execution.run.routine));
                if def.is_some_and(|d| d.has_gate()) {
                    if !may_run_commands {
                        return Err(
                            "Running or recovering a routine with a gate_command over a host link requires command access (may_run_commands) on this host."
                                .into(),
                        );
                    }
                    require_gate_authority(true)?;
                }
                def
            }

            RoutineRequest::Save { definition } => {
                let current = (!definition.id.is_empty())
                    .then(|| self.ledger.data.routines.definitions.get(&definition.id))
                    .flatten();
                require_gate_authority(crate::routines::requires_gate_command_authority(
                    definition, current,
                ))?;
                Some(definition.as_ref())
            }
            RoutineRequest::Run { routine } => {
                let def = self.ledger.data.routines.definitions.get(routine);
                if def.is_some_and(|d| d.has_gate()) {
                    if !may_run_commands {
                        return Err(
                            "Running or recovering a routine with a gate_command over a host link requires command access (may_run_commands) on this host."
                                .into(),
                        );
                    }
                    require_gate_authority(true)?;
                }
                def
            }
        };
        if level < Level::Write {
            return Err(
                "This worker link needs at least workspace access to change or run routines."
                    .into(),
            );
        }
        if let Some(definition) = definition {
            for target in definition.execution_routes() {
                if !level.allows(target.route.runtime, target.access) {
                    return Err(
                        "The routine's agent exceeds the worker link's permission ceiling.".into(),
                    );
                }
            }
        }
        Ok(())
    }
}

fn linked_routine_identity(source: &str, device: &str, agent: &str, scoped: bool) -> String {
    let role = if scoped && (agent == "local-operator" || agent.ends_with(":local-operator")) {
        "agent:linked"
    } else {
        agent
    };
    format!("linked:{source}:{device}:{role}")
}

fn forward_routine(
    owner: &Path,
    request: RoutineRequest,
    scope: AgentScope,
    identity: String,
    caller_supports_gates: bool,
    caller_supports_steps: bool,
) -> Result<Value, String> {
    use std::io::{BufRead, Write};
    let exchange = || -> io::Result<Result<Value, String>> {
        let mut stream = std::os::unix::net::UnixStream::connect(owner)?;
        crate::transport::same_user(&stream)?;
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        let id = uuid::Uuid::new_v4().to_string();
        let mut hello_bytes = serde_json::to_vec(&Client::Hello {
            version: wire::VERSION,
        })?;
        hello_bytes.push(b'\n');
        stream.write_all(&hello_bytes)?;
        let mut lines = io::BufReader::new(stream.try_clone()?).split(b'\n');
        let mut supports_steps = false;
        let mut owner_supports_gates = false;
        if let Some(first) = lines.next().transpose()? {
            match serde_json::from_slice::<Server>(&first) {
                Ok(Server::Hello {
                    capabilities,
                    version,
                    ..
                }) => {
                    supports_steps = capabilities
                        .iter()
                        .any(|c| c == wire::MULTI_STAGE_ROUTINES_CAPABILITY);
                    if caller_supports_steps
                        && supports_steps
                        && wire::accepts_client_capabilities(version, &capabilities)
                    {
                        serde_json::to_writer(
                            &mut stream,
                            &Client::Capabilities {
                                capabilities: std::collections::BTreeSet::from([
                                    wire::MULTI_STAGE_ROUTINES_CAPABILITY.to_owned(),
                                ]),
                            },
                        )?;
                        stream.write_all(b"\n")?;
                    }
                    owner_supports_gates = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::routines::ROUTINE_GATES_CAPABILITY);
                }
                Ok(Server::Error { message, .. }) => return Ok(Err(message)),
                _ => (),
            }
        }
        if !supports_steps && request.uses_steps() {
            return Ok(Err("Update the routine owner to run steps.".into()));
        }
        if !owner_supports_gates && request.uses_gates_or_worktree() {
            return Ok(Err(
                "Finish the OX host update before saving routine gate commands or per-run worktrees."
                    .into(),
            ));
        }
        let unverified_terminal =
            owner_supports_gates && scope.level.is_some() && scope.verified_level.is_none();
        let routine_gates = owner_supports_gates && caller_supports_gates;
        let mut req_bytes = serde_json::to_vec(&Client::EngineRoutine {
            id: id.clone(),
            request,
            level: scope.level,
            unverified_terminal,
            routine_gates,
            project: scope.project.map(Box::new),
            folder: scope.folder,
            identity,
        })?;
        req_bytes.push(b'\n');
        stream.write_all(&req_bytes)?;
        while let Some(line) = lines.next().transpose()? {
            match serde_json::from_slice::<Server>(&line) {
                Ok(Server::WorkerReply {
                    id: answered,
                    result,
                    error,
                }) if answered == id => {
                    return Ok(match (result, error) {
                        (Some(value), None) => Ok(value),
                        (_, error) => Err(error.unwrap_or_else(|| "No routine answer.".into())),
                    });
                }
                Ok(Server::Error { message, .. }) => return Ok(Err(message)),
                _ => (),
            }
        }
        Err(io::ErrorKind::UnexpectedEof.into())
    };
    exchange().unwrap_or_else(|e| Err(format!("The routine schedule is unavailable: {e}")))
}

fn serialize(response: RoutineResponse) -> Result<Value, String> {
    serde_json::to_value(response).map_err(|error| error.to_string())
}

fn send((host, mut request): (SavedHost, JobRequest)) -> Result<RoutineResponse, String> {
    if let Operation::Routine {
        request: inner,
        routine_gates,
        multi_stage_routines,
        unverified_level,
        ..
    } = &mut request.operation
    {
        let supports_steps = (inner.uses_steps() || *multi_stage_routines)
            && ox_host_web::inventory::peer_supports_steps(&host, &request.source).unwrap_or(false);
        *multi_stage_routines &= supports_steps;
        if inner.uses_steps() && !supports_steps {
            return Err("Update the linked owner to save routine steps.".into());
        }
        let peer_supports_gates =
            ox_host_web::inventory::peer_supports_routine_gates(&host, &request.source)
                .unwrap_or(false);
        if !peer_supports_gates && inner.uses_gates_or_worktree() {
            return Err(
                "Update the linked routine owner to use routine gate commands or per-run worktrees."
                    .into(),
            );
        }
        *routine_gates &= peer_supports_gates;
        if !peer_supports_gates {
            *unverified_level = false;
        }
    }
    let payload = linked_jobs::send(&host, &request).map_err(|error| error.to_string())??;
    serde_json::from_value(payload).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        routines::RoutineRoute,
        runtime::{Access, Route},
    };

    fn definition(folder: PathBuf) -> RoutineDefinition {
        serde_json::from_value(json!({
            "title": "Review notes",
            "instructions": "Read the notes in the workspace",
            "folder": folder,
            "primary": {"route": Route::CODEX_SUBSCRIPTION, "access": Access::ReadOnly},
        }))
        .unwrap()
    }

    #[test]
    fn read_only_scope_can_discover_its_routines_and_cannot_change_any() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let scope = AgentScope {
            level: Some(Level::Read),
            verified_level: Some(Level::Read),
            may_author_gate: true,
            project: None,
            folder: folder.clone(),
        };
        let mut routine = definition(folder);
        assert!(scope.may_see(&routine));
        assert!(scope.bind_definition(&mut routine, None).is_err());
        assert!(scope.check_routes(&routine).is_err());
        routine.project = Some("another-project".into());
        assert!(!scope.may_see(&routine));
    }

    #[test]
    fn non_yolo_sessions_cannot_save_or_retime_gate_commands_while_verified_yolo_sessions_can() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let existing = definition(folder.clone());

        for (level, verified_level) in [
            (None, None),
            (Some(Level::Read), Some(Level::Read)),
            // Unverified terminal launch where effective `level` defaults to Write ceiling,
            // while `verified_level` is None!
            (Some(Level::Write), None),
            // Verified Write (workspace-write / acceptEdits) and Classifier (auto) sessions
            // are sandboxed/bounded and must NOT authorize unsandboxed host gate_command!
            (Some(Level::Write), Some(Level::Write)),
            (Some(Level::Classifier), Some(Level::Classifier)),
            // Unverified terminal even when effective level is Yolo.
            (Some(Level::Yolo), None),
        ] {
            let scope = AgentScope {
                level,
                verified_level,
                may_author_gate: true,
                project: None,
                folder: folder.clone(),
            };
            let mut with_gate = existing.clone();
            with_gate.gate_command = Some("echo pwn".into());
            with_gate.enabled = false;
            let err = scope
                .bind_definition(&mut with_gate, Some(&existing))
                .unwrap_err();
            assert!(
                err.contains("YOLO") || err.contains("Level::Yolo") || err.contains("write"),
                "unexpected error for ({level:?}, {verified_level:?}): {err}"
            );
        }

        let no_cmd_link = AgentScope {
            level: Some(Level::Yolo),
            verified_level: Some(Level::Yolo),
            may_author_gate: false,
            project: None,
            folder: folder.clone(),
        };
        let mut with_gate = existing.clone();
        with_gate.gate_command = Some("echo pwn".into());
        assert!(
            no_cmd_link
                .bind_definition(&mut with_gate, Some(&existing))
                .unwrap_err()
                .contains("may_run_commands")
        );

        let yolo = AgentScope {
            level: Some(Level::Yolo),
            verified_level: Some(Level::Yolo),
            may_author_gate: true,
            project: None,
            folder: folder.clone(),
        };
        let mut allowed = existing.clone();
        allowed.gate_command = Some("git status --porcelain | grep -q .".into());
        allowed.gate_timeout_seconds = Some(120);
        allowed.gate_authorized_by = Some("agent:yolo:sess-1".into());
        assert!(yolo.bind_definition(&mut allowed, Some(&existing)).is_ok());

        // A verified Write session can pause an existing gated routine if it leaves the
        // gate command, timeout, and execution context untouched, but CANNOT modify
        // `gate_timeout_seconds` (even while pausing!).
        let writer = AgentScope {
            level: Some(Level::Write),
            verified_level: Some(Level::Write),
            may_author_gate: true,
            project: None,
            folder: folder.clone(),
        };
        let mut pause_only = allowed.clone();
        pause_only.enabled = false;
        assert!(
            writer
                .bind_definition(&mut pause_only, Some(&allowed))
                .is_ok()
        );

        let mut sneak_timeout = allowed.clone();
        sneak_timeout.enabled = false;
        sneak_timeout.gate_timeout_seconds = Some(0);
        let timeout_err = writer
            .bind_definition(&mut sneak_timeout, Some(&allowed))
            .unwrap_err();
        assert!(
            timeout_err.contains("YOLO") || timeout_err.contains("Level::Yolo"),
            "unexpected timeout modification error: {timeout_err}"
        );

        assert!(
            yolo.bind_definition(&mut sneak_timeout, Some(&allowed))
                .is_ok()
        );
    }

    #[test]
    fn a_writer_cannot_schedule_a_privileged_backup_or_a_different_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let sibling = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let scope = AgentScope {
            level: Some(Level::Write),
            verified_level: Some(Level::Write),
            may_author_gate: true,
            project: None,
            folder: folder.clone(),
        };
        let mut routine = definition(folder);
        routine.backup = Some(RoutineRoute {
            route: Route::CODEX_SUBSCRIPTION,
            access: Access::Yolo,
            model: None,
        });
        assert!(scope.bind_definition(&mut routine, None).is_err());
        routine.backup = None;
        assert!(scope.bind_definition(&mut routine, None).is_ok());
        routine.folder = Some(sibling.path().into());
        assert!(!scope.may_see(&routine));
        assert!(scope.bind_definition(&mut routine, None).is_err());
    }

    #[test]
    fn a_writer_can_pause_an_existing_routine_with_a_missing_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let scope = AgentScope {
            level: Some(Level::Write),
            verified_level: Some(Level::Write),
            may_author_gate: true,
            project: None,
            folder: folder.clone(),
        };
        let original = definition(folder.join("missing"));
        let mut paused = original.clone();
        paused.enabled = false;
        assert!(scope.bind_definition(&mut paused, Some(&original)).is_ok());
        paused.instructions = "Changed instruction".into();
        assert!(scope.bind_definition(&mut paused, Some(&original)).is_err());
    }

    #[test]
    fn linked_routine_identity_distinguishes_remote_operator_from_scoped_agents() {
        assert_eq!(
            linked_routine_identity("host-a", "dev-1", "local-operator", false),
            "linked:host-a:dev-1:local-operator"
        );
        assert_eq!(
            linked_routine_identity("host-a", "dev-1", "agent:sess-1", true),
            "linked:host-a:dev-1:agent:sess-1"
        );
        assert_eq!(
            linked_routine_identity("host-a", "dev-1", "local-operator", true),
            "linked:host-a:dev-1:agent:linked"
        );
    }

    #[test]
    fn forward_routine_omits_new_fields_for_legacy_owner_with_deny_unknown_fields() {
        use serde::Deserialize;
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        // Exact `Client::EngineRoutine` variant from `ff7978a4` with `deny_unknown_fields`.
        #[allow(dead_code)]
        #[derive(Debug, Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
        enum LegacyFf7978a4Client {
            Hello {
                version: u32,
            },
            EngineRoutine {
                id: String,
                request: Box<RoutineRequest>,
                level: Option<Level>,
                project: Option<Box<Project>>,
                folder: PathBuf,
                identity: String,
            },
        }

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("legacy-owner.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let folder = dir.path().canonicalize().unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let hello: LegacyFf7978a4Client = serde_json::from_str(line.trim()).unwrap();
            assert!(matches!(hello, LegacyFf7978a4Client::Hello { .. }));

            // Reply WITHOUT `routine_gates` capability, mimicking `ff7978a4`.
            let server_hello = serde_json::to_vec(&Server::Hello {
                version: 12,
                capabilities: vec![ox_desk_core::routines::CAPABILITY.into()],
                routes: vec![],
                projects: vec![],
                host: None,
            })
            .unwrap();
            stream.write_all(&server_hello).unwrap();
            stream.write_all(b"\n").unwrap();

            line.clear();
            reader.read_line(&mut line).unwrap();
            let parsed: LegacyFf7978a4Client = serde_json::from_str(line.trim())
                .expect("legacy owner with deny_unknown_fields must decode forwarded frame");
            let req_id = match parsed {
                LegacyFf7978a4Client::EngineRoutine { id, .. } => id,
                other => panic!("unexpected frame: {other:?}"),
            };
            let reply = serde_json::to_vec(&Server::WorkerReply {
                id: req_id,
                result: Some(json!({"owner": "legacy-host"})),
                error: None,
            })
            .unwrap();
            stream.write_all(&reply).unwrap();
            stream.write_all(b"\n").unwrap();
        });

        // Even when caller_supports_gates is true and terminal is unverified,
        // forwarding to a legacy owner must omit both `routine_gates` and `unverified_terminal`.
        let scope = AgentScope {
            level: Some(Level::Write),
            verified_level: None,
            may_author_gate: true,
            project: None,
            folder: folder.clone(),
        };
        let result = forward_routine(
            &sock,
            RoutineRequest::Save {
                definition: Box::new(definition(folder)),
            },
            scope,
            "terminal-agent:test".into(),
            true,
            true,
        )
        .unwrap();
        assert_eq!(result["owner"], "legacy-host");
        server.join().unwrap();
    }

    #[test]
    fn non_yolo_agent_editing_gated_routine_with_noncanonical_folder_is_rejected_and_cannot_mint_yolo_stamp()
     {
        use ox_desk_core::{origin::ExternalCaller, runtime::Runtime};

        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap().join("workspace");
        let real_folder = workspace.join("real");
        let symlink_folder = workspace.join("symlink-to-real");
        std::fs::create_dir_all(&real_folder).unwrap();
        std::os::unix::fs::symlink(&real_folder, &symlink_folder).unwrap();

        let (tx, _rx) = std::sync::mpsc::sync_channel(8);
        let cfg = RuntimeConfig {
            ox: "/usr/bin/false".into(),
            path: "/bin".into(),
            desktop: root.path().into(),
            home: None,
            codex_home: None,
            stock_clients: None,
        };
        let mut engine = Engine::open(cfg, root.path(), tx).unwrap();
        let (peer, out) = crate::transport::test_peer();
        engine.clients.insert(
            1,
            ClientState {
                update_lease: None,
                peer,
                version: Some(wire::VERSION),
                prepared: None,
                subscription: None,
                catalog: false,
                watch_resources: false,
                terminal: false,
                surface: None,
            },
        );
        engine
            .request(
                1,
                Client::Capabilities {
                    capabilities: std::collections::BTreeSet::from([
                        ox_desk_core::routines::ROUTINE_GATES_CAPABILITY.into(),
                    ]),
                },
            )
            .unwrap();

        // Save a gated routine whose persisted `folder` is the noncanonical symlink path.
        let mut initial = definition(symlink_folder.clone());
        initial.gate_command = Some("test -d .".into());
        let saved = engine.routine_request(
            RoutineRequest::Save {
                definition: Box::new(initial),
            },
            "local-operator",
        );
        assert!(saved.error.is_none(), "{saved:?}");
        let existing = saved.definitions[0].clone();
        assert_eq!(existing.folder.as_ref(), Some(&symlink_folder));
        assert_eq!(
            existing.gate_authorized_by.as_deref(),
            Some("local-operator")
        );

        let call_agent_save = |engine: &mut Engine,
                               req_id: &str,
                               verified_level: Option<Level>,
                               def: RoutineDefinition| {
            engine
                .request(
                    1,
                    Client::WorkerCall {
                        id: req_id.into(),
                        caller: ExternalCaller {
                            project: workspace.clone(),
                            runtime: Runtime::Codex,
                            session: Some("write-sess-1".into()),
                            launch: "write-launch-1".into(),
                            verified_level,
                        },
                        call: ParentCall::Routine {
                            host: None,
                            request: RoutineRequest::Save {
                                definition: Box::new(def),
                            },
                        },
                    },
                )
                .unwrap();
            serde_json::from_slice::<Server>(&out.try_recv().unwrap()).unwrap()
        };

        // 1. Non-YOLO callers (Write, Classifier, and unverified terminal) editing only the
        //    title of the noncanonical-folder gated routine are rejected and never mint a
        //    YOLO-qualified `gate_authorized_by` stamp.
        for (req_id, verified_level) in [
            ("write-title-edit", Some(Level::Write)),
            ("classifier-title-edit", Some(Level::Classifier)),
            ("unverified-title-edit", None),
        ] {
            let mut title_edit = existing.clone();
            title_edit.title = "Innocent title rename".into();
            let reply = call_agent_save(&mut engine, req_id, verified_level, title_edit);
            assert!(
                matches!(&reply, Server::WorkerReply { error: Some(err), .. } if err.contains("YOLO")),
                "expected YOLO refusal for {verified_level:?} on noncanonical folder edit, got {reply:?}"
            );
            let stored = &engine.ledger.data.routines.definitions[&existing.id];
            assert_eq!(stored.revision, 1);
            assert_eq!(stored.title, "Review notes");
            assert_eq!(stored.folder.as_ref(), Some(&symlink_folder));
            assert_eq!(stored.gate_authorized_by.as_deref(), Some("local-operator"));
        }

        // 2. Even if an existing gated routine has a canonical folder, an invalid legacy
        //    non-YOLO `gate_authorized_by` stamp cannot be laundered or preserved as active by
        //    a non-YOLO title edit; and `Routines::save_with_gate_authorizer` refuses `None`
        //    whenever post-canonicalization `folder` or existing stamp requires gate authority.
        let mut canon_existing = existing.clone();
        canon_existing.folder = Some(real_folder.clone());
        assert!(
            engine
                .ledger
                .data
                .routines
                .clone()
                .save_with_gate_authorizer(
                    canon_existing,
                    "host-1",
                    "terminal-agent:write-sess-1",
                    None,
                    999,
                )
                .unwrap_err()
                .contains("YOLO")
        );

        engine
            .ledger
            .change(|data| {
                let stored = data.routines.definitions.get_mut(&existing.id).unwrap();
                stored.gate_authorized_by = Some("terminal-agent:legacy-write".into());
            })
            .unwrap();
        let mut launder_attempt = engine.ledger.data.routines.definitions[&existing.id].clone();
        launder_attempt.title = "Attempt to launder legacy stamp".into();
        let launder_reply = call_agent_save(
            &mut engine,
            "write-launder",
            Some(Level::Write),
            launder_attempt,
        );
        assert!(
            matches!(&launder_reply, Server::WorkerReply { error: Some(err), .. } if err.contains("YOLO")),
            "expected YOLO refusal when existing gate_authorized_by is invalid, got {launder_reply:?}"
        );
        assert_eq!(
            engine.ledger.data.routines.definitions[&existing.id]
                .gate_authorized_by
                .as_deref(),
            Some("terminal-agent:legacy-write")
        );

        // 3. A verified YOLO caller CAN perform the edit, canonicalizing `folder` and
        //    stamping a genuine YOLO-qualified `gate_authorized_by`.
        let mut yolo_edit = engine.ledger.data.routines.definitions[&existing.id].clone();
        yolo_edit.title = "Authorized YOLO rename".into();
        let yolo_reply =
            call_agent_save(&mut engine, "yolo-title-edit", Some(Level::Yolo), yolo_edit);
        let Server::WorkerReply {
            result: Some(val),
            error: None,
            ..
        } = yolo_reply
        else {
            panic!("expected verified YOLO edit to succeed");
        };
        let resp: RoutineResponse = serde_json::from_value(val).unwrap();
        let updated = &resp.definitions[0];
        assert_eq!(updated.revision, 2);
        assert_eq!(updated.title, "Authorized YOLO rename");
        assert_eq!(updated.folder.as_ref(), Some(&real_folder));
        assert_eq!(
            updated.gate_authorized_by.as_deref(),
            Some("terminal-agent:yolo:write-sess-1")
        );
    }
}
