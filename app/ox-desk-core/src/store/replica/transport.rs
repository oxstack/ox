//! Wire pump for an already negotiated host subscription on desktop or mobile.
use crate::{
    actions::Action,
    host_protocol::{Client, Cursor, Scope, read_frame, read_local_frame, write_frame},
    links::LinkEvent,
    store::{Profile, Store},
};
use std::{
    io::{self, BufReader, BufWriter},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

pub struct ReplicaTransport {
    pub request_prefix: String,
    /// The replica connects directly to the same-user host socket.
    pub local: bool,
    pub native_commands: bool,
    pub worker_placement: bool,
    pub git_diff_scopes: bool,
    pub pr_watch: bool,
    pub project_actions: bool,
    pub transcript_search: bool,
    pub quota_resume: bool,
    pub execution_planner: bool,
    pub memory_freshness: bool,
    pub portable_task: bool,
    /// The caller subscribed with this cursor (`Store::resume_point`), to a host that
    /// negotiated `SUBSCRIBE_RESUME_VERSION`. `Store::recover_from` continues the closed replica.
    pub after: Option<Cursor>,
    /// The subscription's `terminal` flag, repeated if the replica asks for a snapshot.
    pub terminal: bool,
}

impl ReplicaTransport {
    pub fn attach(
        self,
        scope: Scope,
        mut input: BufReader<UnixStream>,
        socket: UnixStream,
        receive: impl Fn(LinkEvent) + Send + Sync + 'static,
    ) -> io::Result<Store> {
        let (tx, rx) = mpsc::sync_channel::<Client>(256);
        let receive = Arc::new(receive);
        let report = receive.clone();
        thread::Builder::new()
            .name("ox-host-write".into())
            .spawn(move || {
                let mut out = BufWriter::new(socket);
                for frame in rx {
                    if let Err(error) = write_frame(&mut out, &frame) {
                        report(closed(error));
                        break;
                    }
                }
                let _ = out.get_ref().shutdown(Shutdown::Both);
            })?;
        thread::Builder::new()
            .name("ox-host-read".into())
            .spawn(move || {
                let read = if self.local {
                    read_local_frame
                } else {
                    read_frame
                };
                loop {
                    match read(&mut input) {
                        Ok(frame) => receive(LinkEvent::Host(Box::new(frame))),
                        Err(error) => {
                            receive(closed(error));
                            break;
                        }
                    }
                }
            })?;
        let serial = AtomicU64::new(0);
        let resubscribe = {
            let (tx, scope, terminal) = (tx.clone(), scope.clone(), self.terminal);
            move || {
                tx.try_send(Client::Subscribe {
                    scope: Some(scope.clone()),
                    after: None,
                    terminal,
                })
                .map_err(|error| io::Error::other(error.to_string()))
            }
        };
        let after = self.after.clone();
        let outbox_tx = tx.clone();
        let outbox_scope = scope.clone();
        let secret_tx = tx.clone();
        let secret_scope = scope.clone();
        let secret_prefix = self.request_prefix.clone();
        let secret_serial = AtomicU64::new(0);
        let mut store = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: String::new(),
            },
            move |action, approval| {
                let action = match action {
                    Action::PaletteCommand(owner, text) if self.native_commands => {
                        Action::NativeCommand(owner, text)
                    }
                    Action::StartWorker(mut start)
                        if !self.worker_placement
                            && start.host.as_deref() == Some("parent")
                            && start.needs.is_none() =>
                    {
                        start.host = None;
                        Action::StartWorker(start)
                    }
                    action => action,
                };
                let id = format!(
                    "{}-{}",
                    self.request_prefix,
                    serial.fetch_add(1, Ordering::Relaxed)
                );
                tx.try_send(Client::Act {
                    id: id.clone(),
                    scope: scope.clone(),
                    action,
                    approval,
                })
                .map_err(|error| io::Error::other(error.to_string()))?;
                Ok(id)
            },
        );
        store.remote_mut().outbox_writer = Some(Box::new(move |id, action| {
            outbox_tx
                .try_send(Client::Act {
                    id,
                    scope: outbox_scope.clone(),
                    action,
                    approval: None,
                })
                .map_err(|e| io::Error::other(e.to_string()))
        }));
        store.remote_mut().secret_writer = Some(Box::new(move |request, approval, secret| {
            let id = format!(
                "{secret_prefix}-secret-{}",
                secret_serial.fetch_add(1, Ordering::Relaxed)
            );
            let frame = match secret {
                Some(secret) => Client::SubmitSecret {
                    id: id.clone(),
                    scope: secret_scope.clone(),
                    request,
                    approval,
                    secret,
                },
                None => Client::DeclineSecret {
                    id: id.clone(),
                    scope: secret_scope.clone(),
                    request,
                    approval,
                },
            };
            secret_tx
                .try_send(frame)
                .map_err(|e| io::Error::other(e.to_string()))?;
            Ok(id)
        }));
        store.set_git_diff_scopes(self.git_diff_scopes);
        store.set_wave2_capabilities(
            self.pr_watch,
            self.project_actions,
            self.transcript_search,
            self.quota_resume,
        );
        store.set_wave4_capabilities(
            self.execution_planner,
            self.memory_freshness,
            self.portable_task,
        );
        store.set_resume(after, Box::new(resubscribe));
        Ok(store)
    }
}

fn closed(error: io::Error) -> LinkEvent {
    LinkEvent::Closed {
        reason: error.to_string(),
        stderr_tail: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{host_protocol::Server, runtime::Route};
    use std::{io::BufRead as _, time::Duration};

    #[test]
    fn an_attached_replica_streams_frames_and_writes_scoped_actions() {
        let (client, host) = UnixStream::pair().unwrap();
        host.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut host_reader = BufReader::new(host.try_clone().unwrap());
        let input = BufReader::new(client.try_clone().unwrap());
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let (frames, receive) = mpsc::channel();
        let mut store = ReplicaTransport {
            request_prefix: "test-mobile".into(),
            local: false,
            native_commands: true,
            worker_placement: true,
            git_diff_scopes: true,
            pr_watch: true,
            project_actions: true,
            transcript_search: true,
            quota_resume: true,
            execution_planner: true,
            memory_freshness: true,
            portable_task: true,
            after: None,
            terminal: false,
        }
        .attach(scope.clone(), input, client, move |frame| {
            let _ = frames.send(frame);
        })
        .unwrap();

        use std::io::Write as _;
        let mut host = host;
        serde_json::to_writer(
            &mut host,
            &Server::Ack {
                id: "initial".into(),
            },
        )
        .unwrap();
        host.write_all(b"\n").unwrap();
        assert!(matches!(
            receive.recv_timeout(Duration::from_secs(2)).unwrap(),
            LinkEvent::Host(frame) if matches!(*frame, Server::Ack { ref id } if id == "initial")
        ));

        store.dispatch(Action::Stop("thread".into())).unwrap();
        let mut line = String::new();
        host_reader.read_line(&mut line).unwrap();
        let action: Client = serde_json::from_str(&line).unwrap();
        match action {
            Client::Act {
                id,
                scope: sent,
                action: Action::Stop(thread),
                approval: None,
            } => {
                assert_eq!(sent, scope);
                assert_eq!(thread, "thread");
                assert_eq!(id, "test-mobile-0");
            }
            other => panic!("Unexpected action: {other:?}"),
        }
        drop(store);
        line.clear();
        assert_eq!(host_reader.read_line(&mut line).unwrap(), 0);
    }
}
