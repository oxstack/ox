//! A ready move may point to one exact conversation on another paired host.

use ox_desk_core::{
    host_protocol::{Scope, ScopeState, Server},
    runtime::{Billing, Route},
    store::replica,
};
use ox_host_web::client::canonical_origin;
use serde_json::Value;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(crate) struct Receipt {
    pub operation: Uuid,
    pub host: Uuid,
    pub name: String,
    pub origin: String,
    pub thread: String,
    pub scope: Scope,
}

impl PartialEq for Receipt {
    fn eq(&self, other: &Self) -> bool {
        self.operation == other.operation
            && self.host == other.host
            && self.name == other.name
            && self.origin == other.origin
            && self.thread == other.thread
            && same_scope(&self.scope, &other.scope)
    }
}

impl Eq for Receipt {}

pub(crate) fn receipt(mark: &Value) -> Option<Receipt> {
    if mark["phase"] != "ready" {
        return None;
    }
    let operation = uuid(&mark["id"])?;
    let destination = &mark["destination"];
    let host = uuid(&destination["id"])?;
    let origin = destination["origin"].as_str()?;
    let canonical = canonical_origin(origin).filter(|canonical| canonical == origin)?;
    let name = destination["name"].as_str()?.trim();
    let receipt = &mark["receipt"];
    if name.is_empty()
        || uuid(&receipt["operation"])? != operation
        || uuid(&receipt["host"])? != host
    {
        return None;
    }
    let thread = receipt["thread"].as_str()?;
    let scope: Scope = serde_json::from_value(receipt["scope"].clone()).ok()?;
    if thread.trim().is_empty()
        || thread.len() > 256
        || thread.chars().any(char::is_control)
        || !scope.project.is_absolute()
        || !scope.route.runtime.supports_session_moves()
    {
        return None;
    }
    Some(Receipt {
        operation,
        host,
        name: name.to_owned(),
        origin: canonical,
        thread: thread.to_owned(),
        scope,
    })
}

fn uuid(value: &Value) -> Option<Uuid> {
    let id = Uuid::parse_str(value.as_str()?).ok()?;
    (!id.is_nil()).then_some(id)
}

impl Receipt {
    pub fn matches_host(&self, hello_id: Option<&str>) -> bool {
        hello_id.and_then(|id| Uuid::parse_str(id).ok()) == Some(self.host)
    }

    pub fn has_thread(&self, snapshot: &ScopeState) -> bool {
        has_exact_openable_thread(snapshot, &self.scope, &self.thread)
    }
}

/// The exact scope snapshot has one openable row for this conversation.
///
/// A row must match the thread id, route and project of the already proven
/// target. Its capability and replica metadata must describe a conversation a
/// phone can select, not a worker or a subagent row.
pub(crate) fn has_exact_openable_thread(
    snapshot: &ScopeState,
    scope: &Scope,
    thread: &str,
) -> bool {
    let archived = &snapshot.detail["archived"];
    if !archived.is_null()
        && archived.as_array().is_none_or(|ids| {
            ids.iter()
                .any(|id| id.as_str().is_none_or(|id| id == thread))
        })
    {
        return false;
    }
    let mut rows = snapshot.sessions.iter().filter(|row| row.id == thread);
    let Some(row) = rows.next() else {
        return false;
    };
    rows.next().is_none()
        && row
            .capabilities
            .iter()
            .any(|capability| capability == "open")
        && row.detail.get("route").is_none_or(|route| {
            serde_json::from_value::<Route>(route.clone()).is_ok_and(|route| route == scope.route)
        })
        && replica::row(row).is_some_and(|row| {
            row.id == thread
                && !row.worker
                && row.parent_thread_id.is_none()
                && row.cwd.as_os_str() == scope.project.as_os_str()
                && snapshot.detail["provider"].as_str() == Some(row.model_provider.as_str())
                && match &scope.route.billing {
                    Billing::Api(alias) => row.model.as_ref().is_none_or(|model| model == alias),
                    Billing::Subscription => true,
                }
        })
}

/// Accept a single snapshot for the exact project and route to be opened.
pub(crate) fn scope_snapshot<'a>(frame: &'a Server, scope: &Scope) -> Option<&'a ScopeState> {
    let Server::Snapshot { scopes, .. } = frame else {
        return None;
    };
    let [snapshot] = scopes.as_slice() else {
        return None;
    };
    same_scope(&snapshot.scope, scope).then_some(snapshot)
}

pub(crate) fn same_scope(left: &Scope, right: &Scope) -> bool {
    left.project.as_os_str() == right.project.as_os_str() && left.route == right.route
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::{Cursor, SessionView};
    use serde_json::json;

    const OPERATION: &str = "e72d61d6-da96-497c-8a72-fd0ed06f6bc4";
    const HOST: &str = "01cd3555-db83-454e-89a8-8eb412bc24fa";
    const ORIGIN: &str = "iroh://9999999999999999999999999999999999999999999999999999999999999999";

    fn mark() -> Value {
        json!({
            "phase": "ready",
            "id": OPERATION,
            "destination": {"id": HOST, "name": "Studio", "origin": ORIGIN},
            "receipt": {
                "operation": OPERATION, "host": HOST, "thread": "moved-thread",
                "scope": Scope {project: "/checkout".into(), route: Route::CODEX_SUBSCRIPTION},
            },
        })
    }

    #[test]
    fn only_a_matching_ready_receipt_names_a_canonical_paired_destination() {
        let ready = receipt(&mark()).unwrap();
        assert_eq!(ready.name, "Studio");
        assert_eq!(ready.origin, ORIGIN);
        assert!(ready.matches_host(Some(HOST)));
        assert!(!ready.matches_host(Some(OPERATION)));
        assert!(!ready.matches_host(None));
        let mut differently_spelled = mark();
        differently_spelled["receipt"]["scope"]["project"] = json!("/checkout/.");
        assert_ne!(Some(ready), receipt(&differently_spelled));

        for (field, value) in [
            ("/phase", json!("checking")),
            ("/id", json!(null)),
            ("/receipt/operation", json!(HOST)),
            ("/receipt/host", json!(OPERATION)),
            ("/destination/origin", json!(format!("{ORIGIN}/"))),
            ("/destination/origin", json!("https://other.example.net")),
            ("/destination/name", json!("")),
            ("/receipt/thread", json!("")),
            ("/receipt/thread", json!("line\nbreak")),
            ("/receipt/scope/project", json!("relative")),
            ("/receipt/scope/route", json!(null)),
        ] {
            let mut invalid = mark();
            *invalid.pointer_mut(field).unwrap() = value;
            assert!(receipt(&invalid).is_none(), "{field}");
        }
    }

    fn scope_state(receipt: &Receipt) -> ScopeState {
        ScopeState {
            scope: receipt.scope.clone(),
            connection: "ready".into(),
            capabilities: vec![],
            sessions: vec![SessionView {
                id: receipt.thread.clone(),
                title: "Destination copy".into(),
                parent: None,
                status: "idle".into(),
                updated_at: 0,
                capabilities: vec!["open".into()],
                detail: json!({"row": {
                    "id": receipt.thread, "cwd": receipt.scope.project,
                    "modelProvider": "openai", "model": null, "name": null, "preview": "",
                    "updatedAt": 0, "status": null, "parentThreadId": null,
                    "agentNickname": null,
                }}),
            }],
            asks: vec![],
            transcripts: Default::default(),
            detail: json!({"provider": "openai", "archived": []}),
            synced: Default::default(),
        }
    }

    fn frame(scopes: Vec<ScopeState>) -> Server {
        Server::Snapshot {
            cursor: Cursor {
                epoch: "test".into(),
                seq: 1,
            },
            scopes,
        }
    }

    #[test]
    fn the_verified_scope_snapshot_must_have_one_exact_openable_thread() {
        let receipt = receipt(&mark()).unwrap();
        let state = scope_state(&receipt);
        assert!(
            receipt
                .has_thread(scope_snapshot(&frame(vec![state.clone()]), &receipt.scope).unwrap())
        );
        assert!(
            scope_snapshot(&frame(vec![state.clone(), state.clone()]), &receipt.scope).is_none()
        );

        let mut wrong_scope = state.clone();
        wrong_scope.scope.project = "/checkout/.".into();
        assert!(scope_snapshot(&frame(vec![wrong_scope]), &receipt.scope).is_none());
        let mut wrong_route = state.clone();
        wrong_route.scope.route = Route::codex_api("provider/model".into());
        assert!(scope_snapshot(&frame(vec![wrong_route]), &receipt.scope).is_none());

        let mut wrong_id = state.clone();
        wrong_id.sessions[0].detail["row"]["id"] = json!("other-thread");
        assert!(!receipt.has_thread(&wrong_id));
        let mut archived = state.clone();
        archived.detail["archived"] = json!([receipt.thread]);
        assert!(!receipt.has_thread(&archived));
        let mut closed = state.clone();
        closed.sessions[0].capabilities.clear();
        assert!(!receipt.has_thread(&closed));
        let mut duplicate = state.clone();
        duplicate.sessions.push(state.sessions[0].clone());
        assert!(!receipt.has_thread(&duplicate));
        let mut wrong_row_route = state.clone();
        wrong_row_route.sessions[0].detail["route"] =
            json!(Route::codex_api("provider/model".into()));
        assert!(!receipt.has_thread(&wrong_row_route));
        let mut wrong_provider = state;
        wrong_provider.detail["provider"] = json!("another-provider");
        assert!(!receipt.has_thread(&wrong_provider));
    }

    #[test]
    fn accepts_published_codex_and_claude_move_rows() {
        use ox_desk_core::{
            runtime::Runtime,
            store::claude::{API_PROVIDER, SUBSCRIPTION_PROVIDER},
        };
        for (route, provider) in [
            (Route::CODEX_SUBSCRIPTION, "openai"),
            (Runtime::Claude.route(None), SUBSCRIPTION_PROVIDER),
            (
                Runtime::Claude.route(Some("provider/model".into())),
                API_PROVIDER,
            ),
        ] {
            let mut mark = mark();
            mark["receipt"]["scope"]["route"] = json!(route);
            let receipt = receipt(&mark).unwrap();
            let mut state = scope_state(&receipt);
            // The ownership-verified move projection carries a provider,
            // but null model and no per-thread route until the runtime opens it.
            state.detail["provider"] = json!(provider);
            state.sessions[0].detail["row"]["modelProvider"] = json!(provider);
            assert!(receipt.has_thread(&state));
        }
    }

    #[test]
    fn an_api_receipt_can_only_open_its_billing_alias() {
        let mut mark = mark();
        let route = Route::codex_api("provider/selected".into());
        mark["receipt"]["scope"]["route"] = json!(route);
        let receipt = receipt(&mark).unwrap();
        let mut state = scope_state(&receipt);
        assert!(receipt.has_thread(&state));
        state.sessions[0].detail["row"]["model"] = json!("provider/other");
        assert!(!receipt.has_thread(&state));
    }
}
