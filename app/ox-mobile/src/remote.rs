use crate::{
    defined_projects, host_status::ConnectionOverview, invitation_open, linked_worker_open,
    move_open,
};
use flume::Receiver;
use ox_desk_core::{
    handoff::{HandoffStart, HandoffTransfer},
    host_protocol::{
        Change, Client, Cursor, ProcessView, Project, ProjectCheckout, ProjectEdit, ProjectQuery,
        Scope, ScopeState, Server, SessionView, VERSION, WorkspaceFile, read_frame, write_frame,
    },
    links::LinkEvent,
    live_catalog::{LiveCatalogEvent, decode_delta},
    runtime::Route,
    store::{Store, replica::ReplicaTransport},
};
use ox_host_web::{
    client::{self, Credential, Invitation, Operator, PairedClient},
    terminal_protocol::OpenTerminal,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    io::{self, BufReader},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{Arc, Condvar, LazyLock, Mutex},
    thread,
    time::{Duration, Instant},
};

use crate::read_link;
use crate::session_end::{self, Attempt, BulkAttempt, Target};
use crate::standby_link::{self, SubscribeFailure};

/// The saved host list type, re-exported so the screen does not reach into the
/// private credentials model.
pub(crate) use crate::credentials_store::PairedHost;

/// A saved credential that decoded but cannot be opened locally.
///
/// `identity` identifies the saved credential and is compared under the
/// storage lock and never displayed. `Display` names the kind of damage and
/// no credential value.
#[derive(Clone)]
pub(crate) struct DamagedPairing {
    pairing: String,
    identity: String,
    defect: client::LocalCorruption,
}

impl DamagedPairing {
    pub(crate) fn pairing(&self) -> &str {
        &self.pairing
    }
}

impl std::fmt::Debug for DamagedPairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DamagedPairing")
            .field("defect", &self.defect)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Display for DamagedPairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.defect {
            client::LocalCorruption::SigningKey => f.write_str(
                "The device key saved for this pairing is damaged. Remove the pairing and pair again.",
            ),
            client::LocalCorruption::Cookie => f.write_str(
                "The device session saved for this pairing is damaged. Remove the pairing and pair again.",
            ),
        }
    }
}

impl std::error::Error for DamagedPairing {}

pub(crate) fn cached_client() -> io::Result<Option<(String, String, PairedClient, String)>> {
    let credential = crate::credentials::load()?;
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    eprintln!("OX Mobile Keychain lookup succeeded");
    let Some((pairing, credential)) = credential else {
        return Ok(None);
    };
    // Vouch at the relay gate in the background once credentials are loaded.
    #[cfg(target_os = "ios")]
    crate::relay_vouch::wake(false);
    let identity = credential.identity();
    match paired_client(&credential) {
        Ok((origin, client)) => Ok(Some((pairing, origin, client, identity))),
        Err(error) => match credential.local_corruption() {
            Some(defect) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                DamagedPairing {
                    pairing,
                    identity,
                    defect,
                },
            )),
            None => Err(error),
        },
    }
}

fn paired_client(credential: &Credential) -> io::Result<(String, PairedClient)> {
    let origin = credential.origin();
    PairedClient::new(origin, credential).map(|client| {
        (
            origin.to_owned(),
            client.with_identity(crate::device_identity::local().1),
        )
    })
}

/// Every saved pairing with its canonical origin. This reads the phone's
/// storage only: listing hosts makes no request to a host.
pub(crate) fn hosts() -> io::Result<Vec<PairedHost>> {
    crate::credentials::hosts()
}

/// Remove a saved pairing made through Tailscale. It cannot reach its host,
/// so only this phone's copy and its drafts go.
pub(crate) fn remove_tailscale(pairing: &str) -> io::Result<()> {
    crate::credentials::remove_tailscale(pairing)?;
    let _ = crate::drafts::DraftStorage::clear_pairing(pairing);
    crate::launch_cache::clear_pairing(pairing);
    if let Ok(dir) = crate::storage::directory() {
        crate::handoff_history::prune_for_pairing(&dir, pairing);
    }
    Ok(())
}

/// Open one saved pairing by its local reference.
///
/// The client is built before the choice is recorded, so a saved credential
/// that cannot be opened leaves the previous active host in place. Only after
/// the client exists does the phone persist this pairing as its choice.
pub(crate) fn select(pairing: &str) -> io::Result<(String, PairedClient, String)> {
    let credential = crate::credentials::credential(pairing)?;
    let identity = credential.identity();
    let (origin, client) = paired_client(&credential)?;
    crate::credentials::activate(pairing)?;
    Ok((origin, client, identity))
}

#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
#[derive(Clone)]
pub(crate) struct ApprovalPairing {
    pub(crate) pairing: String,
    pub(crate) identity: String,
    pub(crate) origin: String,
    pub(crate) client: PairedClient,
    hint: crate::approval_routing::PairingHint,
}

#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
impl ApprovalPairing {
    /// Open the unique saved credential without changing the startup choice.
    pub(crate) fn open(hint: &crate::approval_routing::PairingHint) -> io::Result<Option<Self>> {
        let Some((pairing, identity)) = crate::credentials::approval_pairing(hint)? else {
            return Ok(None);
        };
        let credential = crate::credentials::credential(&pairing)?;
        if credential.identity() != identity || !Self::opted_in(&identity)? {
            return Ok(None);
        }
        let (origin, client) = paired_client(&credential)?;
        Ok(Some(Self {
            pairing,
            identity,
            origin,
            client,
            hint: hint.clone(),
        }))
    }

    fn opted_in(identity: &str) -> io::Result<bool> {
        #[cfg(target_os = "ios")]
        return crate::push::settings::Intent::enabled(identity);
        #[cfg(all(target_os = "android", feature = "android-fcm"))]
        return Ok(crate::android_alerts::Intent::load(identity)?.is_some_and(|intent| intent.on));
    }

    pub(crate) fn still_eligible(&self) -> bool {
        use crate::approval_routing::TapHint;
        matches!(Self::opted_in(&self.identity), Ok(true))
            && matches!(
                crate::credentials::accepts_approval_tap(
                    &self.pairing,
                    &self.identity,
                    &TapHint::Routed(self.hint.clone()),
                ),
                Ok(true)
            )
    }

    pub(crate) fn host_confirms(&self) -> io::Result<bool> {
        let status =
            client::runtime()?.block_on(crate::approval_routing::read_status(&self.client))?;
        Ok(crate::approval_routing::status_hint(&status).as_ref() == Some(&self.hint))
    }
}

/// Resolve an exact canonical destination locally. Reading it does not record a
/// different active host or contact either host.
pub(crate) fn move_pairing(origin: &str) -> io::Result<Option<MovePairing>> {
    hosts()?
        .into_iter()
        .find(|host| host.origin == origin)
        .map(|host| {
            let credential = crate::credentials::credential(&host.pairing)?;
            if credential.origin() != origin {
                return Err(moved_unavailable());
            }
            Ok(MovePairing {
                pairing: host.pairing,
                identity: credential.identity(),
            })
        })
        .transpose()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MovePairing {
    pub pairing: String,
    pub identity: String,
}

impl MovePairing {
    fn credential(&self, origin: &str) -> io::Result<Credential> {
        let credential = crate::credentials::credential(&self.pairing)?;
        if credential.origin() != origin || credential.identity() != self.identity {
            return Err(moved_unavailable());
        }
        Ok(credential)
    }

    pub fn still_saved(&self, origin: &str) -> bool {
        self.credential(origin).is_ok()
    }
}

pub(crate) fn moved_unavailable() -> io::Error {
    io::Error::other("Could not open the moved conversation on this paired host.")
}

/// Explicitly discard pairing data this build cannot read. Only the Pair
/// screen calls this, after a decode failure.
pub(crate) fn reset() -> io::Result<bool> {
    let removed = crate::credentials::reset()?;
    if removed && let Ok(dir) = crate::storage::directory() {
        crate::handoff_history::clear_all(&dir);
    }
    if removed {
        crate::launch_cache::clear_all();
    }
    Ok(removed)
}

/// Remove the exact active pairing whose local credential is damaged.
pub(crate) fn discard_damaged(damaged: DamagedPairing) -> io::Result<bool> {
    let removed = crate::credentials::discard_damaged(&damaged.pairing, &damaged.identity)?;
    if removed {
        let _ = crate::drafts::DraftStorage::clear_pairing(&damaged.pairing);
        crate::launch_cache::clear_pairing(&damaged.pairing);
        if let Ok(dir) = crate::storage::directory() {
            crate::handoff_history::prune_for_pairing(&dir, &damaged.pairing);
        }
        #[cfg(target_os = "ios")]
        let _ = crate::push::settings::clear_intent(&damaged.identity);
        #[cfg(all(target_os = "android", feature = "android-fcm"))]
        let _ = crate::android_alerts::Intent::clear(&damaged.identity);
    }
    Ok(removed)
}

pub(crate) struct Pairing {
    pub pairing: String,
    pub origin: String,
    pub client: PairedClient,
    pub identity: String,
    /// The scoped conversation named by the invitation fragment, if any.
    pub target: Option<String>,
}

pub(crate) fn pair(address: String, code: String) -> io::Result<Pairing> {
    let runtime = client::runtime()?;
    let (label, identity) = crate::device_identity::local();
    let (credential, target) = if code.trim().is_empty() && !address.contains('#') {
        (
            runtime.block_on(client::register_phone_window(&address, &label, &identity))?,
            None,
        )
    } else {
        let invitation = Invitation::parse(&address, &code)?;
        let target = invitation.target().map(str::to_owned);
        (
            runtime.block_on(client::register_phone(invitation, &label, &identity))?,
            target,
        )
    };
    let identity = credential.identity();
    let (origin, client) = paired_client(&credential)?;
    let pairing = match crate::credentials::save(&credential) {
        Ok(pairing) => pairing,
        Err(error) => {
            let _ = runtime.block_on(client.revoke_self());
            let _ = credential.discard_key();
            return Err(error);
        }
    };
    // Vouch for the new host at the relay gate in the background.
    #[cfg(target_os = "ios")]
    crate::relay_vouch::wake(true);
    Ok(Pairing {
        pairing,
        origin,
        client,
        identity,
        target,
    })
}

/// Remove this phone's saved pairing for one host. Other saved hosts stay in
/// the envelope. Returns the pairing that is active afterwards, or `None` when
/// no host remains, and a warning when the host could not be told to revoke
/// this device.
pub(crate) fn remove(
    client: PairedClient,
    pairing: String,
) -> io::Result<(Option<String>, Option<String>)> {
    let revoked = client::runtime().and_then(|runtime| runtime.block_on(client.revoke_self()));
    READ_LINKS.close(client.local_pairing_id());
    client.forget_next_nonces();
    let next = crate::credentials::remove(&pairing)?;
    crate::launch_cache::clear_pairing(&pairing);
    if let Ok(dir) = crate::storage::directory() {
        crate::handoff_history::prune_for_pairing(&dir, &pairing);
    }
    // Clear only this pairing's alert preference after durable removal.
    #[cfg(target_os = "ios")]
    let _ = crate::push::settings::clear_intent(client.local_pairing_id());
    #[cfg(all(target_os = "android", feature = "android-fcm"))]
    let _ = crate::android_alerts::Intent::clear(client.local_pairing_id());
    Ok((
        next,
        revoked.err().map(|_| {
            "Pairing removed from this phone. Remove the device on the host to revoke it there."
                .into()
        }),
    ))
}

/// Open a terminal for this paired host.
///
/// The host still authorizes the terminal, shows its explicit command review and
/// owns the PTY. Nothing starts until the returned [`Operator`] is asked to run.
pub(crate) fn operator(
    client: PairedClient,
    request: OpenTerminal,
    theme: ox_host_web::terminal_protocol::ClientTheme,
) -> io::Result<Operator> {
    client::runtime()?.block_on(client.operator_with_theme(request, Some(theme)))
}

#[derive(Clone, Default)]
pub(crate) struct Directory {
    pub projects: Vec<PathBuf>,
    pub checkouts: Vec<ProjectCheckout>,
    pub routes: Vec<Route>,
    /// The host's own signed name, when it sent one. The phone shows this
    /// instead of an address.
    pub host_name: Option<String>,
    /// What the host offers for defined projects, from its Hello.
    pub support: defined_projects::Support,
    pub routines: bool,
    pub routine_gates: bool,
    /// The projects defined on the host, once a project listing has been read
    /// from a host that stores them. `None` until then, and always on a host
    /// without `projects`, where the phone lists folders as before.
    pub defined: Option<Vec<Project>>,
    /// Why the host could not read its projects file, from the last listing.
    pub projects_error: Option<String>,
    /// The projects revision of the newest listing or edit reply this phone holds.
    pub projects_revision: Option<u64>,
    /// The host's default route for new threads, from the same listing or edit
    /// reply. Always `None` on a host without `NEW_THREAD_ROUTE`.
    pub new_thread_route: Option<Route>,
}

/// What the host says about its saved agent accounts and this device's
/// terminal grant.
pub(crate) struct SignInStatus {
    /// The host's saved Codex account, from the settings `ReadRows` snapshot.
    pub account: Option<String>,
    /// Whether the host has a saved Claude account.
    pub claude: bool,
    /// Whether Brave Search is enabled on this host, from the same `ReadRows` snapshot.
    pub web_search_enabled: Option<bool>,
    /// Why the snapshot could not be read, once the device facts were known.
    pub account_error: Option<String>,
    pub terminal: bool,
    /// This device's ID, as the host names it in `ox host devices`.
    pub device: Option<String>,
    /// What the Settings rows count, from the same two replies.
    pub facts: crate::settings_ui::HostFacts,
}

/// The saved agent accounts from one settings `ReadRows` snapshot.
pub(crate) struct Accounts {
    pub chatgpt: Option<String>,
    pub claude: bool,
    pub web_search_enabled: Option<bool>,
}

fn accounts(rows: &serde_json::Value) -> Accounts {
    Accounts {
        chatgpt: rows["chatgpt_account"].as_str().map(str::to_owned),
        claude: rows["claude_account"].as_bool().unwrap_or(false),
        web_search_enabled: crate::web_search::enabled_from_rows(rows),
    }
}

pub(crate) fn sign_in_status(client: PairedClient) -> io::Result<SignInStatus> {
    let runtime = client::runtime()?;
    runtime.block_on(async {
        let devices = client.settings(json!({"action":"devices"})).await?;
        let device = devices["self"].as_str().map(str::to_owned);
        let terminal = device.as_deref().is_some_and(|id| {
            devices["devices"].as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["id"].as_str() == Some(id) && row["terminal"].as_bool() == Some(true)
                })
            })
        });
        // The grant decides whether the sign-in can start, so an unreadable
        // account snapshot is reported without discarding it.
        let rows = client.settings(json!({"action":"read_rows"})).await;
        let facts = crate::settings_ui::HostFacts::read(&devices, rows.as_ref().ok());
        let (saved, account_error) = match rows {
            Ok(rows) => (accounts(&rows), None),
            Err(error) => (
                Accounts {
                    chatgpt: None,
                    claude: false,
                    web_search_enabled: None,
                },
                Some(error.to_string()),
            ),
        };
        Ok(SignInStatus {
            account: saved.chatgpt,
            claude: saved.claude,
            web_search_enabled: saved.web_search_enabled,
            account_error,
            terminal,
            device,
            facts,
        })
    })
}

pub(crate) fn saved_accounts(client: PairedClient) -> io::Result<Accounts> {
    let runtime = client::runtime()?;
    let rows = runtime.block_on(client.settings(json!({"action":"read_rows"})))?;
    Ok(accounts(&rows))
}

/// Read the host's starred model aliases from the shared settings snapshot so
/// the mobile route picker orders API favorites identically to OX Desktop.
pub(crate) fn favorite_models(client: PairedClient) -> io::Result<Vec<String>> {
    let runtime = client::runtime()?;
    let rows = runtime.block_on(client.settings(json!({"action":"read_rows"})))?;
    let snapshot: ox_desk_core::settings_protocol::model::Snapshot =
        serde_json::from_value(rows)
            .map_err(|_| io::Error::other("The host returned an unsupported settings response."))?;
    Ok(snapshot.favorites)
}

/// Start a provider sign-in, or attach to one again after the phone was away.
pub(crate) fn login(client: PairedClient, request: OpenTerminal) -> io::Result<Operator> {
    let runtime = client::runtime()?;
    runtime.block_on(client.keep_login(request))
}

/// End a sign-in on the connection it was opened with, before the host named it.
pub(crate) fn abandon_login(operator: &Operator) {
    if let Ok(runtime) = client::runtime() {
        runtime.block_on(operator.end());
    }
}

/// End a sign-in the host is keeping for this phone.
pub(crate) fn end_login(client: PairedClient, login: String) -> io::Result<()> {
    let runtime = client::runtime()?;
    runtime.block_on(client.close_terminal(login))
}

/// One page of the host's new-project picker, as `browse_folders` answers it.
#[derive(Debug, Deserialize)]
pub(crate) struct Folders {
    pub path: PathBuf,
    pub parent: Option<PathBuf>,
    pub folders: Vec<String>,
    pub more: bool,
}

/// Browse the host's folders through the same signed settings request the web
/// phone and desktop use.
pub(crate) fn folders(
    client: PairedClient,
    path: Option<PathBuf>,
    after: Option<String>,
) -> io::Result<Folders> {
    folders_with_hidden(client, path, after, false)
}

pub(crate) fn folders_with_hidden(
    client: PairedClient,
    path: Option<PathBuf>,
    after: Option<String>,
    show_hidden: bool,
) -> io::Result<Folders> {
    let request = if show_hidden {
        serde_json::json!({
            "action": "browse_folders",
            "path": path,
            "after": after,
            "show_hidden": true,
        })
    } else {
        serde_json::json!({
            "action": "browse_folders",
            "path": path,
            "after": after,
        })
    };
    let reply = client::runtime()?.block_on(client.settings(request))?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

pub(crate) fn create_folder(
    client: PairedClient,
    parent: PathBuf,
    name: String,
) -> io::Result<PathBuf> {
    let request = serde_json::json!({
        "action": "create_folder",
        "parent": parent,
        "name": name,
    });
    let reply = client::runtime()?.block_on(client.settings(request))?;
    reply["path"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("Host did not return the created folder path."))
}

pub(crate) fn directory(client: PairedClient) -> io::Result<Directory> {
    read(&client, true, |link| {
        let hello = &link.hello;
        // The host's name as its link's hello reports it, so a rename reaches the
        // host list.
        if let Some(name) = &hello.directory.host_name {
            let _ = crate::credentials::rename(client.local_pairing_id(), name);
        }
        if !hello.caps.iter().any(|cap| cap == "project_directory") {
            return Ok(hello.directory.clone());
        }
        let id = request_id("mobile-projects")?;
        let frame = Client::Discover {
            id: id.clone(),
            projects: Some(ProjectQuery::List),
        };
        link.request(&frame, &id, |frame| match frame {
            Server::DiscoveredEnd {
                directory, errors, ..
            } => Some(match directory {
                Some(directory) => Ok(Directory {
                    projects: directory
                        .checkouts
                        .iter()
                        .map(|entry| entry.path.clone())
                        .collect(),
                    checkouts: directory.checkouts,
                    routes: directory.routes,
                    host_name: hello.directory.host_name.clone(),
                    support: hello.directory.support,
                    routines: hello.directory.routines,
                    routine_gates: hello.directory.routine_gates,
                    defined: hello
                        .directory
                        .support
                        .projects
                        .then_some(directory.projects),
                    projects_error: directory.projects_error,
                    projects_revision: directory.projects_revision,
                    new_thread_route: directory
                        .new_thread_route
                        .filter(|_| hello.directory.support.new_thread_route),
                }),
                None if errors.is_empty() => Ok(hello.directory.clone()),
                None => Err(io::Error::other(errors.join("\n"))),
            }),
            Server::Error { message, .. } => Some(Err(io::Error::other(message))),
            _ => None,
        })
    })
}

/// A fresh request id for one reply-only request on its own link.
fn request_id(prefix: &str) -> io::Result<String> {
    Ok(format!(
        "{prefix}-{:016x}",
        getrandom::u64().map_err(io::Error::other)?
    ))
}

/// Change the projects defined on the host. Project definitions are host
/// configuration, so the edit travels as a settings request signed for its exact
/// text with this phone's device key, like the host's mode policy, and the host
/// applies it through its own `EditProject`. `revision` is the newest projects
/// revision this phone has seen; a refusal carries the host's sentence.
pub(crate) fn edit_project(
    client: PairedClient,
    edit: ProjectEdit,
    revision: Option<u64>,
) -> io::Result<client::ProjectEditReply> {
    client::runtime()?.block_on(client.edit_project(&edit, revision))
}

/// The host's session history across every folder, from the same host-wide
/// `Discover` scan the desktop's catalog reads. The bridge records each scope
/// it reports, so any of these sessions can then be subscribed to.
pub(crate) fn session_history(client: PairedClient) -> io::Result<Vec<(Scope, SessionView)>> {
    read(&client, true, |link| {
        let id = request_id("mobile-history")?;
        let frame = Client::Discover {
            id: id.clone(),
            projects: None,
        };
        let mut rows = Vec::new();
        link.request(&frame, &id, |frame| match frame {
            Server::Discovered {
                scope, rows: page, ..
            } => {
                rows.extend(page.into_iter().map(|row| (scope.clone(), row)));
                None
            }
            Server::DiscoveredEnd { errors, .. } => {
                Some(if rows.is_empty() && !errors.is_empty() {
                    Err(io::Error::other(errors.join("\n")))
                } else {
                    Ok(std::mem::take(&mut rows))
                })
            }
            Server::Error { message, .. } => Some(Err(io::Error::other(message))),
            _ => None,
        })
    })
}

/// A new empty scratch folder on the host for a thread that belongs to no
/// project. The host chooses where; the phone then opens the folder like any
/// other.
pub(crate) fn new_scratch(client: PairedClient) -> io::Result<PathBuf> {
    // Each request makes a folder, so a lost link does not send it again.
    read(&client, false, |link| {
        if !link.hello.directory.support.scratch {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This host cannot start a thread outside a project. Update OX on the host, then try again.",
            ));
        }
        let id = request_id("mobile-scratch")?;
        link.request(
            &Client::NewScratch { id: id.clone() },
            &id,
            |frame| match frame {
                Server::Scratch { path, .. } => Some(Ok(path)),
                Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                _ => None,
            },
        )
    })
}

pub(crate) enum WorktreeCreateOutcome {
    Created(PathBuf),
    ApprovalRequired(Vec<ox_desk_core::host_protocol::HookApprovalPrompt>),
}

pub(crate) enum WorktreeRemoveOutcome {
    Removed,
    ApprovalRequired(Vec<ox_desk_core::host_protocol::HookApprovalPrompt>),
}

pub(crate) fn new_worktree_operation_id() -> String {
    match (getrandom::u64(), getrandom::u64()) {
        (Ok(hi), Ok(lo)) => format!("op-{hi:016x}{lo:016x}"),
        _ => format!(
            "op-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ),
    }
}

fn is_interrupted_worktree_transport(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
    ) || {
        let lower = err.to_string().to_ascii_lowercase();
        lower.contains("timed out")
            || lower.contains("connection reset")
            || lower.contains("unexpected eof")
            || lower.contains("broken pipe")
    }
}

/// Ask the paired host for a Git worktree of `project`, started from its committed
/// `HEAD`. The path it returns is an ordinary checkout for the next subscribe.
#[allow(dead_code)]
pub(crate) fn new_worktree(
    client: PairedClient,
    project: PathBuf,
    name: Option<String>,
) -> io::Result<PathBuf> {
    let op_id = new_worktree_operation_id();
    match new_worktree_with_hooks(client, project, name, Vec::new(), false, Some(op_id))? {
        WorktreeCreateOutcome::Created(path) => Ok(path),
        WorktreeCreateOutcome::ApprovalRequired(hooks) => {
            let first = hooks
                .first()
                .map_or("setup hook", |h| h.command_display.as_str());
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("Repository worktree setup hook ({first}) requires SHA-256 approval."),
            ))
        }
    }
}

pub(crate) fn new_worktree_with_hooks(
    client: PairedClient,
    project: PathBuf,
    name: Option<String>,
    approved_hooks: Vec<String>,
    skip_hooks: bool,
    operation_id: Option<String>,
) -> io::Result<WorktreeCreateOutcome> {
    let mut link = Link::open(&client)?;
    if !link.directory.support.worktrees {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This host cannot start a thread in a worktree. Update OX on the host, then try again.",
        ));
    }
    let id = request_id("mobile-worktree")?;
    write_frame(
        &mut link.socket,
        &Client::NewWorktree {
            id: id.clone(),
            project,
            name,
            approved_hooks,
            skip_hooks,
            operation_id,
        },
    )?;
    let deadline = Instant::now() + Duration::from_secs(300);
    let rpc_res = loop {
        match read_frame_until(&mut link, deadline) {
            Ok(Server::Worktree { id: got, path, .. }) if got == id => {
                break Ok(WorktreeCreateOutcome::Created(path));
            }
            Ok(Server::WorktreeHookApprovalRequired { id: got, hooks, .. }) if got == id => {
                break Ok(WorktreeCreateOutcome::ApprovalRequired(hooks));
            }
            Ok(Server::Error { id: got, message })
                if got.as_deref().is_none_or(|got| got == id) =>
            {
                break Err(io::Error::other(message));
            }
            Ok(_) => {}
            Err(err) => break Err(err),
        }
    };
    match rpc_res {
        Ok(outcome) => Ok(outcome),
        Err(err) if is_interrupted_worktree_transport(&err) => Err(io::Error::new(
            err.kind(),
            "Connection interrupted while creating the worktree (setup hooks may still be running on the host). Check the project's Worktrees list before starting another.",
        )),
        Err(err) => Err(err),
    }
}

/// Every worktree of the repository `project` belongs to, and what each holds.
pub(crate) fn worktrees(
    client: PairedClient,
    project: PathBuf,
) -> io::Result<Vec<ox_desk_core::host_protocol::WorktreeInfo>> {
    read_project(&client, &project, |link| {
        if !link.hello.directory.support.worktrees {
            return Ok(Vec::new());
        }
        let id = request_id("mobile-worktrees")?;
        let frame = Client::Worktrees {
            id: id.clone(),
            project: project.clone(),
        };
        link.request(&frame, &id, |frame| match frame {
            Server::Worktrees { worktrees, .. } => Some(Ok(worktrees)),
            Server::Error { message, .. } => Some(Err(io::Error::other(message))),
            _ => None,
        })
    })
}

/// Remove one worktree, keeping its branch. `force` discards uncommitted and ignored
/// files in it.
#[allow(dead_code)]
pub(crate) fn remove_worktree(
    client: PairedClient,
    project: PathBuf,
    path: PathBuf,
    force: bool,
) -> io::Result<()> {
    let op_id = new_worktree_operation_id();
    match remove_worktree_with_hooks(client, project, path, force, Vec::new(), false, Some(op_id))?
    {
        WorktreeRemoveOutcome::Removed => Ok(()),
        WorktreeRemoveOutcome::ApprovalRequired(hooks) => {
            let first = hooks
                .first()
                .map_or("cleanup hook", |h| h.command_display.as_str());
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("Repository worktree cleanup hook ({first}) requires SHA-256 approval."),
            ))
        }
    }
}

pub(crate) fn remove_worktree_with_hooks(
    client: PairedClient,
    project: PathBuf,
    path: PathBuf,
    force: bool,
    approved_hooks: Vec<String>,
    skip_hooks: bool,
    operation_id: Option<String>,
) -> io::Result<WorktreeRemoveOutcome> {
    let mut link = Link::open(&client)?;
    if !link.directory.support.worktrees {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This host cannot remove worktrees. Update OX on the host, then try again.",
        ));
    }
    let id = request_id("mobile-worktree-remove")?;
    let reconcile_project = project.clone();
    let reconcile_path = path.clone();
    write_frame(
        &mut link.socket,
        &Client::RemoveWorktree {
            id: id.clone(),
            project,
            path,
            force,
            approved_hooks,
            skip_hooks,
            operation_id,
        },
    )?;
    let deadline = Instant::now() + Duration::from_secs(300);
    let rpc_res = loop {
        match read_frame_until(&mut link, deadline) {
            Ok(Server::WorktreeRemoved { id: got, .. }) if got == id => {
                break Ok(WorktreeRemoveOutcome::Removed);
            }
            Ok(Server::WorktreeHookApprovalRequired { id: got, hooks, .. }) if got == id => {
                break Ok(WorktreeRemoveOutcome::ApprovalRequired(hooks));
            }
            Ok(Server::Error { id: got, message })
                if got.as_deref().is_none_or(|got| got == id) =>
            {
                break Err(io::Error::other(message));
            }
            Ok(_) => {}
            Err(err) => break Err(err),
        }
    };
    match rpc_res {
        Ok(outcome) => Ok(outcome),
        Err(err) if is_interrupted_worktree_transport(&err) => {
            if let Ok(list) = worktrees(client, reconcile_project)
                && !list.iter().any(|w| w.path == reconcile_path)
            {
                return Ok(WorktreeRemoveOutcome::Removed);
            }
            Err(io::Error::new(
                err.kind(),
                "Connection interrupted while removing the worktree — its state on the host is uncertain. Refresh Worktrees before retrying.",
            ))
        }
        Err(err) => Err(err),
    }
}

fn map_uncertain_project_action_error(action: &str, err: io::Error) -> io::Error {
    if err.kind() != io::ErrorKind::NotConnected && is_interrupted_worktree_transport(&err) {
        io::Error::new(
            err.kind(),
            format!(
                "Connection interrupted while running project action '{action}' — its outcome on the host is uncertain. Check the project state before running it again."
            ),
        )
    } else {
        err
    }
}

#[allow(clippy::too_many_arguments)]
fn run_project_action_on_pool(
    pool: &read_link::Pool<Hello>,
    pairing_id: &str,
    open: impl Fn() -> io::Result<read_link::ReadLink<Hello>>,
    project: PathBuf,
    checkout: Option<PathBuf>,
    action: String,
    automatic: bool,
    approved_sha256: Option<String>,
    timeout: Duration,
) -> io::Result<ox_desk_core::host_protocol::ProjectActionOutcome> {
    let action_label = action.clone();
    run_project_on_pool(pool, pairing_id, &project, false, open, |link| {
        if !link
            .hello
            .caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Update OX on this host to run repository actions.",
            ));
        }
        let id = request_id("mobile-project-action")?;
        let frame = Client::RunProjectAction {
            id: id.clone(),
            project: project.clone(),
            checkout: checkout.clone(),
            action: action.clone(),
            automatic,
            approved_sha256: approved_sha256.clone(),
        };
        link.request_with_timeout(&frame, &id, timeout, |frame| match frame {
            Server::ProjectActionResult { outcome, .. } => Some(Ok(outcome)),
            Server::Error { message, .. } => Some(Err(io::Error::other(message))),
            _ => None,
        })
    })
    .map_err(|err| map_uncertain_project_action_error(&action_label, err))
}

/// Run a repository action declared in `[actions.<name>]` on the paired host.
pub(crate) fn run_project_action(
    client: PairedClient,
    project: PathBuf,
    checkout: Option<PathBuf>,
    action: String,
    automatic: bool,
    approved_sha256: Option<String>,
) -> io::Result<ox_desk_core::host_protocol::ProjectActionOutcome> {
    run_project_action_on_pool(
        &READ_LINKS,
        client.local_pairing_id(),
        || open_read_link(&client),
        project,
        checkout,
        action,
        automatic,
        approved_sha256,
        Duration::from_secs(300),
    )
}

/// Query full-text session transcripts on the paired host.
pub(crate) fn search_transcripts(
    client: PairedClient,
    query: ox_desk_core::transcript_search::TranscriptSearchQuery,
) -> io::Result<Vec<ox_desk_core::transcript_search::TranscriptSearchHit>> {
    read(&client, true, |link| {
        if !link
            .hello
            .caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::TRANSCRIPT_SEARCH_CAPABILITY)
        {
            return Ok(Vec::new());
        }
        let id = request_id("mobile-transcript-search")?;
        let frame = Client::SearchTranscripts {
            id: id.clone(),
            query: query.clone(),
        };
        link.request_with_timeout(&frame, &id, Duration::from_secs(15), |frame| match frame {
            Server::TranscriptSearch { hits, .. } => Some(Ok(hits)),
            Server::Error { message, .. } => Some(Err(io::Error::other(message))),
            _ => None,
        })
    })
}

/// Read a bounded preview of a workspace file or directory from the paired host.
pub(crate) fn read_workspace_file(
    client: PairedClient,
    project: PathBuf,
    path: PathBuf,
    literal_path: Option<PathBuf>,
) -> io::Result<WorkspaceFile> {
    use ox_desk_core::host_protocol::{
        WORKSPACE_FILE_LITERALS, WORKSPACE_FILE_PNG, WORKSPACE_FILES,
    };
    read_project(&client, &project, |link| {
        let supports = |name| link.hello.caps.iter().any(|cap| cap == name);
        if !supports(WORKSPACE_FILES) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This host does not support workspace file previews yet. Update OX on the host, or copy the path.",
            ));
        }
        let id = request_id("mobile-file")?;
        let frame = Client::ReadWorkspaceFile {
            id: id.clone(),
            project: project.clone(),
            path: path.clone(),
            literal_path: literal_path
                .clone()
                .filter(|_| supports(WORKSPACE_FILE_LITERALS)),
            include_png: supports(WORKSPACE_FILE_PNG),
        };
        link.request(&frame, &id, |frame| match frame {
            Server::WorkspaceFile { file, .. } => Some(Ok(file)),
            Server::Error { message, .. } => Some(Err(io::Error::other(message))),
            _ => None,
        })
    })
}

/// What a host's `Hello` said, kept with its read link.
#[derive(Clone)]
struct Hello {
    caps: Vec<String>,
    version: u32,
    directory: Directory,
    overview: ConnectionOverview,
    host_id: Option<String>,
}

/// Every paired host's read link, by the local id of its credential.
static READ_LINKS: read_link::Pool<Hello> = read_link::Pool::new();
/// One short-lived warm standby session link per active paired host so tapping
/// a project or session sends `Client::Subscribe` immediately without waiting
/// for a WebSocket upgrade, connect challenge, or `Hello`.
static STANDBY_LINKS: standby_link::Pool<Link> = standby_link::Pool::new();

/// Pre-open a warm standby session link for `client` in the background if one
/// is not already parked or opening.
pub(crate) fn warm_session_link(client: PairedClient) {
    STANDBY_LINKS.warm(client.local_pairing_id(), || Link::open(&client));
}

/// Close parked standby session links for every host except `keep`.
pub(crate) fn close_standby_links(keep: Option<&str>) {
    STANDBY_LINKS.close_except(keep);
}

/// Run one read on `client`'s host over its long-lived read link. `retry` runs
/// it again on a new link when a reused one turns out to be lost: only for
/// reads that may run twice.
fn read<T>(
    client: &PairedClient,
    retry: bool,
    read: impl Fn(&read_link::ReadLink<Hello>) -> io::Result<T>,
) -> io::Result<T> {
    READ_LINKS.with(
        client.local_pairing_id(),
        retry,
        || open_read_link(client),
        read,
    )
}

fn open_read_link(client: &PairedClient) -> io::Result<read_link::ReadLink<Hello>> {
    let link = Link::open(client)?;
    let hello = Hello {
        caps: link.caps,
        version: link.version,
        directory: link.directory,
        overview: link.overview,
        host_id: link.host_id,
    };
    read_link::ReadLink::start(link.socket, link.input, hello)
}

/// A read about `project`. The bridge allows it only for a project the
/// socket's `Hello` listed, or one this host has since discovered, and closes
/// a socket that asks about another. A project the read link's `Hello` does
/// not list, such as one made since, is read on a socket of its own, whose
/// `Hello` is current.
///
/// Pass `retry = false` for non-idempotent side-effectful commands such as
/// `Client::RunProjectAction` so a lost reply never re-executes the command.
fn read_project<T>(
    client: &PairedClient,
    project: &std::path::Path,
    run: impl Fn(&read_link::ReadLink<Hello>) -> io::Result<T>,
) -> io::Result<T> {
    run_project_on_pool(
        &READ_LINKS,
        client.local_pairing_id(),
        project,
        true,
        || open_read_link(client),
        run,
    )
}

fn run_project_on_pool<T>(
    pool: &read_link::Pool<Hello>,
    pairing_id: &str,
    project: &std::path::Path,
    retry: bool,
    open: impl Fn() -> io::Result<read_link::ReadLink<Hello>>,
    run: impl Fn(&read_link::ReadLink<Hello>) -> io::Result<T>,
) -> io::Result<T> {
    if let Some(result) = pool.with(pairing_id, retry, &open, |link| {
        if link
            .hello
            .directory
            .projects
            .iter()
            .any(|known| known == project)
        {
            run(link).map(Some)
        } else {
            Ok(None)
        }
    })? {
        return Ok(result);
    }
    let once = open()?;
    let now_listed = once
        .hello
        .directory
        .projects
        .iter()
        .any(|known| known == project);
    let result = run(&once);
    once.close();
    if now_listed {
        // The host now lists this project, so retire any cached link whose
        // handshake predates it without aborting active borrowers.
        pool.retire_if(pairing_id, |hello| {
            !hello
                .directory
                .projects
                .iter()
                .any(|known| known == project)
        });
    }
    result
}

/// Close the read and standby links of every host but `keep` (a credential's
/// local id): when the app leaves the foreground, the current host changes, or
/// the hosts screen closes.
pub(crate) fn close_read_links(keep: Option<&str>) {
    READ_LINKS.close_except(keep);
    STANDBY_LINKS.close_except(keep);
}

struct Link {
    socket: UnixStream,
    input: BufReader<UnixStream>,
    caps: Vec<String>,
    version: u32,
    directory: Directory,
    overview: ConnectionOverview,
    /// The host's fixed starting bound, if its Hello advertised one.
    host_start: Option<ox_desk_core::modes::Level>,
    host_id: Option<String>,
    host_info: Option<ox_desk_core::host_protocol::HostInfo>,
}

/// The request id for the one process listing this phone asks for. The host
/// echoes it, so a frame answering another request is not taken as this answer.
const PROCESSES_REQUEST: &str = "mobile-processes";

/// The host's live processes, read only. The answer is the same `ProcessView`
/// list the desktop sidebar and the web running page draw. A host that predates
/// the `processes` capability never answers `ListProcesses`, so say so instead
/// of waiting out the read timeout.
pub(crate) fn processes(client: PairedClient) -> io::Result<Vec<ProcessView>> {
    read(&client, true, |link| {
        if !link.hello.caps.iter().any(|cap| cap == "processes") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This host does not offer a process list. Update OX on the host, then try again.",
            ));
        }
        let id = request_id("mobile-processes")?;
        link.request(
            &Client::ListProcesses { id: id.clone() },
            &id,
            |frame| match frame {
                Server::Processes { processes, .. } => Some(Ok(processes)),
                Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                _ => None,
            },
        )
    })
}

/// Read the host's processes on an open link.
fn processes_on(link: &mut Link) -> io::Result<Vec<ProcessView>> {
    write_frame(
        &mut link.socket,
        &Client::ListProcesses {
            id: PROCESSES_REQUEST.into(),
        },
    )?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match read_frame_until(link, deadline)? {
            Server::Processes { id, processes } if id == PROCESSES_REQUEST => return Ok(processes),
            Server::Error { id, message }
                if id.as_deref().is_none_or(|id| id == PROCESSES_REQUEST) =>
            {
                return Err(io::Error::other(message));
            }
            _ => {}
        }
    }
}

/// The authenticated `Client::WorkerHosts` inventory the browser's move
/// controls read. It is a read: the host answers with the same rows the
/// desktop picker uses, and this phone sends no move or grant change.
pub(crate) fn move_destinations(
    client: PairedClient,
    project: PathBuf,
) -> io::Result<serde_json::Value> {
    worker_hosts(
        client,
        project,
        "mobile-move-destinations",
        crate::move_destinations::OLDER_HOST,
        "The host did not return move destinations.",
    )
}

pub(crate) fn worker_hosts(
    client: PairedClient,
    project: PathBuf,
    request: &str,
    unsupported: &'static str,
    missing: &'static str,
) -> io::Result<serde_json::Value> {
    read_project(&client, &project, |link| {
        if !link.hello.caps.iter().any(|cap| cap == "worker_placement") {
            return Err(io::Error::new(io::ErrorKind::Unsupported, unsupported));
        }
        let id = request_id(request)?;
        let frame = Client::WorkerHosts {
            id: id.clone(),
            project: project.clone(),
        };
        link.request(&frame, &id, |frame| match frame {
            Server::WorkerReply { result, error, .. } => Some(match error {
                Some(error) => Err(io::Error::other(error)),
                None => result.ok_or_else(|| io::Error::other(missing)),
            }),
            Server::Error { message, .. } => Some(Err(io::Error::other(message))),
            _ => None,
        })
    })
}

/// End one idle session over the same signed paired-device link the listing
/// uses, then read the host's list again on that link.
///
/// The phone sends the typed `Action::EndSession` the web phone sends, after
/// subscribing to the exact route on this connection, which is what the host's
/// bridge requires before it forwards an action. The host refuses a busy
/// thread and one with no live process; nothing here forces either, and the
/// returned list is the only thing the screen may draw.
pub(crate) fn end_session(client: PairedClient, target: Target) -> Attempt {
    let mut link = match Link::open(&client) {
        Ok(link) => link,
        Err(error) => {
            return Attempt {
                outcome: Err(error),
                processes: None,
            };
        }
    };
    if !link.caps.iter().any(|cap| cap == "processes") {
        return Attempt {
            outcome: Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This host does not offer a process list. Update OX on the host, then try again.",
            )),
            processes: None,
        };
    }
    let outcome = match end_thread(&mut link, &target) {
        Ended::Acknowledged => Ok(()),
        Ended::Refused(message) => Err(io::Error::other(message)),
        // The socket is gone, so asking for the list on it would only wait out
        // the read timeout. The screen asks the host again on a fresh link.
        Ended::Lost(error) => {
            return Attempt {
                outcome: Err(error),
                processes: None,
            };
        }
    };
    Attempt {
        outcome,
        processes: processes_on(&mut link).ok(),
    }
}

/// End every target over one signed paired-device link, then read the host's
/// list once.
///
/// Each target is the same typed, subscribed `Action::EndSession` the
/// single-session path sends; nothing is forced. One target may fail and the
/// link stay usable, so the rest are still tried. A link that breaks part way
/// stops the batch and leaves no list, and the screen then says it cannot tell
/// what ended instead of guessing.
pub(crate) fn end_idle(client: PairedClient, targets: Vec<Target>) -> BulkAttempt {
    end_targets(client, targets, false)
}

/// End one or more target threads (optionally forcing busy threads), then read
/// the host's process list once.
pub(crate) fn end_targets(client: PairedClient, targets: Vec<Target>, force: bool) -> BulkAttempt {
    let mut link = match Link::open(&client) {
        Ok(link) => link,
        Err(error) => return BulkAttempt::failed(error),
    };
    if !link.caps.iter().any(|cap| cap == "processes") {
        return BulkAttempt::failed(io::Error::new(
            io::ErrorKind::Unsupported,
            "This host does not offer a process list. Update OX on the host, then try again.",
        ));
    }
    let mut outcomes = Vec::with_capacity(targets.len());
    let mut lost = false;
    for target in &targets {
        match end_thread_with_force(&mut link, target, force) {
            Ended::Acknowledged => outcomes.push(Ok(())),
            Ended::Refused(message) => outcomes.push(Err(io::Error::other(message))),
            Ended::Lost(error) => {
                outcomes.push(Err(error));
                lost = true;
                break;
            }
        }
    }
    BulkAttempt {
        outcomes,
        processes: if lost {
            None
        } else {
            processes_on(&mut link).ok()
        },
        dispatched: true,
    }
}

/// How one end request ended on this link. A host refusal leaves the link
/// usable, so the process list can still be read from it.
enum Ended {
    Acknowledged,
    Refused(String),
    Lost(io::Error),
}

fn end_thread(link: &mut Link, target: &Target) -> Ended {
    end_thread_with_force(link, target, false)
}

fn end_thread_with_force(link: &mut Link, target: &Target, force: bool) -> Ended {
    // The bridge forwards an action only for the scope this connection has
    // subscribed to. Because the subscribe and the action share one socket,
    // a refused subscribe arrives first as `Server::Error`, which the reply
    // matcher returns as the reason.
    if let Err(error) = write_frame(
        &mut link.socket,
        &Client::Subscribe {
            scope: Some(target.scope.clone()),
            after: None,
            terminal: false,
        },
    ) {
        return Ended::Lost(error);
    }
    let id = match getrandom::u64() {
        Ok(nonce) => format!("mobile-end-{nonce:016x}"),
        Err(error) => return Ended::Lost(io::Error::other(error)),
    };
    if let Err(error) = write_frame(&mut link.socket, &target.request_with_force(&id, force)) {
        return Ended::Lost(error);
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let frame = match read_frame_until(link, deadline) {
            Ok(frame) => frame,
            Err(error) => return Ended::Lost(error),
        };
        match session_end::reply(&id, &frame) {
            session_end::Reply::Done => return Ended::Acknowledged,
            session_end::Reply::Refused(message) => return Ended::Refused(message),
            session_end::Reply::Ignored => {}
        }
    }
}

/// Read one host frame while enforcing a cumulative `deadline` so a stream of
/// unrelated server events cannot extend a request loop indefinitely.
fn read_frame_until(link: &mut Link, deadline: Instant) -> io::Result<Server> {
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "The host did not answer in time.",
        ));
    };
    link.input
        .get_ref()
        .set_read_timeout(Some(remaining.max(Duration::from_millis(1))))?;
    read_frame(&mut link.input)
}

impl Link {
    fn open(client: &PairedClient) -> io::Result<Self> {
        let runtime = client::runtime()?;
        let mut socket = runtime.block_on(client.session())?;
        socket.set_read_timeout(Some(Duration::from_secs(30)))?;
        socket.set_write_timeout(Some(Duration::from_secs(15)))?;
        let mut input = BufReader::new(socket.try_clone()?);
        write_frame(&mut socket, &Client::Hello { version: VERSION })?;
        match read_frame(&mut input)? {
            Server::Hello {
                version,
                capabilities,
                projects,
                routes,
                host,
            } if ox_desk_core::host_protocol::supported(version) => {
                ox_desk_core::host_protocol::declare_capabilities(
                    &mut socket,
                    version,
                    &capabilities,
                )?;
                let host_start = host
                    .as_ref()
                    .and_then(|host| host.mode_policy)
                    .and_then(ox_desk_core::host_policy::HostPolicy::starting_level);
                let overview = ConnectionOverview::new(
                    host.as_ref().and_then(|host| host.name.as_deref()),
                    host.as_ref().map(|host| host.version.as_str()),
                    version,
                    host.as_ref()
                        .and_then(|host| host.resources.as_ref())
                        .map(|resources| resources.running_workers),
                );
                let host_id = host.as_ref().and_then(|host| host.id.clone());
                let support = defined_projects::support(&capabilities);
                let routines = capabilities
                    .iter()
                    .any(|cap| cap == ox_desk_core::routines::CAPABILITY);
                let routine_gates = capabilities
                    .iter()
                    .any(|cap| cap == ox_desk_core::routines::ROUTINE_GATES_CAPABILITY);
                Ok(Self {
                    socket,
                    input,
                    caps: capabilities,
                    version,
                    directory: Directory {
                        support,
                        routines,
                        routine_gates,
                        projects,
                        checkouts: Vec::new(),
                        routes,
                        host_name: host.as_ref().and_then(|host| host.name.clone()),
                        defined: None,
                        projects_error: None,
                        projects_revision: None,
                        new_thread_route: None,
                    },
                    overview,
                    host_start,
                    host_id,
                    host_info: host,
                })
            }
            Server::Hello { version, .. } => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                crate::host_status::version_mismatch(version, VERSION),
            )),
            Server::Error { message, .. } => {
                use crate::protocol_update::Mismatch;
                match Mismatch::parse(&message) {
                    Some(Mismatch::Host(host) | Mismatch::Client(host)) => Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        crate::host_status::version_mismatch(host, VERSION),
                    )),
                    None => Err(io::Error::other(message)),
                }
            }
            _ => Err(io::Error::other(
                "This host uses an incompatible OX protocol.",
            )),
        }
    }
}

pub(crate) struct Session {
    pub store: Store,
    pub host_id: Option<String>,
    pub host_info: Option<ox_desk_core::host_protocol::HostInfo>,
    /// The host-wide capabilities this subscription's Hello listed. The
    /// destination review reads `session_moves` from here, as the browser
    /// reads it from its own Hello.
    pub caps: Vec<String>,
    socket: UnixStream,
}

#[cfg(any(
    all(target_os = "ios", target_abi = "sim"),
    all(
        target_os = "android",
        debug_assertions,
        feature = "paired-terminal-smoke"
    )
))]
impl Session {
    pub(crate) fn scroll_fixture(store: Store) -> Self {
        let (socket, _) = UnixStream::pair().expect("create socket for Sessions fixture");
        Self {
            store,
            host_id: None,
            host_info: None,
            caps: Vec::new(),
            socket,
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

pub(crate) fn subscribe(
    client: PairedClient,
    scope: Scope,
) -> io::Result<(Session, Receiver<LinkEvent>)> {
    standby_link::subscribe_with_fallback(
        scope,
        || STANDBY_LINKS.take(client.local_pairing_id()),
        || Link::open(&client),
        |link, target| {
            standby_link::scope_reachable_from_hello(
                &link.directory.projects,
                &link.directory.routes,
                target,
            )
        },
        |target| client::runtime()?.block_on(client.choose_project(&target.project, &target.route)),
        |link, target| subscribe_link_after_classified(link, target, None, None),
    )
}

/// Reopen the already resolved scope without selecting a project again. `resume` is
/// the closed replica's `Store::resume_point`: when it names this scope, the host
/// sends only what that replica missed.
pub(crate) fn resubscribe(
    client: &PairedClient,
    scope: Scope,
    resume: Option<(Scope, Cursor)>,
) -> io::Result<(Session, Receiver<LinkEvent>)> {
    // Recovery paths pass a resume cursor (or have just noticed a broken link);
    // only non-resume reopens (e.g. same-host notification taps) try a standby
    // link, with one transparent fallback to a fresh link on transport error.
    if resume.is_none()
        && let Some(link) = STANDBY_LINKS.take(client.local_pairing_id())
        && standby_link::scope_reachable_from_hello(
            &link.directory.projects,
            &link.directory.routes,
            &scope,
        )
    {
        match subscribe_link_after_classified(link, scope.clone(), None, None) {
            Ok(session) => return Ok(session),
            Err(SubscribeFailure::Refused(error)) => return Err(error),
            Err(SubscribeFailure::Transport(_)) => {}
        }
    }
    let link = Link::open(client)?;
    let after = resume
        .filter(|(at, _)| {
            *at == scope && link.version >= ox_desk_core::host_protocol::SUBSCRIBE_RESUME_VERSION
        })
        .map(|(_, cursor)| cursor);
    subscribe_link_after(link, scope, None, after)
}

/// Called on the background executor for idempotent host reads only.
pub(crate) async fn read_with_retry<T>(
    executor: gpui::BackgroundExecutor,
    mut read: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    match read() {
        Err(error) if crate::reconnect::transient(error.kind()) => {
            executor.timer(Duration::from_secs(1)).await;
            read()
        }
        result => result,
    }
}

#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
pub(crate) fn subscribe_approval(
    client: &PairedClient,
    scope: Scope,
) -> io::Result<((Session, Receiver<LinkEvent>), Directory)> {
    let link = Link::open(client)?;
    let directory = link.directory.clone();
    Ok((subscribe_link(link, scope, None)?, directory))
}

pub(crate) struct VerifiedSession {
    pub session: (Session, Receiver<LinkEvent>),
    pub client: PairedClient,
    pub directory: Directory,
}

/// Open only the exact receipt scope on the paired destination. The signed
/// Hello and the verified snapshot must come from this same stream.
pub(crate) fn subscribe_move(
    receipt: &move_open::Receipt,
    saved: &MovePairing,
) -> io::Result<VerifiedSession> {
    subscribe_exact(
        saved,
        &receipt.origin,
        &receipt.scope,
        |hello| receipt.matches_host(hello),
        &|snapshot| receipt.has_thread(snapshot),
    )
}

pub(crate) fn worker_link_origin(
    client: &PairedClient,
    target: &linked_worker_open::Target,
) -> io::Result<String> {
    let links = client::runtime()?.block_on(client.settings(json!({"action":"worker_links"})))?;
    target
        .link_origin(&links)
        .ok_or_else(exact_session_unavailable)
}

pub(crate) fn subscribe_worker(
    parent: &linked_worker_open::Parent,
    target: &linked_worker_open::Target,
    origin: &str,
    saved: &MovePairing,
) -> io::Result<VerifiedSession> {
    subscribe_exact(
        saved,
        origin,
        &target.scope,
        |hello| target.matches_host(hello),
        &|snapshot| target.has_worker(parent, snapshot),
    )
}

pub(crate) struct ResolvedInvitation {
    pub scope: Scope,
    pub thread: String,
    pub origin: String,
}

pub(crate) fn invitation_unavailable() -> io::Error {
    io::Error::other(
        "Paired with this host, but that conversation could not be opened. It may have moved or closed.",
    )
}

/// Resolve the invitation target against one authenticated catalog snapshot.
///
/// The snapshot comes from a fresh link to the exact origin in the invitation.
/// A target that is missing, duplicated or bound to another scope is refused.
pub(crate) fn resolve_invitation(
    client: &PairedClient,
    origin: &str,
    target: &str,
) -> io::Result<ResolvedInvitation> {
    let canonical = client::canonical_origin(origin)
        .filter(|canonical| canonical == origin)
        .ok_or_else(invitation_unavailable)?;
    if client.origin() != canonical.as_str() {
        return Err(invitation_unavailable());
    }
    let target =
        ox_host_web::phone_link::SessionTarget::parse(target).ok_or_else(invitation_unavailable)?;
    let mut link = Link::open(client)?;
    if !link.caps.iter().any(|cap| cap == "live_catalog") {
        return Err(invitation_unavailable());
    }
    write_frame(&mut link.socket, &Client::WatchCatalog)?;
    let scopes = match read_frame(&mut link.input)? {
        Server::Snapshot { scopes, .. } => scopes,
        Server::Error { .. } => return Err(invitation_unavailable()),
        _ => return Err(invitation_unavailable()),
    };
    let resolved = invitation_open::resolve(&scopes, &target).ok_or_else(invitation_unavailable)?;
    Ok(ResolvedInvitation {
        scope: resolved.scope,
        thread: resolved.thread,
        origin: canonical,
    })
}

/// Verify a fresh ready snapshot for exactly the resolved scope and thread.
pub(crate) fn subscribe_invitation(
    client: &PairedClient,
    origin: &str,
    scope: Scope,
    thread: String,
) -> io::Result<VerifiedSession> {
    let canonical = client::canonical_origin(origin)
        .filter(|canonical| canonical == origin)
        .ok_or_else(invitation_unavailable)?;
    if client.origin() != canonical.as_str() {
        return Err(invitation_unavailable());
    }
    let link = Link::open(client)?;
    let directory = link.directory.clone();
    let check_scope = scope.clone();
    let check_thread = thread;
    let has_thread = |snapshot: &ScopeState| {
        move_open::has_exact_openable_thread(snapshot, &check_scope, &check_thread)
    };
    let session = subscribe_link(link, scope, Some(&has_thread))?;
    Ok(VerifiedSession {
        session,
        client: client.clone(),
        directory,
    })
}

type SnapshotCheck<'a> = &'a dyn Fn(&ScopeState) -> bool;

fn exact_session_unavailable() -> io::Error {
    io::Error::other("Could not verify that conversation on the paired host.")
}

fn subscribe_exact(
    saved: &MovePairing,
    origin: &str,
    scope: &Scope,
    matches_host: impl FnOnce(Option<&str>) -> bool,
    has_thread: SnapshotCheck<'_>,
) -> io::Result<VerifiedSession> {
    let (_, client) = paired_client(&saved.credential(origin)?)?;
    let link = Link::open(&client)?;
    if !matches_host(link.host_id.as_deref()) {
        return Err(exact_session_unavailable());
    }
    let directory = link.directory.clone();
    let session = subscribe_link(link, scope.clone(), Some(has_thread))?;
    Ok(VerifiedSession {
        session,
        client,
        directory,
    })
}

fn request_snapshot(link: &mut Link, scope: &Scope) -> io::Result<()> {
    write_frame(
        &mut link.socket,
        &Client::Subscribe {
            scope: Some(scope.clone()),
            after: None,
            terminal: false,
        },
    )
}

fn verified_snapshot(
    link: &mut Link,
    scope: &Scope,
    has_thread: SnapshotCheck<'_>,
    mut frame: Server,
) -> io::Result<Server> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let connection = match &frame {
            Server::Snapshot { .. } => {
                let snapshot = move_open::scope_snapshot(&frame, scope)
                    .ok_or_else(exact_session_unavailable)?;
                if snapshot.connection == "ready" {
                    return if has_thread(snapshot) {
                        Ok(frame)
                    } else {
                        Err(exact_session_unavailable())
                    };
                }
                Some(snapshot.connection.as_str())
            }
            Server::Delta {
                scope: received,
                changes,
                ..
            } if move_open::same_scope(received, scope) => {
                changes.iter().rev().find_map(|change| match change {
                    Change::State { connection, .. } => Some(connection.as_str()),
                    _ => None,
                })
            }
            Server::Error { .. } | Server::Delta { .. } => return Err(exact_session_unavailable()),
            _ => None,
        };
        match connection {
            // An exact target can name a route whose runtime has to start. Ask for
            // a fresh exact snapshot after readiness, so queued deltas and
            // rows from the connecting snapshot cannot authorize the open.
            Some("ready") => request_snapshot(link, scope)?,
            Some("connecting") | None => {}
            Some(_) => return Err(exact_session_unavailable()),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(exact_session_unavailable());
        }
        link.socket.set_read_timeout(Some(remaining))?;
        frame = read_frame(&mut link.input)?;
    }
}

fn subscribe_link(
    link: Link,
    scope: Scope,
    scope_check: Option<SnapshotCheck<'_>>,
) -> io::Result<(Session, Receiver<LinkEvent>)> {
    subscribe_link_after(link, scope, scope_check, None)
}

/// Subscribe on `link`. With `after`, the first frame is the host's replay (deltas,
/// ending in an empty one) or, when it cannot replay, a snapshot.
fn subscribe_link_after(
    link: Link,
    scope: Scope,
    scope_check: Option<SnapshotCheck<'_>>,
    after: Option<Cursor>,
) -> io::Result<(Session, Receiver<LinkEvent>)> {
    subscribe_link_after_classified(link, scope, scope_check, after)
        .map_err(SubscribeFailure::into_error)
}

fn subscribe_link_after_classified(
    mut link: Link,
    scope: Scope,
    scope_check: Option<SnapshotCheck<'_>>,
    after: Option<Cursor>,
) -> Result<(Session, Receiver<LinkEvent>), SubscribeFailure> {
    if !ox_desk_core::host_protocol::supports_route(link.version, &scope.route) {
        return Err(SubscribeFailure::Refused(io::Error::other(
            "Update the OX host to use this route.",
        )));
    }
    write_frame(
        &mut link.socket,
        &Client::Subscribe {
            scope: Some(scope.clone()),
            after: after.clone(),
            terminal: false,
        },
    )
    .map_err(SubscribeFailure::Transport)?;
    // Validate the first host frame with a timeout before starting the idle stream.
    let first = read_frame(&mut link.input).map_err(SubscribeFailure::Transport)?;
    if let Server::Error { message, .. } = first {
        return Err(SubscribeFailure::Refused(io::Error::other(message)));
    }
    let first = match scope_check {
        Some(has_thread) => verified_snapshot(&mut link, &scope, has_thread, first)
            .map_err(SubscribeFailure::Refused)?,
        None => first,
    };
    link.socket
        .set_read_timeout(None)
        .map_err(SubscribeFailure::Transport)?;
    let close = link
        .socket
        .try_clone()
        .map_err(SubscribeFailure::Transport)?;
    let (events, incoming) = flume::bounded::<LinkEvent>(256);
    events
        .send(LinkEvent::Host(Box::new(first)))
        .map_err(|error| SubscribeFailure::Transport(io::Error::other(error)))?;
    let client_id =
        getrandom::u64().map_err(|error| SubscribeFailure::Transport(io::Error::other(error)))?;
    let caps = link.caps.clone();
    let host_start = link.host_start;
    let host_id = link.host_id;
    let mut store = ReplicaTransport {
        request_prefix: format!("mobile-{client_id:016x}"),
        local: false,
        native_commands: true,
        worker_placement: link.caps.iter().any(|cap| cap == "worker_placement"),
        git_diff_scopes: link
            .caps
            .iter()
            .any(|cap| cap == ox_desk_core::host_protocol::GIT_DIFF_SCOPES_CAPABILITY),
        pr_watch: link
            .caps
            .iter()
            .any(|cap| cap == ox_desk_core::host_protocol::PR_WATCH_CAPABILITY),
        project_actions: link
            .caps
            .iter()
            .any(|cap| cap == ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY),
        transcript_search: link
            .caps
            .iter()
            .any(|cap| cap == ox_desk_core::host_protocol::TRANSCRIPT_SEARCH_CAPABILITY),
        quota_resume: link
            .caps
            .iter()
            .any(|cap| cap == ox_desk_core::host_protocol::QUOTA_RESUME_CAPABILITY),
        execution_planner: link
            .caps
            .iter()
            .any(|cap| cap == ox_desk_core::host_protocol::EXECUTION_PLANNER_CAPABILITY),
        memory_freshness: link
            .caps
            .iter()
            .any(|cap| cap == ox_desk_core::host_protocol::MEMORY_FRESHNESS_CAPABILITY),
        portable_task: link
            .caps
            .iter()
            .any(|cap| cap == ox_desk_core::host_protocol::PORTABLE_TASK_CAPABILITY),
        after,
        terminal: false,
    }
    .attach(scope, link.input, link.socket, move |event| {
        let _ = events.send(event);
    })
    .map_err(SubscribeFailure::Transport)?;
    store.set_outbox_dedupe(
        caps.iter()
            .any(|c| c == ox_desk_core::host_protocol::OUTBOX_DEDUPE),
    );
    store.set_host_start(host_start);
    Ok((
        Session {
            store,
            caps,
            host_id,
            host_info: link.host_info,
            socket: close,
        },
        incoming,
    ))
}

pub(crate) enum CatalogEvent {
    Live(Box<LiveCatalogEvent>),
    /// Every event of the snapshot frame before it was sent. Activity's
    /// catalog ignores it; the All hosts overview shows a resumed host's
    /// new list only at this boundary.
    SnapshotComplete,
    /// Every event of a later change to the waiting requests was sent. One
    /// change takes several, and between them none may seem to wait.
    RequestsChanged,
    Disconnected(String),
}

fn send_snapshot(
    sender: &flume::Sender<CatalogEvent>,
    scopes: Vec<ox_desk_core::host_protocol::ScopeState>,
) -> io::Result<()> {
    crate::live_sessions::decode_whole_snapshot(
        scopes,
        |event| send_catalog(sender, event),
        || {
            sender
                .send(CatalogEvent::SnapshotComplete)
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        },
    )
}

fn send_delta(
    sender: &flume::Sender<CatalogEvent>,
    scope: Scope,
    cursor: Cursor,
    changes: Vec<Change>,
) -> io::Result<()> {
    let mut requests = false;
    decode_delta(scope, cursor, changes, |event| {
        requests |= matches!(
            event,
            LiveCatalogEvent::Waiting(..) | LiveCatalogEvent::DraftWaiting(..)
        );
        send_catalog(sender, event)
    })?;
    if requests {
        sender
            .send(CatalogEvent::RequestsChanged)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
    }
    Ok(())
}

/// A closed UI channel is how the screen asks the reader thread to stop.
fn send_catalog(sender: &flume::Sender<CatalogEvent>, event: LiveCatalogEvent) -> io::Result<()> {
    sender
        .send(CatalogEvent::Live(Box::new(event)))
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
}

/// A read-only link that follows the host's live multi-project catalog.
///
/// Dropping it shuts the socket down, which wakes the reader thread even while
/// it waits on an idle stream. The reader also stops as soon as its bounded
/// channel has no receiver.
pub(crate) struct CatalogWatch {
    pub(crate) host_id: Option<String>,
    socket: UnixStream,
    events: Receiver<CatalogEvent>,
}

impl CatalogWatch {
    pub(crate) fn events(&self) -> Receiver<CatalogEvent> {
        self.events.clone()
    }
}

impl Drop for CatalogWatch {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// Follow `Client::WatchCatalog` on its own authenticated link.
///
/// The host answers with a snapshot once. That frame is read under the
/// handshake's timeout; only a successful snapshot clears it for the idle
/// stream. There is no polling and no reconnection here: the caller decides
/// when to retry.
pub(crate) fn watch_catalog(client: PairedClient) -> io::Result<CatalogWatch> {
    let mut link = Link::open(&client)?;
    let scopes = catalog_snapshot(&mut link)?;
    // The watch answers only the snapshot above, then stays idle.
    link.socket.set_read_timeout(None)?;
    let (sender, events) = flume::bounded::<CatalogEvent>(256);
    let mut input = link.input;
    thread::Builder::new()
        .name("ox-mobile-catalog".into())
        .spawn(move || {
            // The UI consumes this channel as soon as `watch_catalog` returns,
            // so the snapshot can be decoded here without blocking the caller.
            if send_snapshot(&sender, scopes).is_err() {
                return;
            }
            loop {
                let result = match read_frame(&mut input) {
                    Ok(Server::Snapshot { scopes, .. }) => send_snapshot(&sender, scopes),
                    Ok(Server::Delta {
                        scope,
                        changes,
                        cursor,
                    }) => send_delta(&sender, scope, cursor, changes),
                    Ok(Server::Error { message, .. }) => {
                        let _ = sender.send(CatalogEvent::Disconnected(message));
                        break;
                    }
                    Ok(_) => Ok(()),
                    Err(error) => {
                        let _ = sender.send(CatalogEvent::Disconnected(error.to_string()));
                        break;
                    }
                };
                if result.is_err() {
                    break;
                }
            }
        })
        .map_err(io::Error::other)?;
    Ok(CatalogWatch {
        host_id: link.host_id,
        socket: link.socket,
        events,
    })
}

fn catalog_snapshot(link: &mut Link) -> io::Result<Vec<ScopeState>> {
    if !link.caps.iter().any(|cap| cap == "live_catalog") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Update OX on the host to list sessions across projects.",
        ));
    }
    write_frame(&mut link.socket, &Client::WatchCatalog)?;
    let first = read_frame(&mut link.input)?;
    match first {
        Server::Snapshot { scopes, .. } => Ok(scopes),
        Server::Error { message, .. } => Err(io::Error::other(message)),
        _ => Err(io::Error::other(
            "This host did not send the live session list.",
        )),
    }
}

/// What the hosts screen shows of one host, over its read link: a few hundred
/// bytes where the catalog snapshot it replaces was over a megabyte.
pub(crate) fn fleet_summary(
    client: &PairedClient,
) -> io::Result<ox_desk_core::host_protocol::FleetSummary> {
    read(client, true, fleet_summary_on)
}

fn fleet_summary_on(
    link: &read_link::ReadLink<Hello>,
) -> io::Result<ox_desk_core::host_protocol::FleetSummary> {
    use ox_desk_core::host_protocol::FLEET_SUMMARY_VERSION;
    if link.hello.version < FLEET_SUMMARY_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            crate::host_status::version_mismatch(link.hello.version, VERSION),
        ));
    }
    let id = request_id("mobile-fleet")?;
    link.request(
        &Client::FleetSummary { id: id.clone() },
        &id,
        |frame| match frame {
            Server::FleetSummary { summary, .. } => Some(Ok(summary)),
            Server::Error { message, .. } => Some(Err(io::Error::other(message))),
            _ => None,
        },
    )
}

pub(crate) fn paired_read_client(pairing: &str) -> io::Result<PairedClient> {
    let credential = crate::credentials::credential(pairing)?;
    paired_client(&credential).map(|(_, client)| client)
}

/// The host's subscription usage overview, and whether it came from a host too old
/// to give more than its bare limit windows, after the host read its stock clients
/// again because a person asked (it bounds how often). The answer names no request,
/// so it is read on a socket of its own.
pub(crate) fn subscription_usage(
    client: &PairedClient,
) -> io::Result<(ox_desk_core::usage::overview::SubscriptionUsage, bool)> {
    let force = true;
    use ox_desk_core::usage::overview;
    let mut link = Link::open(client)?;
    if !link.caps.iter().any(|cap| cap == overview::CAPABILITY) {
        let limits = link
            .host_info
            .map(|host| host.subscription_limits)
            .unwrap_or_default();
        return Ok((overview::from_limits(&limits), true));
    }
    write_frame(
        &mut link.socket,
        &Client::RefreshSubscriptionUsage { force },
    )?;
    // A read asks each stock client in turn, which the host bounds at 25 s.
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        match read_frame_until(&mut link, deadline)? {
            Server::HostStatus { host } => {
                return Ok((host.subscription_usage.unwrap_or_default(), false));
            }
            Server::Error { message, .. } => return Err(io::Error::other(message)),
            _ => {}
        }
    }
}

/// The host's name, versions and running workers, the last read now from its
/// fleet summary.
pub(crate) fn host_connection(client: PairedClient) -> io::Result<ConnectionOverview> {
    read(&client, true, |link| {
        let summary = fleet_summary_on(link)?;
        Ok(link.hello.overview.clone().with_workers(
            summary
                .resources
                .as_ref()
                .map(|resources| resources.running_workers),
        ))
    })
}

/// Discover other paired hosts that advertise `remote_handoff` and hold a
/// checkout matching `source_repository`.
pub(crate) fn discover_handoff_destinations(
    source_repository: &str,
    current_pairing: Option<&str>,
    hosts: &[PairedHost],
) -> Vec<crate::handoff::RemoteDestination> {
    // Every host at once, each over its read link: the slowest host sets the wait.
    let mut matches: Vec<_> = thread::scope(|scope| {
        let reads: Vec<_> = hosts
            .iter()
            .filter(|host| !host.legacy && current_pairing != Some(host.pairing.as_str()))
            .map(|host| scope.spawn(move || handoff_destinations(source_repository, host)))
            .collect();
        reads
            .into_iter()
            .flat_map(|read| read.join().unwrap_or_default())
            .collect()
    });
    matches.sort_by(|a, b| {
        (&a.host_name, &a.host_id, &a.project).cmp(&(&b.host_name, &b.host_id, &b.project))
    });
    matches
}

/// The checkouts of `source_repository` on one paired host that advertises
/// `remote_handoff`, or none when it cannot be read.
fn handoff_destinations(
    source_repository: &str,
    host: &PairedHost,
) -> Vec<crate::handoff::RemoteDestination> {
    let Ok(client) = paired_read_client(&host.pairing) else {
        return Vec::new();
    };
    let directory = read(&client, true, |link| {
        let hello = &link.hello;
        if !hello.caps.iter().any(|cap| cap == "remote_handoff")
            || !hello.caps.iter().any(|cap| cap == "project_directory")
        {
            return Ok(None);
        }
        let Some(host_id) = hello.host_id.clone() else {
            return Ok(None);
        };
        let id = request_id("mobile-handoff-dir")?;
        let frame = Client::Discover {
            id: id.clone(),
            projects: Some(ProjectQuery::List),
        };
        let directory = link.request(&frame, &id, |frame| match frame {
            Server::DiscoveredEnd { directory, .. } => Some(Ok(directory)),
            Server::Error { .. } => Some(Ok(None)),
            _ => None,
        })?;
        Ok(directory.map(|directory| (host_id, hello.directory.host_name.clone(), directory)))
    });
    let Ok(Some((host_id, host_name, directory))) = directory else {
        return Vec::new();
    };
    let host_name = host_name
        .or_else(|| host.name.clone())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| host.origin.clone());
    directory
        .checkouts
        .into_iter()
        .filter(|c| c.repository.as_deref() == Some(source_repository))
        .map(|checkout| crate::handoff::RemoteDestination {
            pairing: host.pairing.clone(),
            origin: host.origin.clone(),
            host_id: host_id.clone(),
            host_name: host_name.clone(),
            project: checkout.path,
            repository: source_repository.to_owned(),
            routes: directory.routes.clone(),
        })
        .collect()
}

#[derive(Default)]
struct BrokerControl {
    paused: bool,
    stopped: bool,
}

/// Background watch that registers this phone as the history broker on a
/// paired host (`Client::WatchHandoffReads`) and answers
/// `Server::RelayHandoffRead` frames by fetching omitted source pages from the
/// originating paired host.
///
/// Dropping this handle stops the watcher and shuts down its active socket.
pub(crate) struct HandoffBroker {
    control: Arc<(Mutex<BrokerControl>, Condvar)>,
    socket: Arc<Mutex<Option<UnixStream>>>,
}

impl HandoffBroker {
    pub(crate) fn start(client: PairedClient) -> Self {
        let control = Arc::new((Mutex::new(BrokerControl::default()), Condvar::new()));
        let socket: Arc<Mutex<Option<UnixStream>>> = Arc::new(Mutex::new(None));
        let thread_control = Arc::clone(&control);
        let thread_socket = Arc::clone(&socket);
        let _ = thread::Builder::new()
            .name("ox-mobile-handoff-broker".into())
            .spawn(move || run_handoff_broker(client, thread_control, thread_socket));
        Self { control, socket }
    }

    pub(crate) fn pause(&self) {
        let (lock, cv) = &*self.control;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !state.paused {
            state.paused = true;
            cv.notify_all();
        }
        drop(state);
        if let Ok(mut guard) = self.socket.lock()
            && let Some(socket) = guard.take()
        {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    pub(crate) fn resume(&self) {
        let (lock, cv) = &*self.control;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if state.paused {
            state.paused = false;
            cv.notify_all();
        }
    }
}

/// Read persisted handoff receipts on disk and start history brokers for any
/// recipient pairings not yet present in `existing`.
pub(crate) fn sync_handoff_brokers(
    existing: std::collections::BTreeSet<String>,
) -> (
    std::collections::BTreeSet<String>,
    Vec<(String, HandoffBroker)>,
) {
    let Ok(dir) = crate::storage::directory() else {
        return (std::collections::BTreeSet::new(), Vec::new());
    };
    let receipt_hosts = crate::handoff_history::recipient_pairings(&dir);
    let mut started = Vec::new();
    for pairing in &receipt_hosts {
        if existing.contains(pairing) {
            continue;
        }
        if let Ok(client) = paired_read_client(pairing) {
            started.push((pairing.clone(), HandoffBroker::start(client)));
        }
    }
    (receipt_hosts, started)
}

impl Drop for HandoffBroker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.control;
        {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            state.stopped = true;
            cv.notify_all();
        }
        if let Ok(mut guard) = self.socket.lock()
            && let Some(socket) = guard.take()
        {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

/// Block until `control` is active (not paused), returning `false` when stopped.
fn wait_until_active(control: &(Mutex<BrokerControl>, Condvar)) -> bool {
    let (lock, cv) = control;
    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
    while state.paused && !state.stopped {
        state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
    }
    !state.stopped
}

/// Sleep for `duration` unless `control` is stopped or paused (returning `true`
/// when stopped).
fn wait_backoff(control: &(Mutex<BrokerControl>, Condvar), duration: Duration) -> bool {
    let (lock, cv) = control;
    let deadline = Instant::now() + duration;
    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
    while !state.stopped && !state.paused {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        let (next, _) = cv
            .wait_timeout(state, remaining)
            .unwrap_or_else(|e| e.into_inner());
        state = next;
    }
    state.stopped
}

fn broker_inactive(control: &(Mutex<BrokerControl>, Condvar)) -> bool {
    let state = control.0.lock().unwrap_or_else(|e| e.into_inner());
    state.stopped || state.paused
}

fn run_handoff_broker(
    client: PairedClient,
    control: Arc<(Mutex<BrokerControl>, Condvar)>,
    active_socket: Arc<Mutex<Option<UnixStream>>>,
) {
    let mut backoff = Duration::from_secs(2);
    while wait_until_active(&control) {
        let connected = match Link::open(&client) {
            Ok(mut link) => {
                if !link.caps.iter().any(|cap| cap == "handoff_history") {
                    return;
                }
                let proof = match crate::storage::directory().and_then(|dir| {
                    let key = crate::handoff_history::broker_key(&dir, client.local_pairing_id())?;
                    let _ = crate::storage::protect(&crate::handoff_history::broker_key_path(
                        &dir,
                        client.local_pairing_id(),
                    ));
                    Ok(key)
                }) {
                    Ok(proof) => proof,
                    Err(_) => {
                        if wait_backoff(&control, backoff) {
                            return;
                        }
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                        continue;
                    }
                };
                if write_frame(&mut link.socket, &Client::WatchHandoffReads { proof }).is_err()
                    || link.socket.set_read_timeout(None).is_err()
                {
                    false
                } else {
                    let handle = match link.socket.try_clone() {
                        Ok(handle) => handle,
                        Err(_) => {
                            if wait_backoff(&control, backoff) {
                                return;
                            }
                            continue;
                        }
                    };
                    {
                        let mut guard = active_socket.lock().unwrap_or_else(|e| e.into_inner());
                        if broker_inactive(&control) {
                            let _ = handle.shutdown(Shutdown::Both);
                            if control.0.lock().unwrap_or_else(|e| e.into_inner()).stopped {
                                return;
                            }
                            continue;
                        }
                        *guard = Some(handle);
                    }
                    backoff = Duration::from_secs(2);
                    let writer = Arc::new(Mutex::new(link.socket));
                    let mut input = link.input;
                    while !broker_inactive(&control) {
                        match read_frame(&mut input) {
                            Ok(Server::RelayHandoffRead {
                                token,
                                transfer,
                                target_host,
                                page,
                            }) => {
                                if relay_handoff_read(
                                    Arc::clone(&writer),
                                    client.clone(),
                                    token,
                                    target_host,
                                    transfer,
                                    page,
                                )
                                .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                    if let Ok(mut guard) = active_socket.lock() {
                        *guard = None;
                    }
                    true
                }
            }
            Err(_) => false,
        };
        if broker_inactive(&control) {
            if control.0.lock().unwrap_or_else(|e| e.into_inner()).stopped {
                return;
            }
            backoff = Duration::from_secs(2);
            continue;
        }
        if !connected {
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
        if wait_backoff(&control, backoff) {
            return;
        }
    }
}

struct HandoffReadWork {
    writer: Arc<Mutex<UnixStream>>,
    recipient: PairedClient,
    token: String,
    target_host: String,
    transfer: String,
    page: ox_desk_core::host_protocol::HandoffPage,
}

impl HandoffReadWork {
    fn reply(self, result: Result<serde_json::Value, String>) -> io::Result<()> {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        write_frame(
            &mut *guard,
            &Client::FinishHandoffRead {
                token: self.token,
                result,
            },
        )
    }
}

fn relay_handoff_read(
    writer: Arc<Mutex<UnixStream>>,
    recipient: PairedClient,
    token: String,
    target_host: String,
    transfer: String,
    page: ox_desk_core::host_protocol::HandoffPage,
) -> io::Result<()> {
    static QUEUE: LazyLock<flume::Sender<HandoffReadWork>> = LazyLock::new(|| {
        let (queue, rx) = flume::bounded::<HandoffReadWork>(32);
        for _ in 0..4 {
            let rx = rx.clone();
            let _ = thread::Builder::new()
                .name("ox-mobile-handoff-read".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        let result = read_handoff_page(
                            &job.recipient,
                            &job.target_host,
                            &job.transfer,
                            job.page.clone(),
                        )
                        .map_err(|err| {
                            if err.kind() == io::ErrorKind::NotFound {
                                String::new()
                            } else {
                                err.to_string()
                            }
                        });
                        let _ = job.reply(result);
                    }
                });
        }
        queue
    });
    if let Err(err) = QUEUE.try_send(HandoffReadWork {
        writer,
        recipient,
        token,
        target_host,
        transfer,
        page,
    }) {
        return err.into_inner().reply(Err(
            "Other conversation reads are still loading. Retry shortly.".into(),
        ));
    }
    Ok(())
}

fn read_handoff_page(
    recipient: &PairedClient,
    target_host: &str,
    transfer: &str,
    page: ox_desk_core::host_protocol::HandoffPage,
) -> io::Result<serde_json::Value> {
    let dir = crate::storage::directory()?;
    let mut recipient_identity = recipient.local_pairing_id().to_owned();
    let mut transfer = transfer.to_owned();
    let mut target_host = target_host.to_owned();
    let mut page = page;
    for _ in 0..32 {
        let saved = crate::handoff_history::load_receipt(
            &dir,
            &transfer,
            &target_host,
            &recipient_identity,
        )?;
        let sender_client = paired_read_client(&saved.sender_pairing).map_err(|_| {
            io::Error::other("The original source host is no longer paired with this phone.")
        })?;
        if sender_client.local_pairing_id() != saved.sender.device {
            return Err(io::Error::other(
                "The original source host is no longer paired with this phone.",
            ));
        }
        let mut sender_link = Link::open(&sender_client)
            .map_err(|err| io::Error::other(format!("Could not reach the source host: {err}")))?;
        if sender_link.host_id.as_deref() != Some(saved.sender.host.as_str()) {
            return Err(io::Error::other(
                "The original source host identity has changed.",
            ));
        }
        if !sender_link.caps.iter().any(|cap| cap == "handoff_history") {
            return Err(io::Error::other(
                "Update the source host to read the original conversation.",
            ));
        }
        let broker = crate::handoff_history::broker_key(&dir, sender_client.local_pairing_id())?;
        let _ = crate::storage::protect(&crate::handoff_history::broker_key_path(
            &dir,
            sender_client.local_pairing_id(),
        ));
        let result = handoff_call(
            &mut sender_link,
            Client::ReadHandoffPage {
                id: "history".into(),
                broker: Some(broker),
                source_host: saved.sender.host.clone(),
                target_host: target_host.clone(),
                scope: saved.scope,
                transfer,
                page: page.clone(),
            },
            "history",
            || {},
        )?;
        let Some(next) = result["next_transfer"].as_str() else {
            return Ok(result);
        };
        transfer = next.to_owned();
        target_host = saved.sender.host;
        recipient_identity = sender_client.local_pairing_id().to_owned();
        page.ancestor = serde_json::from_value(result["ancestor"].clone())?;
    }
    Err(io::Error::other(
        "The handoff chain exceeds the history traversal limit.",
    ))
}

fn handoff_call(
    link: &mut Link,
    request: Client,
    key: &str,
    mut on_approval: impl FnMut(),
) -> io::Result<serde_json::Value> {
    if !request.supported_by(link.version) {
        return Err(io::Error::other(
            "Update this host to use Antigravity handoffs.",
        ));
    }
    let timeout = if key == "history" { 60 } else { 300 };
    let mut deadline = Some(Instant::now() + Duration::from_secs(timeout));
    link.socket
        .set_read_timeout(Some(Duration::from_secs(timeout)))?;
    write_frame(&mut link.socket, &request)?;
    loop {
        let frame = match deadline {
            Some(until) => read_frame_until(link, until)?,
            None => read_frame(&mut link.input)?,
        };
        match frame {
            Server::WorkerReply {
                id,
                result: Some(result),
                ..
            } if id == key => {
                if key == "receive-handoff" && result["awaiting_approval"] == true {
                    deadline = None;
                    link.socket.set_read_timeout(None)?;
                    on_approval();
                } else {
                    return Ok(result);
                }
            }
            Server::WorkerReply {
                id,
                error: Some(error),
                ..
            } if id == key => return Err(io::Error::other(error)),
            Server::Error { id, message } if id.as_deref().is_none_or(|id| id == key) => {
                return Err(io::Error::other(message));
            }
            _ => {}
        }
    }
}

/// Execute `InspectHandoffTarget` → `PrepareRemoteHandoff` →
/// `ReceiveRemoteHandoff` from this phone, matching Desktop's cross-host
/// handoff protocol (including persisted `PendingTransfer` deduplication and
/// history-broker receipts) and reporting phase transitions as they happen.
pub(crate) fn execute_remote_handoff(
    source_pairing: String,
    source_client: PairedClient,
    source_scope: Scope,
    start: HandoffStart,
    dest: crate::handoff::RemoteDestination,
    phases: flume::Sender<crate::handoff::RemotePhase>,
) -> io::Result<(Scope, String, HandoffBroker)> {
    let mut phase = crate::handoff::RemotePhase::default();
    phase.begin();
    let _ = phases.send(phase);

    let target_scope = Scope {
        project: dest.project.clone(),
        route: start.route(),
    };
    let target_client = paired_read_client(&dest.pairing)?;
    let dir = crate::storage::directory()?;
    let pending_key = crate::handoff_history::pending_transfer_key(
        source_client.local_pairing_id(),
        target_client.local_pairing_id(),
        &source_scope,
        &start,
        &dest.host_id,
        &target_scope,
    )?;
    let pending = crate::handoff_history::PendingTransfer::reserve(&dir, &pending_key)?;
    let _ = crate::storage::protect(pending.path());
    let transfer_id = pending.id().to_owned();

    let mut target_link = Link::open(&target_client)?;
    if !target_link.caps.iter().any(|cap| cap == "remote_handoff") {
        return Err(io::Error::other(
            "Update the destination host to use cross-host handoffs.",
        ));
    }
    let inspect_reply = handoff_call(
        &mut target_link,
        Client::InspectHandoffTarget {
            id: transfer_id.clone(),
            scope: target_scope.clone(),
        },
        &transfer_id,
        || {},
    )?;
    let inspect =
        crate::handoff::parse_inspect_reply(&inspect_reply, &dest.host_id, &dest.repository)
            .map_err(io::Error::other)?;
    let window = match &inspect {
        crate::handoff::InspectOutcome::Ready { window } => *window,
        crate::handoff::InspectOutcome::Recovered(_) => None,
    };
    let recovered = phase.on_inspected(inspect);
    let _ = phases.send(phase);
    if let Some(session) = recovered {
        let _ = pending.finish();
        let broker = HandoffBroker::start(target_client);
        return Ok((target_scope, session, broker));
    }

    let mut source_link = Link::open(&source_client)?;
    if !source_link.caps.iter().any(|cap| cap == "remote_handoff") {
        return Err(io::Error::other(
            "Update this host to use cross-host handoffs.",
        ));
    }
    let prepare_reply = handoff_call(
        &mut source_link,
        Client::PrepareRemoteHandoff {
            id: transfer_id.clone(),
            scope: source_scope,
            start,
            target_host: dest.host_id.clone(),
            window,
        },
        &transfer_id,
        || {},
    )?;
    let mut packet: HandoffTransfer =
        serde_json::from_value(prepare_reply).map_err(io::Error::other)?;
    crate::handoff::validate_transfer_packet(
        &packet,
        &transfer_id,
        &dest.host_id,
        &target_scope.route,
        &dest.repository,
    )
    .map_err(io::Error::other)?;
    if !ox_desk_core::host_protocol::project_handoff_transfer(target_link.version, &mut packet) {
        return Err(io::Error::other(
            "Update the destination host to use Antigravity handoffs.",
        ));
    }
    packet.source.history_broker = Some(crate::handoff_history::binding(
        &dir,
        target_client.local_pairing_id(),
    )?);
    let _ = crate::storage::protect(&crate::handoff_history::broker_key_path(
        &dir,
        target_client.local_pairing_id(),
    ));
    let receipt = crate::handoff_history::record(
        &dir,
        &source_pairing,
        source_client.local_pairing_id(),
        &dest.pairing,
        target_client.local_pairing_id(),
        source_link.host_id.as_deref(),
        &packet,
    )?;
    let _ = crate::storage::protect(&receipt);

    // Register as the destination's history broker before delivering the
    // packet so immediate `read_ox_thread` calls succeed.
    let dest_broker = HandoffBroker::start(target_client);

    phase.on_prepared();
    let _ = phases.send(phase);

    let receive_reply = match handoff_call(
        &mut target_link,
        Client::ReceiveRemoteHandoff {
            id: "receive-handoff".into(),
            scope: target_scope.clone(),
            packet: Box::new(packet),
        },
        "receive-handoff",
        || {
            let mut awaiting = phase;
            let _ = awaiting.on_receive(crate::handoff::ReceiveOutcome::AwaitingApproval);
            let _ = phases.send(awaiting);
        },
    ) {
        Ok(reply) => reply,
        Err(error) if error.kind() == io::ErrorKind::Other => {
            let _ = std::fs::remove_file(receipt);
            let _ = pending.finish();
            return Err(error);
        }
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "{} may already have started the handoff. Retry the same request to reconnect. {error}",
                    dest.host_name
                ),
            ));
        }
    };
    let outcome = crate::handoff::parse_receive_reply(&receive_reply).map_err(io::Error::other)?;
    let started = phase.on_receive(outcome);
    let _ = phases.send(phase);
    match started {
        Some(session) => {
            let _ = pending.finish();
            Ok((target_scope, session, dest_broker))
        }
        None => Err(io::Error::other(
            "The receiving host is waiting for approval.",
        )),
    }
}

/// Subscribe to a newly created cross-host handoff thread on its destination
/// paired host, verifying the host identity before switching.
pub(crate) fn subscribe_remote_handoff(
    pairing: &str,
    origin: &str,
    host_id: &str,
    scope: &Scope,
) -> io::Result<VerifiedSession> {
    let credential = crate::credentials::credential(pairing)?;
    if credential.origin() != origin {
        return Err(io::Error::other(
            "The destination host pairing changed. Open it from Hosts.",
        ));
    }
    let (_, client) = paired_client(&credential)?;
    let link = Link::open(&client)?;
    if link.host_id.as_deref() != Some(host_id) {
        return Err(io::Error::other(
            "The destination host identity changed. Open it from Hosts.",
        ));
    }
    let directory = link.directory.clone();
    let session = subscribe_link(link, scope.clone(), None)?;
    Ok(VerifiedSession {
        session,
        client,
        directory,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead as _, BufReader, Write as _},
        net::Shutdown,
        os::unix::net::UnixStream,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    #[test]
    fn mobile_run_project_action_never_auto_retries_after_dropped_or_timed_out_reply() {
        let project = PathBuf::from("/work/mobile-repo");
        for drop_connection in [true, false] {
            let pool = read_link::Pool::<Hello>::new();
            let action_executions = Arc::new(AtomicUsize::new(0));
            let opened = Arc::new(AtomicUsize::new(0));
            let proj_for_open = project.clone();
            let exec_for_open = Arc::clone(&action_executions);
            let opened_for_open = Arc::clone(&opened);

            let open = move || {
                let conn_num = opened_for_open.fetch_add(1, Ordering::SeqCst) + 1;
                let exec = Arc::clone(&exec_for_open);
                let proj = proj_for_open.clone();
                let (client, host_sock) = UnixStream::pair().unwrap();
                thread::spawn(move || {
                    let input = BufReader::new(host_sock.try_clone().unwrap());
                    let mut out = host_sock;
                    for line in input.lines() {
                        let Ok(line) = line else { break };
                        let Ok(frame) = serde_json::from_str::<Client>(&line) else {
                            continue;
                        };
                        match frame {
                            Client::Worktrees { id, .. } => {
                                let mut buf = serde_json::to_vec(&Server::Worktrees {
                                    id,
                                    worktrees: Vec::new(),
                                })
                                .unwrap();
                                buf.push(b'\n');
                                let _ = out.write_all(&buf);
                            }
                            Client::RunProjectAction { id, action, .. } => {
                                exec.fetch_add(1, Ordering::SeqCst);
                                if conn_num == 1 {
                                    if drop_connection {
                                        let _ = out.shutdown(Shutdown::Both);
                                        break;
                                    }
                                    continue;
                                }
                                let mut buf = serde_json::to_vec(&Server::ProjectActionResult {
                                    id,
                                    project: proj.clone(),
                                    action,
                                    outcome:
                                        ox_desk_core::host_protocol::ProjectActionOutcome::Completed {
                                            exit_code: Some(0),
                                            output: None,
                                            host: None,
                                            duration_ms: 1,
                                        },
                                })
                                .unwrap();
                                buf.push(b'\n');
                                let _ = out.write_all(&buf);
                            }
                            _ => {}
                        }
                    }
                });
                let input = BufReader::new(client.try_clone().unwrap());
                read_link::ReadLink::start(
                    client,
                    input,
                    Hello {
                        caps: vec![ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY.into()],
                        version: ox_desk_core::host_protocol::VERSION,
                        directory: Directory {
                            projects: vec![proj_for_open.clone()],
                            ..Directory::default()
                        },
                        overview: ConnectionOverview::default(),
                        host_id: Some("host-1".into()),
                    },
                )
            };

            // Warm the pooled read link first so `RunProjectAction` runs on a reused link.
            run_project_on_pool(&pool, "mobile-host", &project, true, &open, |link| {
                link.request(
                    &Client::Worktrees {
                        id: "warm".into(),
                        project: project.clone(),
                    },
                    "warm",
                    |frame| match frame {
                        Server::Worktrees { .. } => Some(Ok(())),
                        _ => None,
                    },
                )
            })
            .unwrap();
            assert_eq!(opened.load(Ordering::SeqCst), 1);

            let err = run_project_action_on_pool(
                &pool,
                "mobile-host",
                &open,
                project.clone(),
                None,
                "deploy".into(),
                false,
                None,
                Duration::from_millis(120),
            )
            .unwrap_err();

            assert_eq!(
                action_executions.load(Ordering::SeqCst),
                1,
                "mobile RunProjectAction must NEVER auto-retry after lost reply (drop_connection={drop_connection})"
            );
            assert_eq!(opened.load(Ordering::SeqCst), 1);
            assert!(
                err.to_string().contains("uncertain"),
                "expected explicit uncertain-outcome error, got: {err}"
            );
        }
    }
}
