//! Resolve a worker destination on the parent before a launch creates a job.
use super::*;

pub(super) enum HostQuery {
    /// A host list. True when an agent asked: it then sees only the routes its project
    /// allows. The operator's worker sheet sees every route.
    List(Replier, bool),
    Place {
        caller: Caller,
        start: Box<WorkerStart>,
        selector: String,
        prefer_parent: bool,
        level: Level,
        reply: Replier,
    },
}

/// Where a launch goes: its explicit host, else the placement rule of the parent's
/// project (host rules over `codeox.toml`, key by key). Returns the host selector and
/// whether the parent host is preferred among equals, and moves a rule's `os` into the
/// request's needs.
pub(super) fn place(
    parent_project: &Path,
    start: &mut WorkerStart,
    rules: Option<&crate::project_workers::Governing>,
) -> Result<(String, bool), String> {
    let mut selector = start.host.take();
    let mut prefer_parent = false;
    if selector.is_none() && start.needs.is_none() {
        let overlay = rules.and_then(|r| r.overlay());
        let rule = crate::worker_placement::rule_with(
            parent_project,
            start.placement.as_deref(),
            overlay.as_ref(),
        )?;
        selector = rule.host;
        if let Some(os) = rule.os {
            prefer_parent = selector.is_none();
            start.needs.get_or_insert_with(Default::default).os = Some(os);
        }
    }
    start.placement = None;
    let selector = selector.unwrap_or_else(|| {
        if start.needs.is_some() {
            "auto"
        } else {
            "parent"
        }
        .into()
    });
    Ok((selector, prefer_parent))
}

impl Engine {
    /// Check policy, then hand the launch to the worker's own runtime. Nothing
    /// starts unless every check passes. The reply waits for the native session,
    /// or, for a YOLO child that needs the operator, returns at once with
    /// `waiting_for_operator`.
    pub(super) fn launch(
        &mut self,
        mut caller: Caller,
        mut start: WorkerStart,
        reply: Replier,
    ) -> io::Result<()> {
        if self.update_reserved() {
            return self.answer(reply, Err(crate::handover::REFUSAL.into()));
        }
        let mut prepare = || -> Result<_, String> {
            start.validate()?;
            let (parent_project, parent, level, external) =
                self.worker_source(&caller, start.mode_request())?;
            if let Caller::Hosted { hint, .. } = &mut caller {
                *hint = parent;
            }
            // The project that owns the parent's working directory, never the worker's
            // checkout, decides the rules.
            let rules = self.launch_rules(&caller, &parent_project)?;
            let max = Self::guard_launch(&caller, rules.as_ref(), &start)?;
            let level = level.map(|l| max.map_or(l, |m| l.min(m)));
            if let Some(rules) = Self::agent_rules(&caller, rules.as_ref()) {
                start.max_minutes = rules.max_minutes(start.max_minutes);
            }
            let project = ox_desk_core::worker_checkout::resolve(
                &parent_project,
                start.checkout.as_deref(),
                level == Some(Level::Yolo),
            )?;
            if start.checkout.is_some() {
                start.checkout = Some(project.clone());
            }
            let (selector, prefer_parent) = place(&parent_project, &mut start, rules.as_ref())?;
            let terminal = self.terminal_ceiling();
            let level = level.unwrap_or(terminal);
            let level = max.map_or(level, |m| level.min(m));
            if external
                && start.mode_request() == ox_desk_core::modes::ModeRequest::Inherit
                && (selector != "parent" || start.needs.is_some())
            {
                let resolved = crate::workers::grant(
                    None,
                    Some(terminal),
                    start.mode_request(),
                    start.runtime,
                )?;
                start.permission = Some(ox_desk_core::modes::ModeRequest::Level(resolved.level));
            }
            Ok((project, selector, level, prefer_parent))
        };
        let (project, selector, level, prefer_parent) = match prepare() {
            Ok(p) => p,
            Err(e) => return self.answer(reply, Err(e)),
        };
        if (selector != "parent" && uuid::Uuid::parse_str(&selector).is_err())
            || start.needs.is_some()
        {
            return self.query_hosts(
                project,
                HostQuery::Place {
                    caller,
                    start: Box::new(start),
                    selector,
                    prefer_parent,
                    level,
                    reply,
                },
            );
        }
        self.launch_on(caller, start, selector, reply)
    }

    fn launch_on(
        &mut self,
        caller: Caller,
        start: WorkerStart,
        host: String,
        reply: Replier,
    ) -> io::Result<()> {
        if self.update_reserved() || self.draining.is_some() {
            return self.answer(reply, Err(crate::handover::REFUSAL.into()));
        }
        if host != "parent" && host != self.host_id.to_string() {
            let result = self.forward_launch(caller, start, &host);
            return self.answer(reply, result);
        }
        let accepted = self.accept_launch(&caller, start);
        self.start_accepted(accepted, reply)
    }
    pub(super) fn list_hosts(&mut self, caller: &Caller, reply: Replier) -> io::Result<()> {
        use crate::workers::Resolved;
        let project = match self.resolve(caller) {
            Ok(Resolved::Hosted { scope, .. }) => scope.project,
            Ok(Resolved::Terminal { project, .. }) => project,
            Ok(Resolved::Linked { .. }) => {
                return self.answer(reply, Err("Query worker hosts on the parent host.".into()));
            }
            Err(error) => return self.answer(reply, Err(error)),
        };
        self.query_hosts(project, HostQuery::List(reply, true))
    }
    /// One call on a shell of a linked host that granted this host commands.
    /// The commands run there as that host's user, outside any sandbox of
    /// this session, so the caller's verified mode must be YOLO.
    pub(super) fn host_shell(
        &mut self,
        caller: &Caller,
        host: String,
        call: Value,
        reply: Replier,
    ) -> io::Result<()> {
        if matches!(caller, Caller::Linked { .. }) {
            return self.answer(
                reply,
                Err("Run commands on linked hosts from the parent host.".into()),
            );
        }
        let level = match self.worker_source(caller, ox_desk_core::modes::ModeRequest::Inherit) {
            Ok((_, _, level, _)) => level,
            Err(error) => return self.answer(reply, Err(error)),
        };
        if level != Some(ox_desk_core::modes::Level::Yolo) {
            return self.answer(
                reply,
                Err("Commands on a linked host run there unsandboxed, so this session must be in YOLO mode to use them.".into()),
            );
        }
        let call: ox_host_web::host_shell::Call = match serde_json::from_value(call) {
            Ok(call) => call,
            Err(_) => return self.answer(reply, Err("Unknown shell request.".into())),
        };
        let registry = self.state_dir.join("worker-links.json");
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = ox_host_web::host_shell::call(&registry, &host, &call)
                .map_err(|error| error.to_string());
            let _ = tx.send(Message::HostShellReply(reply, result));
        });
        Ok(())
    }
    /// What an agent sees of the inventory: only the routes its project allows it to use.
    pub(super) fn agent_view(&self, project: &Path, list: &mut Value) {
        let rules = crate::project_workers::governing(&self.state_dir, project);
        if let Ok(Some(rules)) = rules
            && let Some(allowed) = &rules.workers.allowed_routes
        {
            crate::project_workers::filter_routes(list, allowed);
        }
    }
    pub(super) fn query_hosts(&mut self, project: PathBuf, query: HostQuery) -> io::Result<()> {
        if let Some(waiting) = self.host_queries.get_mut(&project) {
            waiting.push(query);
            return Ok(());
        }
        self.host_queries.insert(project.clone(), vec![query]);
        let host = self.host_info();
        let config = self.config.clone();
        let registry = self.state_dir.join("worker-links.json");
        let state_dir = self.state_dir.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let runtimes = config.installed_runtimes();
            let prepared = config.prepare();
            let routes: Vec<_> = prepared
                .as_ref()
                .into_iter()
                .flat_map(|p| {
                    p.routes.iter().filter(|r| {
                        runtimes.contains(&r.runtime) && (!r.is_api() || p.has_api_provider())
                    })
                })
                .collect();
            let local = json!({"host":host, "parent_host":true, "status":"online", "runtimes":runtimes,
                "routes":routes, "codex_subscription_workers":true, "routes_known":prepared.is_ok(), "has_project":true});
            let result = ox_host_web::inventory::list(
                &registry,
                &project,
                host.id.as_deref().unwrap_or_default(),
                local,
            )
            .map(|mut list| {
                let rules = crate::project_workers::governing(&state_dir, &project);
                let overlay = match &rules {
                    Ok(rules) => rules.as_ref().and_then(|r| r.overlay()),
                    Err(e) => {
                        list["project_rules_error"] = e.clone().into();
                        None
                    }
                };
                match crate::worker_placement::rule_with(&project, None, overlay.as_ref()) {
                    Ok(rule) if rule.host.is_some() || rule.os.is_some() => {
                        list["project_placement"] = json!({"host":rule.host,"os":rule.os});
                    }
                    Err(e) => list["placement_error"] = e.into(),
                    _ => (),
                }
                let background = rules
                    .as_ref()
                    .ok()
                    .and_then(|rules| rules.as_ref())
                    .and_then(|rules| rules.workers.background_placement.as_deref());
                if let Ok(named) =
                    crate::worker_placement::named_rules(&project, overlay.as_ref(), background)
                    && !named.destinations.is_empty()
                {
                    list["named_placements"] = json!(named.destinations);
                    if let Some(background) = named.background {
                        list["background_placement"] = json!(background);
                    }
                }
                if let Ok(Some(rules)) = &rules {
                    list["project_rules"] = rules.report();
                }
                list
            })
            .map_err(|e| e.to_string());
            let _ = tx.send(Message::HostsListed(project, result));
        });
        Ok(())
    }
    pub(super) fn hosts_listed(
        &mut self,
        project: PathBuf,
        result: Result<Value, String>,
    ) -> io::Result<()> {
        for query in self.host_queries.remove(&project).unwrap_or_default() {
            match query {
                HostQuery::List(reply, agent) => {
                    let mut result = result.clone();
                    if agent && let Ok(list) = &mut result {
                        self.agent_view(&project, list);
                    }
                    self.answer(reply, result)?
                }
                HostQuery::Place {
                    caller,
                    mut start,
                    selector,
                    prefer_parent,
                    level,
                    reply,
                } => {
                    let needs = start.needs.take().unwrap_or_default();
                    let selected = result.as_ref().map_err(Clone::clone).and_then(|v| {
                        ox_host_web::inventory::choose(
                            v,
                            &selector,
                            &needs,
                            &start,
                            level,
                            prefer_parent,
                        )
                    });
                    match selected {
                        Ok(id) => self.launch_on(caller, *start, id, reply)?,
                        Err(e) => self.answer(reply, Err(e))?,
                    }
                }
            }
        }
        Ok(())
    }
}
