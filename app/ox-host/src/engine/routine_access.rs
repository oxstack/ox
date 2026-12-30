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

    fn check_routes(&self, definition: &RoutineDefinition) -> Result<(), String> {
        let ceiling = self.may_write()?;
        for target in std::iter::once(&definition.primary).chain(&definition.backup) {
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
            && current.is_some_and(|current| {
                current.folder == definition.folder
                    && current.project == definition.project
                    && current.checkout == definition.checkout
                    && current.gate_command == definition.gate_command
                    && current.instructions == definition.instructions
                    && current.primary == definition.primary
                    && current.backup == definition.backup
            })
        {
            // A routine can be paused while its working directory is unavailable.
            self.may_write()?;
            return Ok(());
        }
        // Any agent-created or modified gate_command requires verified Level::Write or higher.
        let gate_changed = definition
            .gate_command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            != current
                .and_then(|c| c.gate_command.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
        if gate_changed {
            self.may_write().map_err(|_| {
                "Saving or modifying a routine gate_command requires verified write access (Level::Write or higher) in this project.".to_owned()
            })?;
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
        project: Option<Box<Project>>,
        folder: PathBuf,
        identity: String,
    ) -> io::Result<()> {
        let scope = AgentScope {
            level,
            project: project.map(|p| *p),
            folder,
        };
        let result = self
            .scoped_routine(request, &scope, &identity)
            .and_then(serialize);
        self.answer(Replier::Client(client, key), result)
    }

    pub(super) fn routine_client(
        &mut self,
        client: u64,
        key: String,
        host: Option<String>,
        request: RoutineRequest,
    ) -> io::Result<()> {
        if self.owns_routines(host.as_deref()) {
            let response = self.routine_request(request, &format!("local-client-{client}"));
            return self.reply(client, Server::Routines { id: key, response });
        }
        let result = self.remote_routine(host.as_deref().unwrap(), request, None);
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
                let result = forward_routine(&owner, request, scope, identity);
                let _ = tx.send(Message::RoutineAgentReply(reply, result));
            });
            return Ok(());
        }
        if self.owns_routines(host.as_deref()) {
            let result = self
                .scoped_routine(request, &scope, &identity)
                .and_then(serialize);
            return self.answer(reply, result);
        }
        let result =
            self.remote_routine(host.as_deref().unwrap(), request, Some((scope, identity)));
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
                    "hosted-agent".into(),
                );
            }
            caller => self.resolve(caller)?,
        };
        let (folder, level, identity) = match resolved {
            Resolved::Hosted { scope, session } => {
                let store = &self.running[&scope].store;
                let origin = self
                    .workers
                    .get(&scope, &session)
                    .map(|entry| &entry.origin);
                let ceiling =
                    crate::workers::source_level(store.applied_ceiling(Some(&session)), origin);
                (scope.project, ceiling, format!("agent:{session}"))
            }
            Resolved::Terminal {
                project,
                launch,
                session,
            } => {
                let identity = session.unwrap_or(launch);
                (
                    project,
                    Some(self.terminal_ceiling()),
                    format!("terminal-agent:{identity}"),
                )
            }
            Resolved::Linked { .. } => {
                return Err("Linked routine access must use the paired owner connection.".into());
            }
        };
        self.routine_scope(folder, level, identity)
    }

    fn routine_scope(
        &self,
        folder: PathBuf,
        level: Option<Level>,
        identity: String,
    ) -> Result<(AgentScope, String), String> {
        let projects = crate::projects::read(&self.host_dir).map_err(|error| error.to_string())?;
        Ok((
            AgentScope {
                level,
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
                scope.bind_definition(definition, current)?;
            }
            RoutineRequest::Run { routine } => scope.check_routes(existing(routine)?)?,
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
                scope.check_routes(existing(&execution.run.routine)?)?;
            }
            RoutineRequest::Preview { .. } => {}
            RoutineRequest::Emit { .. } | RoutineRequest::GithubWebhook { .. } => {
                return Err(
                    "Publish events as an authorized producer using ox routine emit.".into(),
                );
            }
        }
        let mut response = self.routine_request(request, identity);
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
        let (repository, level, agent) = if let Some((scope, identity)) = agent {
            let repository = scope.project.and_then(|project| project.repository_id)
                .ok_or("Register the calling repository as an OX project before editing routines on a linked host.")?;
            (
                Some(repository),
                scope.level.unwrap_or(Level::Read),
                identity,
            )
        } else {
            (None, Level::Yolo, "local-operator".into())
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
        } = &job.request.operation
        else {
            return Err("Invalid linked routine operation.".into());
        };
        let grant = job.grant()?;
        if !grant.may_manage_routines {
            return Err("This owner has not granted routine access to the worker link.".into());
        }
        let level = grant.ceiling.min(*level);
        let Some(repository) = repository else {
            // An authorized operator using a linked host still obeys the link's
            // permission ceiling, even when the operation isn't project-scoped.
            self.check_linked_routine_authority(request, level)?;
            let identity = linked_routine_identity(&job.request.source, &job.device, agent, false);
            return serialize(self.routine_request(request.clone(), &identity));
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
            project: Some(project),
            folder,
        };
        self.scoped_routine(request.clone(), &scope, &identity)
            .and_then(serialize)
    }

    fn check_linked_routine_authority(
        &self,
        request: &RoutineRequest,
        level: Level,
    ) -> Result<(), String> {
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
                routines
                    .get(run)
                    .and_then(|execution| routines.definitions.get(&execution.run.routine))
            }

            RoutineRequest::Save { definition } => Some(definition.as_ref()),
            RoutineRequest::Run { routine } => self.ledger.data.routines.definitions.get(routine),
        };
        if level < Level::Write {
            return Err(
                "This worker link needs at least workspace access to change or run routines."
                    .into(),
            );
        }
        if let Some(definition) = definition {
            for target in std::iter::once(&definition.primary).chain(&definition.backup) {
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
) -> Result<Value, String> {
    use std::io::{BufRead, Write};
    let exchange = || -> io::Result<Result<Value, String>> {
        let mut stream = std::os::unix::net::UnixStream::connect(owner)?;
        crate::transport::same_user(&stream)?;
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        let id = uuid::Uuid::new_v4().to_string();
        for frame in [
            Client::Hello {
                version: wire::VERSION,
            },
            Client::EngineRoutine {
                id: id.clone(),
                request,
                level: scope.level,
                project: scope.project.map(Box::new),
                folder: scope.folder,
                identity,
            },
        ] {
            let mut bytes = serde_json::to_vec(&frame)?;
            bytes.push(b'\n');
            stream.write_all(&bytes)?;
        }
        let mut lines = io::BufReader::new(stream).split(b'\n');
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

fn send((host, request): (SavedHost, JobRequest)) -> Result<RoutineResponse, String> {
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
    fn read_only_and_unverified_sessions_cannot_save_gate_commands_while_write_sessions_can() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let existing = definition(folder.clone());

        for bad_level in [None, Some(Level::Read)] {
            let scope = AgentScope {
                level: bad_level,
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
                err.contains("write") || err.contains("Level::Write"),
                "unexpected error for {bad_level:?}: {err}"
            );
        }

        let writer = AgentScope {
            level: Some(Level::Write),
            project: None,
            folder: folder.clone(),
        };
        let mut allowed = existing.clone();
        allowed.gate_command = Some("git status --porcelain | grep -q .".into());
        assert!(
            writer
                .bind_definition(&mut allowed, Some(&existing))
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
}
