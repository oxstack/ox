//! The signed worker stamp crosses the live and recovered paired catalog unchanged.
use super::*;

const LEAD: &str = "shared-id";
const WORKER: &str = "worker-id";
const STALE_PARENT: &str = "stale-provider-parent";

#[test]
fn hosted_worker_lineage_survives_every_runtime_pair_across_checkouts() {
    let runtimes = || {
        Runtime::ALL
            .into_iter()
            .filter(|runtime| runtime.supports_workers())
    };
    let model =
        |runtime| (!Runtime::ACCOUNT_BACKED.contains(&runtime)).then(|| "fixture/local".to_owned());
    for parent_runtime in runtimes() {
        for worker_runtime in runtimes() {
            let root = tempfile::tempdir().unwrap();
            let parent = Scope {
                project: root.path().canonicalize().unwrap(),
                route: parent_runtime.route(model(parent_runtime)),
            };
            let child = Scope {
                project: parent.project.join("checkout"),
                route: worker_runtime.route(model(worker_runtime)),
            };
            std::fs::create_dir(&child.project).unwrap();
            let (tx, _rx) = std::sync::mpsc::sync_channel(64);
            let mut host = Engine::open(config(root.path()), root.path(), tx.clone()).unwrap();
            let access = |runtime| match runtime {
                Runtime::Codex | Runtime::OpenCode => "read_only",
                _ => "plan",
            };
            let lead = view(&parent, LEAD, "running", access(parent_runtime));
            host.running
                .insert(parent.clone(), matrix_store(&parent, vec![lead]));
            // The already-open lead has previously published its first catalog row.
            host.ledger
                .update(SavedScope::from_state(&host.running[&parent].state))
                .unwrap();
            let mut worker = view(&child, WORKER, "running", access(worker_runtime));
            record_stale_parent(&mut worker);
            let history = worker.clone();
            let decoy = view(&child, LEAD, "running", access(worker_runtime));
            host.running
                .insert(child.clone(), matrix_store(&child, vec![decoy, worker]));

            let request = WorkerStart {
                runtime: worker_runtime,
                model: model(worker_runtime),
                checkout: Some("checkout".into()),
                ..start(false)
            };
            let accepted = host.accept_launch(&thread(&parent, LEAD), request);
            let (scope, launch) = match accepted {
                Ok(Accepted::Launch(scope, launch)) => (scope, launch),
                Ok(Accepted::Ask(_)) => {
                    panic!("{parent_runtime:?} to {worker_runtime:?} asked for approval")
                }
                Err(err) => panic!("{parent_runtime:?} to {worker_runtime:?} failed: {err}"),
            };
            assert_eq!(scope, child);
            // The fixture stands in for the runtime's verified newly opened ID.
            // The worker registry, annotation, persistence and wire encoding are real.
            host.workers.stamp(&scope, WORKER, launch.origin);
            host.process(&parent, vec![], true).unwrap();
            host.process(&child, vec![], true).unwrap();
            assert_catalog(&mut host, &parent, &child);
            drop(host);

            let mut recovered = Engine::open(config(root.path()), root.path(), tx).unwrap();
            assert!(recovered.running.is_empty());
            assert_catalog(&mut recovered, &parent, &child);
            assert_discovered(&mut recovered, &parent, &child, history);
        }
    }
}

fn matrix_store(scope: &Scope, rows: Vec<wire::SessionView>) -> Live {
    if scope.route.runtime != Runtime::OpenCode {
        let ids: Vec<_> = rows.iter().map(|row| row.id.clone()).collect();
        let active: Vec<_> = ids.iter().map(String::as_str).collect();
        return live(scope, rows, &active, vec![]).0;
    }

    // OpenCode projects the host's native session snapshots directly.
    use ox_desk_core::store::opencode::Event;
    let mut store = Store::open_opencode(
        Profile {
            project: scope.project.clone(),
            route: scope.route.clone(),
            provider: "opencode".into(),
        },
        std::sync::mpsc::sync_channel(1).0,
    );
    store.apply(LinkEvent::OpenCode(Event::Ready(vec![])));
    for session in rows {
        store.apply(LinkEvent::OpenCode(Event::Snapshot {
            session: Box::new(session),
            transcript: Timeline {
                detail: json!({"active":"turn", "ready":true}),
                ..Default::default()
            },
            asks: vec![],
            sequence: None,
        }));
    }
    live_store(scope, store)
}

fn record_stale_parent(row: &mut wire::SessionView) {
    row.parent = Some(STALE_PARENT.into());
    row.detail["row"]["parentThreadId"] = json!(STALE_PARENT);
}

fn read_catalog(host: &mut Engine, scope: &Scope) -> Vec<ScopeState> {
    let packets = subscriber(host, 1, scope);
    host.request(1, Client::WatchCatalog).unwrap();
    let packet = packets.try_recv().expect("catalog snapshot");
    let Server::Snapshot { scopes, .. } = wire::read_frame(&mut packet.as_ref()).unwrap() else {
        panic!("expected a paired catalog snapshot");
    };
    scopes
}

fn assert_catalog(host: &mut Engine, parent: &Scope, child: &Scope) {
    let scopes = read_catalog(host, parent);
    let rows_for = |scope: &Scope| {
        &scopes
            .iter()
            .find(|state| &state.scope == scope)
            .unwrap_or_else(|| {
                panic!(
                    "missing catalog scope {scope:?}; recovered = {}",
                    host.running.is_empty()
                )
            })
            .sessions
    };
    assert!(rows_for(parent).iter().any(|row| row.id == LEAD));
    let children = rows_for(child);
    assert!(children.iter().any(|row| row.id == LEAD));
    let worker = children.iter().find(|row| row.id == WORKER).unwrap();
    assert_lineage(worker, parent, child);
}

fn assert_discovered(host: &mut Engine, parent: &Scope, child: &Scope, native: wire::SessionView) {
    let rows = discover(host, child, vec![native]);
    // Reopening must retain native session metadata even when the paired view
    // uses the OX worker's recorded parent from the other checkout.
    assert_eq!(
        host.discovered[&(child.clone(), WORKER.into())]
            .parent_thread_id
            .as_deref(),
        Some(STALE_PARENT)
    );
    assert_eq!(rows.len(), 1);
    assert_lineage(&rows[0], parent, child);
}

fn discover(
    host: &mut Engine,
    child: &Scope,
    mut rows: Vec<wire::SessionView>,
) -> Vec<wire::SessionView> {
    host.index_discovered(child, &mut rows);
    let frames = subscriber(host, 2, child);
    host.reply(
        2,
        Server::Discovered {
            id: "history".into(),
            scope: child.clone(),
            rows,
        },
    )
    .unwrap();
    let bytes = frames.try_recv().expect("paired activity history");
    let Server::Discovered { scope, rows, .. } = wire::read_frame(&mut bytes.as_ref()).unwrap()
    else {
        panic!("expected a paired history frame");
    };
    assert_eq!(&scope, child);
    rows
}

fn assert_lineage(worker: &wire::SessionView, parent: &Scope, child: &Scope) {
    let origin: Origin = serde_json::from_value(worker.detail["origin"].clone()).unwrap();
    assert_eq!(origin.relation, Relation::Worker);
    assert_eq!(origin.route, child.route);
    assert_eq!(origin.parent.scope.as_ref(), Some(parent));
    assert_eq!(origin.parent.runtime, Some(parent.route.runtime));
    assert_eq!(origin.parent.project, parent.project);
    assert_eq!(origin.parent.session.as_deref(), Some(LEAD));
    assert_eq!(
        worker.parent.as_deref(),
        Some(LEAD),
        "{:?} to {:?}",
        parent.route,
        child.route
    );
    assert_eq!(worker.detail["worker"], true);
}

#[test]
fn handoffs_linked_workers_and_unscoped_origins_discard_stale_local_parents_on_the_wire() {
    let root = tempfile::tempdir().unwrap();
    let (parent, child) = scopes(root.path());
    let (tx, _rx) = std::sync::mpsc::sync_channel(64);
    let mut host = Engine::open(config(root.path()), root.path(), tx.clone()).unwrap();
    let fixture_ids = ["handoff", "linked", "terminal", "native"];
    let sessions: Vec<_> = fixture_ids
        .iter()
        .map(|id| {
            let mut row = view(&child, id, "idle", "read_only");
            record_stale_parent(&mut row);
            row
        })
        .collect();
    host.running.insert(
        child.clone(),
        live(&child, sessions.clone(), &fixture_ids, vec![]).0,
    );

    let mut handoff = origin(workers_parent(&parent, LEAD), Ceiling::Read);
    handoff.relation = Relation::Handoff;
    let mut linked = origin(workers_parent(&parent, LEAD), Ceiling::Read);
    linked.job_id += 1;
    linked.linked = Some(Box::new(linked_parent(
        &parent,
        Ceiling::Read,
        Ceiling::Read,
    )));
    let mut terminal = origin(workers_parent(&parent, LEAD), Ceiling::Read);
    terminal.job_id += 2;
    terminal.parent.scope = None;
    for (id, stamp) in [
        ("handoff", handoff),
        ("linked", linked),
        ("terminal", terminal),
    ] {
        host.workers.stamp(&child, id, stamp);
    }
    host.process(&child, vec![], true).unwrap();

    let check = |host: &mut Engine| {
        let scopes = read_catalog(host, &child);
        let scope = scopes.into_iter().find(|s| s.scope == child).unwrap();
        // A restarted host's compact owned rows lack the raw runtime row. The
        // full native row arrives with discovery and is what a replica ingests.
        let hydrated = if host.running.is_empty() {
            discover(host, &child, sessions.clone())
        } else {
            scope.sessions.clone()
        };
        let (replica, _) = live(&child, hydrated, &[], vec![]);
        for id in fixture_ids {
            let row = scope.sessions.iter().find(|row| row.id == id).unwrap();
            let expected = (id == "native").then_some(STALE_PARENT);
            assert_eq!(row.parent.as_deref(), expected, "wire parent for {id}");
            let local = replica.store.catalog_row(id).unwrap();
            assert_eq!(
                local.parent_thread_id.as_deref(),
                expected,
                "replica parent for {id}"
            );
        }
    };
    check(&mut host);
    drop(host);
    let mut recovered = Engine::open(config(root.path()), root.path(), tx).unwrap();
    check(&mut recovered);
}
