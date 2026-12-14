//! The lease thread coordinates two engines. Neither actor waits on the other.
use super::*;
use crate::{
    control::peer_pid,
    rolling::Pool,
    worker_notices::{Address, SessionMessage},
};
use ox_desk_core::origin::ParentCall;
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

const REGISTRATION: &str = "session-peer-v1.json";
const UNCERTAIN: &str =
    "The other release may have accepted the message. Check the recipient before sending again.";

#[derive(Clone)]
pub(crate) enum Peers {
    Primary(Arc<Pool>, PathBuf),
    Secondary(Peer),
}

#[derive(Clone)]
pub(crate) struct Peer {
    lease: PathBuf,
    pid: libc::pid_t,
}

#[derive(Serialize, Deserialize)]
struct Registration {
    primary: PathBuf,
    secondary: PathBuf,
    socket: PathBuf,
    pid: libc::pid_t,
}

impl Peers {
    pub(crate) fn open(
        lease: &Path,
        pool: Option<Arc<Pool>>,
        host: Option<&Path>,
        socket: &Path,
    ) -> Option<Self> {
        if let Some(pool) = pool {
            return Some(Self::Primary(pool, lease.to_owned()));
        }
        // An older supervisor doesn't advertise the private protocol. An old
        // secondary doesn't register. Either can still handle local calls.
        let primary = PathBuf::from(std::env::var_os("OX_SESSION_PEER_V1")?);
        let pid = std::env::var("OX_SESSION_SUPERVISOR_PID")
            .ok()?
            .parse()
            .ok()?;
        if primary.as_os_str().is_empty() || pid <= 1 || pid != unsafe { libc::getppid() } {
            return None;
        }
        let record = Registration {
            primary: primary.clone(),
            secondary: lease.to_owned(),
            socket: socket.to_owned(),
            pid: std::process::id() as _,
        };
        let host = host?;
        let file = tempfile::NamedTempFile::new_in(host).ok()?;
        serde_json::to_writer(file.as_file(), &record).ok()?;
        file.persist(host.join(REGISTRATION)).ok()?;
        Some(Self::Secondary(Peer {
            lease: primary,
            pid,
        }))
    }

    pub(super) fn other(&self) -> Option<Peer> {
        match self {
            Self::Secondary(peer) => (unsafe { libc::getppid() } == peer.pid).then(|| peer.clone()),
            Self::Primary(pool, lease) => {
                let (state, socket) = pool.session_peer()?;
                let record: Registration =
                    serde_json::from_reader(fs::File::open(state.join(REGISTRATION)).ok()?).ok()?;
                if record.primary != *lease || record.socket != socket {
                    return None;
                }
                // Registration is discovery only. Check the process actually
                // serving the selected slot, even after a crash or rollback.
                let current = UnixStream::connect(socket).ok()?;
                same_user(&current).ok()?;
                (peer_pid(&current).ok()? == record.pid).then_some(Peer {
                    lease: record.secondary,
                    pid: record.pid,
                })
            }
        }
    }
}

pub(crate) enum Action {
    Inspect(Caller),
    Confirm(Caller, Address, Option<(String, String)>),
    Remote(Operation),
    Record(SessionMessage),
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Operation {
    List,
    Receipt(Uuid),
    Deliver {
        from: Address,
        thread: String,
        text: String,
        transfer: Uuid,
    },
}

pub(super) fn ask(tx: &SyncSender<Message>, action: Action) -> Result<Value, String> {
    let sending = matches!(action, Action::Remote(Operation::Deliver { .. }));
    let (done, result) = mpsc::sync_channel(1);
    tx.send(Message::SessionPeer(
        Box::new(action),
        Replier::Channel(done),
    ))
    .map_err(|e| e.to_string())?;
    result.recv_timeout(Duration::from_secs(10)).map_err(|_| {
        if sending {
            UNCERTAIN
        } else {
            "The session host did not answer in time."
        }
        .to_owned()
    })?
}

impl Peer {
    pub(super) fn verify(&self, socket: &UnixStream) -> io::Result<()> {
        if peer_pid(socket)? != self.pid {
            return Err(io::Error::other("The other session engine changed"));
        }
        Ok(())
    }

    fn exchange(&self, operation: Operation) -> Result<Value, String> {
        let mut socket = UnixStream::connect(&self.lease).map_err(|e| e.to_string())?;
        same_user(&socket)
            .and_then(|()| self.verify(&socket))
            .map_err(|e| e.to_string())?;
        let wait = Some(Duration::from_secs(10));
        socket
            .set_write_timeout(wait)
            .and_then(|()| socket.set_read_timeout(wait))
            .map_err(|e| e.to_string())?;
        let sending = matches!(operation, Operation::Deliver { .. });
        let bytes = serde_json::to_vec(&json!({"type":"session_peer_v1", "operation":operation}))
            .map_err(|e| e.to_string())?;
        let mut reply: Value = socket
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .and_then(|()| socket.write_all(&bytes))
            .and_then(|()| frame(&mut socket, 16 * 1024 * 1024))
            .map_err(|e| {
                if sending {
                    UNCERTAIN.to_owned()
                } else {
                    e.to_string()
                }
            })?;
        if let Some(error) = reply["error"].as_str() {
            return Err(error.to_owned());
        }
        Ok(reply["result"].take())
    }

    pub(super) fn route(
        &self,
        tx: &SyncSender<Message>,
        caller: Caller,
        call: ParentCall,
    ) -> Result<Value, String> {
        let local = ask(tx, Action::Inspect(caller.clone()))?;
        let from: Address =
            serde_json::from_value(local["sender"].clone()).map_err(|e| e.to_string())?;
        let remote = self.exchange(Operation::List)?;
        let ours = local["sessions"].as_array().ok_or("Missing session list")?;
        let theirs = remote["sessions"]
            .as_array()
            .ok_or("Missing peer session list")?;
        let ParentCall::MessageSession { thread, text } = call else {
            let mut sessions = ours.iter().chain(theirs).collect::<Vec<_>>();
            sessions.sort_by_key(|s| s["thread"].as_str());
            return Ok(json!({"sessions":sessions}));
        };
        let (remote, thread) = resolve(&thread, &from.1, ours, theirs)?;
        if !remote {
            return ask(tx, Action::Confirm(caller, from, Some((thread, text))));
        }
        ask(tx, Action::Confirm(caller, from.clone(), None))?;
        let transfer = Uuid::new_v4();
        let delivery = self.exchange(Operation::Deliver {
            from,
            thread: thread.clone(),
            text,
            transfer,
        });
        // A broken acknowledgement may follow a durable enqueue. Query its
        // receipt by the same identity without sending a second turn.
        let receipt = match delivery {
            Err(e) if e == UNCERTAIN => {
                self.exchange(Operation::Receipt(transfer)).map_err(|_| e)?
            }
            result => result?,
        };
        let message: SessionMessage = serde_json::from_value(receipt).map_err(|_| UNCERTAIN)?;
        let id = message.id;
        ask(tx, Action::Record(message)).map_err(|e| {
            format!("Message {id} was accepted. Could not save the outgoing copy: {e}")
        })?;
        Ok(json!({"thread":thread,"message_id":id,"accepted":true}))
    }
}

fn resolve(
    prefix: &str,
    sender: &str,
    ours: &[Value],
    theirs: &[Value],
) -> Result<(bool, String), String> {
    if prefix.is_empty() || prefix.len() > 256 {
        return Err("Provide a thread ID or a unique prefix.".into());
    }
    let mut matches = std::iter::once((false, sender))
        .chain(
            [(false, ours), (true, theirs)]
                .into_iter()
                .flat_map(|(remote, rows)| {
                    rows.iter()
                        .filter_map(move |s| Some((remote, s["thread"].as_str()?)))
                }),
        )
        .filter(|(_, id)| id.starts_with(prefix))
        .collect::<Vec<_>>();
    if matches.iter().any(|(_, id)| *id == prefix) {
        matches.retain(|(_, id)| *id == prefix);
    }
    match matches.as_slice() {
        [] => Err(format!("No live session matches {prefix:?}.")),
        [(_, id)] if *id == sender => Err("Choose another live session.".into()),
        [(remote, id)] => Ok((*remote, id.to_string())),
        _ => Err(format!("{prefix:?} is ambiguous. Use a longer thread ID.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prefixes_resolve_across_engines_and_exact_ids_win() {
        let ours = [json!({"thread":"abc-10"})];
        let theirs = [json!({"thread":"abc-1"}), json!({"thread":"xyz"})];
        let find = |p| resolve(p, "self", &ours, &theirs);
        assert!(find("abc").unwrap_err().contains("ambiguous"));
        assert_eq!(find("abc-1").unwrap(), (true, "abc-1".into()));
        assert_eq!(find("abc-10").unwrap(), (false, "abc-10".into()));
        assert_eq!(find("xy").unwrap(), (true, "xyz".into()));
        assert!(find("sel").unwrap_err().contains("another"));
        assert!(find("missing").is_err());
    }
}
