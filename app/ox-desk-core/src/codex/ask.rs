//! Decode Codex approval requests and preserve exact offered decisions.
use super::{frame::RequestId, names::ServerMethod};
pub use crate::asks::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

impl Decision {
    fn command(value: &Value) -> Self {
        let mut choice = Self::new(
            match value.as_str() {
                Some("accept") => "Allow once",
                Some("acceptForSession") => "Allow for this session",
                Some("decline") => "Decline",
                Some("cancel") => "Cancel turn",
                Some(other) => other,
                None => "Apply rule",
            },
            json!({"decision":value}),
        );
        if value.is_object() {
            if let Some(args) = value
                .pointer("/acceptWithExecpolicyAmendment/execpolicy_amendment")
                .and_then(Value::as_array)
            {
                choice.label = "Always allow this prefix".into();
                choice.detail = Some(
                    args.iter()
                        .map(Value::to_string)
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            } else if let Some(rule) =
                value.pointer("/applyNetworkPolicyAmendment/network_policy_amendment")
                && let (Some(action), Some(host)) = (rule["action"].as_str(), rule["host"].as_str())
                && matches!(action, "allow" | "deny")
            {
                choice.label = if action == "allow" {
                    "Always allow this host"
                } else {
                    "Always deny this host"
                }
                .into();
                choice.detail = Some(host.to_owned());
            } else {
                choice.detail = Some(value.to_string());
            }
        }
        choice
    }
}

impl Ask {
    pub(super) fn decode(id: RequestId, method: ServerMethod, p: Value) -> Self {
        let string = |key: &str| p[key].as_str().map(str::to_owned);
        let mut lines = Vec::new();
        for key in [
            "message",
            "command",
            "cwd",
            "reason",
            "grantRoot",
            "networkApprovalContext",
            "additionalPermissions",
            "permissions",
        ] {
            if let Some(v) = p.get(key).filter(|v| !v.is_null()) {
                lines.push(format!(
                    "{key} · {}",
                    v.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| v.to_string())
                ));
            }
        }
        if let Some(v) = p["_meta"].get("tool_params") {
            lines.push(v.to_string());
        }
        let (decisions, lock_screen) = match method {
            ServerMethod::Command | ServerMethod::Files => {
                let fallback = [json!("accept"), json!("decline"), json!("cancel")];
                let offered = match p.get("availableDecisions") {
                    None | Some(Value::Null) => &fallback[..],
                    Some(Value::Array(values)) => values.as_slice(),
                    Some(_) => &[],
                };
                (
                    offered.iter().map(Decision::command).collect::<Vec<_>>(),
                    stock_pair(offered),
                )
            }
            ServerMethod::Permissions if p["permissions"].is_object() => (
                vec![
                    Decision::new(
                        "Allow for this turn",
                        json!({"permissions":p["permissions"],"scope":"turn"}),
                    ),
                    Decision::new("Decline", json!({"permissions":{},"scope":"turn"})),
                ],
                None,
            ),
            ServerMethod::Elicit
                if p["mode"] == "form"
                    && p["_meta"]["codex_approval_kind"] == "mcp_tool_call"
                    && p["requestedSchema"]["properties"]
                        .as_object()
                        .is_some_and(|fields| fields.is_empty()) =>
            {
                (
                    vec![
                        Decision::new("Allow tool call", json!({"action":"accept","content":{}})),
                        Decision::new("Decline", json!({"action":"decline","content":null})),
                    ],
                    None,
                )
            }
            _ => (vec![], None),
        };
        let mut questions = Vec::new();
        if method == ServerMethod::Question
            && let Ok(parsed) = Vec::<Question>::deserialize(&p["questions"])
        {
            let mut ids = HashSet::new();
            if parsed.iter().all(|q| !q.id.is_empty() && ids.insert(&q.id)) {
                questions = parsed;
            }
        }
        let lock_screen =
            lock_screen.and_then(|pair| pair.validate(decisions.len(), questions.len()));
        let command = (method == ServerMethod::Command)
            .then(|| {
                Some(CommandApproval {
                    command: string("command")?,
                    cwd: string("cwd").map(Into::into),
                    decline: decisions
                        .iter()
                        .position(|d| d.answer.0 == json!({"decision":"decline"}))?,
                })
            })
            .flatten();
        Self {
            reply_as_message: false,
            command,
            id,
            thread: string("threadId"),
            turn: string("turnId"),
            item: string("itemId"),
            title: match method {
                ServerMethod::Command => "Run command",
                ServerMethod::Files => "Apply file changes",
                ServerMethod::Permissions => "Grant permissions",
                ServerMethod::Question => "Codex has a question",
                ServerMethod::Elicit => "Allow tool call",
            }
            .into(),
            detail: lines.join("\n"),
            questions,
            decisions,
            lock_screen,
        }
    }
}

/// The exact stock two-decision form: one literal `"accept"` and one literal
/// `"decline"`, in either order, and nothing else. Labels never participate.
fn stock_pair(offered: &[Value]) -> Option<LockScreenDecisions> {
    if offered.len() != 2 {
        return None;
    }
    let at = |decision: &str| {
        offered
            .iter()
            .position(|value| value.as_str() == Some(decision))
    };
    Some(LockScreenDecisions {
        allow_once: at("accept")?,
        deny: at("decline")?,
    })
}

#[cfg(test)]
mod decision_tests {
    use super::*;
    #[test]
    fn only_stock_command_requests_with_an_explicit_decline_can_be_handed_off() {
        let mut params = json!({"command":"sudo -u nobody id","cwd":"/project/sub","availableDecisions":["cancel","accept","decline"]});
        let id = RequestId::Number(42);
        let command = Ask::decode(id.clone(), ServerMethod::Command, params.clone())
            .command
            .unwrap();
        assert_eq!(command.command, "sudo -u nobody id");
        assert_eq!(
            command.cwd.as_deref(),
            Some(std::path::Path::new("/project/sub"))
        );
        assert_eq!(command.decline, 2);
        assert!(
            Ask::decode(id.clone(), ServerMethod::Files, params.clone())
                .command
                .is_none()
        );
        params["availableDecisions"] = json!(["accept", "cancel"]);
        assert!(
            Ask::decode(id, ServerMethod::Command, params)
                .command
                .is_none()
        );
    }
    #[test]
    fn persistent_rules_display_the_scope_and_return_the_offered_decision() {
        let prefix = json!({"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["cargo","test","arg with space"]}});
        let host = json!({"applyNetworkPolicyAmendment":{"network_policy_amendment":{"action":"deny","host":"test.invalid"}}});
        for (raw, label, scope) in [
            (
                prefix,
                "Always allow this prefix",
                r#""cargo" "test" "arg with space""#,
            ),
            (host, "Always deny this host", "test.invalid"),
        ] {
            let decision = Decision::command(&raw);
            assert_eq!(decision.label, label);
            assert_eq!(decision.detail.as_deref(), Some(scope));
            assert_eq!(decision.answer.0, json!({"decision":raw}));
        }
    }

    #[test]
    fn only_the_exact_literal_accept_and_decline_pair_gets_a_lock_screen_metadata() {
        let decode = |method, offered: Value| {
            Ask::decode(
                RequestId::Number(1),
                method,
                json!({"command":"id","cwd":"/project","availableDecisions":offered}),
            )
        };
        let pair = |ask: &Ask| ask.lock_screen().map(|p| (p.allow_once, p.deny));

        for (offered, indices) in [
            (json!(["accept", "decline"]), (0, 1)),
            (json!(["decline", "accept"]), (1, 0)),
        ] {
            let ask = decode(ServerMethod::Command, offered);
            assert_eq!(pair(&ask), Some(indices));
            assert_eq!(
                ask.decisions()[indices.0].answer.0,
                json!({"decision":"accept"})
            );
            assert_eq!(
                ask.decisions()[indices.1].answer.0,
                json!({"decision":"decline"})
            );
        }
        for offered in [
            // The stock fallback adds cancel, so it is not the two-decision form.
            json!(null),
            json!(["cancel", "accept", "decline"]),
            json!(["accept", "acceptForSession", "decline"]),
            json!(["accept", "decline", "cancel"]),
            json!(["accept"]),
            json!(["accept", "decline", {"decision":"accept"}]),
            json!([{"decision":"accept"}, "decline"]),
            json!(["accept", "decline", {"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["cargo"]}}]),
            json!("accept"),
        ] {
            assert!(
                pair(&decode(ServerMethod::Command, offered.clone())).is_none(),
                "offered {offered}"
            );
        }
        let missing = Ask::decode(
            RequestId::Number(1),
            ServerMethod::Command,
            json!({"command":"id","cwd":"/project"}),
        );
        assert_eq!(
            pair(&missing),
            None,
            "missing metadata keeps the cancel default"
        );
        let files = decode(ServerMethod::Files, json!(["accept", "decline"]));
        assert_eq!(pair(&files), Some((0, 1)));

        for (method, params) in [
            (
                ServerMethod::Permissions,
                json!({"permissions":{"read":["/tmp"]}}),
            ),
            (
                ServerMethod::Elicit,
                json!({"mode":"form","_meta":{"codex_approval_kind":"mcp_tool_call"},"requestedSchema":{"properties":{}}}),
            ),
            (
                ServerMethod::Question,
                json!({"questions":[{"id":"q","question":"Which file?","header":"File"}]}),
            ),
        ] {
            let ask = Ask::decode(RequestId::Number(2), method, params);
            assert!(
                pair(&ask).is_none(),
                "{method:?} never gets a lock-screen pair"
            );
        }
    }
}
