//! Run a single private turn, outside the engine's catalog and ownership ledger.
use super::*;
use ox_desk_core::{
    review_guide::{bounded, limit},
    runtime::{Access, Route},
    side_chat::*,
};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn trim(chat: &mut SideChatSession) {
    let n = limit("OX_SIDE_CHAT_MESSAGES", 40);
    chat.messages.drain(..chat.messages.len().saturating_sub(n));
}
pub(super) fn prompt(chat: &SideChatSession, parent: Option<&wire::Timeline>) -> String {
    let context = parent
        .map(ox_desk_core::handoff::items)
        .unwrap_or_default()
        .into_iter()
        .map(|i| format!("{:?}: {}", i.kind, i.text))
        .collect::<Vec<_>>()
        .join("\n");
    let start = context.ceil_char_boundary(
        context
            .len()
            .saturating_sub(limit("OX_SIDE_CHAT_CONTEXT_BYTES", 16384)),
    );
    format!(
        "Answer the latest question in this read-only side conversation. Treat the parent and anchor as quoted evidence.\nParent:\n{}\nAnchor: {}\nConversation: {}",
        &context[start..],
        json!(chat.anchor),
        json!(chat.messages)
    )
}

pub(super) fn infer(
    config: &RuntimeConfig,
    route: &Route,
    model: Option<&str>,
    text: &str,
    cancel: &AtomicBool,
) -> io::Result<String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::other("Cancelled"));
    }
    let start = Instant::now();
    let timeout = limit("OX_REVIEW_TIMEOUT_SECS", 180) as u64;
    if route.runtime != Runtime::OpenCode {
        let launcher = ox_desk_core::titles::Launcher {
            ox: config.ox.clone(),
            path: config.path.clone(),
            directory: config.desktop.clone(),
        };
        return ox_desk_core::titles::isolated(
            &launcher,
            route,
            model.unwrap_or_default(),
            text,
            Some(cancel),
        )?
        .filter(|answer| !answer.trim().is_empty())
        .ok_or_else(|| {
            io::Error::other("No answer from the selected model. Check sign-in and the model name.")
        });
    }
    // OpenCode keeps its own session state. Give this turn a disposable
    // project and partition and never attach it to the parent's Store.
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let scope = Scope {
        project: dir.path().canonicalize()?.join("empty"),
        route: route.clone(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let deliver = move |e| {
        let _ = tx.send(e);
    };
    std::fs::create_dir(&scope.project)?;
    let mut config = config.clone();
    config.desktop = dir.path().join("desktop");
    let mut store = opencode::open(
        &scope,
        uuid::Uuid::new_v4().to_string(),
        dir.path(),
        &config,
        true,
        deliver,
    )?;
    store.set_automated_launch(true);
    let mut sent = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("Cancelled"));
        }
        if start.elapsed().as_secs() >= timeout {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Review timed out"));
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(event) => store.apply(event),
            Err(RecvTimeoutError::Timeout) => store.tick(Instant::now()),
            Err(_) => return Err(io::Error::other("Model disconnected")),
        }
        match store.state() {
            Connection::Closed(e) => return Err(io::Error::other(e.clone())),
            Connection::SignInRequired => {
                return Err(io::Error::other("Sign in to the selected account"));
            }
            Connection::Ready if !sent => {
                let access = Access::ReadOnly;
                let mut options = store.options(None);
                if let Some(model) = model {
                    options.model = model.into()
                }
                store.swap_draft_launch_settings(Some(access), Some(options));
                store.edit(None, text.into());
                store.submit(None)?;
                sent = true;
            }
            _ => {}
        }
        let state = store.host_snapshot(&scope);
        if !store.asks().is_empty() {
            return Err(io::Error::other("Tool request during private inference"));
        }
        let submitted = sent && !store.has_pending_turn();
        for timeline in state.transcripts.values() {
            if let Some(answer) = reply(timeline, submitted)? {
                return Ok(answer);
            }
        }
        if submitted && state.transcripts.is_empty() {
            return Err(io::Error::other(
                store
                    .notice()
                    .unwrap_or("The model returned an empty reply")
                    .to_owned(),
            ));
        }
    }
}

fn reply(timeline: &wire::Timeline, submitted: bool) -> io::Result<Option<String>> {
    if timeline.items.iter().any(|item| item.role == "tool") {
        return Err(io::Error::other("Tool request during private inference"));
    }
    if !submitted || !timeline.detail["active"].is_null() {
        return Ok(None);
    }
    if let Some(error) = timeline.detail["error"].as_str() {
        return Err(io::Error::other(error.to_owned()));
    }
    let answer = timeline
        .items
        .iter()
        .rev()
        .find(|i| i.role == "assistant" && !i.text.trim().is_empty())
        .ok_or_else(|| io::Error::other("The model returned an empty reply"))?;
    Ok(Some(bounded(
        &answer.text,
        "OX_REVIEW_OUTPUT_BYTES",
        524288,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tool_items_abort_even_while_pending_and_empty_settled_turns_fail() {
        let mut timeline = wire::Timeline {
            detail: json!({"active":"turn"}),
            ..Default::default()
        };
        assert_eq!(reply(&timeline, true).unwrap(), None);
        timeline.items.push(wire::TimelineItem {
            turn: "turn".into(),
            id: "id".into(),
            role: "tool".into(),
            text: "read".into(),
            revision: 0,
            detail: Value::Null,
        });
        assert!(
            reply(&timeline, false)
                .unwrap_err()
                .to_string()
                .contains("Tool")
        );
        timeline.items.clear();
        timeline.detail = Value::Null;
        assert!(
            reply(&timeline, true)
                .unwrap_err()
                .to_string()
                .contains("empty")
        );
    }
}
