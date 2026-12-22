//! Provider sign-ins that outlive the socket that started them.
//!
//! The provider's page opens in another app, and a phone suspends OX while it
//! is in front. The sign-in therefore stays with the paired device that began
//! it. That device can attach again by ID until the lease runs out. A sign-in
//! is never listed with the shells, and no other device can reach it.
use super::{App, Grant, Session, allowed};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

/// Long enough to find a password and a second factor. ChatGPT's own device
/// code is valid for 15 minutes and Claude's page for about as long.
const LEASE: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Default)]
pub(super) struct Logins(Arc<Mutex<BTreeMap<String, Arc<Login>>>>);

pub(super) struct Login {
    pub(super) id: String,
    owner: Grant,
    pub(super) session: Arc<Session>,
    /// Counts attachments. The lease belongs to the newest one, so a dead
    /// socket noticed late cannot end a sign-in its device has reattached.
    attachments: watch::Sender<u64>,
}

impl Logins {
    /// Keep a sign-in for its device, ending the one that device kept before.
    pub(super) fn keep(&self, owner: &Grant, session: Arc<Session>) -> Arc<Login> {
        let login = Arc::new(Login {
            id: crate::state::random(),
            owner: owner.clone(),
            session,
            attachments: watch::channel(0).0,
        });
        let mut logins = self.0.lock().unwrap();
        logins.retain(|_, earlier| {
            let replaced = earlier.belongs_to(owner);
            if replaced {
                earlier.session.close();
            }
            !replaced
        });
        logins.insert(login.id.clone(), login.clone());
        login
    }

    /// A sign-in stays available after its process exits: the provider can
    /// finish while the phone is away, and the device still needs the result.
    pub(super) fn get(&self, id: &str, grant: &Grant) -> Option<Arc<Login>> {
        self.0
            .lock()
            .unwrap()
            .get(id)
            .filter(|login| login.belongs_to(grant))
            .cloned()
    }

    pub(super) fn end(&self, login: &Login) {
        login.session.close();
        self.0.lock().unwrap().remove(&login.id);
    }

    /// Hold a detached sign-in until its device returns, the lease runs out or
    /// the device loses terminal access.
    pub(super) fn detach(&self, app: &App, login: Arc<Login>, attachment: u64) {
        self.detach_for(app, login, attachment, LEASE);
    }

    fn detach_for(&self, app: &App, login: Arc<Login>, attachment: u64, lease: Duration) {
        let (logins, app) = (self.clone(), app.clone());
        let mut attachments = login.attachments.subscribe();
        let mut revoked = app.state.lock().unwrap().changed.subscribe();
        tokio::spawn(async move {
            let expired = tokio::time::sleep(lease);
            tokio::pin!(expired);
            while allowed(&app, &login.owner) {
                if *attachments.borrow_and_update() != attachment {
                    return;
                }
                tokio::select! {
                    _ = &mut expired => break,
                    _ = attachments.changed() => {}
                    changed = revoked.changed() => if changed.is_err() { break; },
                }
            }
            logins.end(&login);
        });
    }
}

impl Login {
    fn belongs_to(&self, grant: &Grant) -> bool {
        matches!((&self.owner, grant), (Some((owner, _)), Some((device, _))) if owner == device)
    }

    /// Record a new attachment and return its number for [`Logins::detach`].
    pub(super) fn attached(&self) -> u64 {
        let mut attachment = 0;
        self.attachments.send_modify(|count| {
            *count += 1;
            attachment = *count;
        });
        attachment
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_pty::{Terminal, TerminalCommand};

    fn session(directory: &std::path::Path) -> Arc<Session> {
        let (pty, screen, _events) = Terminal::start(
            directory.into(),
            TerminalCommand {
                program: "/bin/cat".into(),
                args: vec![],
            },
            Box::new(|| Ok(())),
            (24, 80),
        )
        .unwrap();
        Arc::new(Session::new(
            None,
            pty,
            screen,
            super::super::effects::Effects::default(),
        ))
    }

    fn running(session: &Session) -> bool {
        session.pty.lock().unwrap().is_some()
    }

    async fn ended(session: &Session) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while running(session) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn only_the_device_that_started_a_login_can_find_it() {
        let (_directory, path, _app) = super::super::tests::app();
        let logins = Logins::default();
        let phone = Some(("phone".to_owned(), 1));
        let login = logins.keep(&phone, session(&path));
        // A renewed grant is the same device.
        assert!(
            logins
                .get(&login.id, &Some(("phone".to_owned(), 2)))
                .is_some()
        );
        assert!(
            logins
                .get(&login.id, &Some(("tablet".to_owned(), 1)))
                .is_none()
        );
        assert!(logins.get(&login.id, &None).is_none());
    }

    #[tokio::test]
    async fn a_new_login_replaces_only_that_devices_earlier_one() {
        let (_directory, path, _app) = super::super::tests::app();
        let logins = Logins::default();
        let phone = Some(("phone".to_owned(), 1));
        let first = logins.keep(&phone, session(&path));
        let other = logins.keep(&Some(("tablet".to_owned(), 1)), session(&path));
        let second = logins.keep(&phone, session(&path));
        assert!(!running(&first.session));
        assert!(running(&other.session));
        assert!(running(&second.session));
        assert!(logins.get(&first.id, &phone).is_none());
    }

    #[tokio::test]
    async fn a_late_detach_leaves_the_newer_attachment_alone() {
        let (_directory, path, app) = super::super::tests::app();
        let logins = Logins::default();
        // The owner of this machine has no grant that could be revoked.
        let login = logins.keep(&None, session(&path));
        let dead_socket = login.attached();
        let current = login.attached();
        logins.detach_for(&app, login.clone(), dead_socket, Duration::ZERO);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(running(&login.session));
        logins.detach_for(&app, login.clone(), current, Duration::ZERO);
        ended(&login.session).await;
    }

    #[tokio::test]
    async fn losing_terminal_access_ends_a_detached_login() {
        let (_directory, path, app) = super::super::tests::app();
        let logins = Logins::default();
        let login = logins.keep(&Some(("unpaired".to_owned(), 1)), session(&path));
        let attachment = login.attached();
        logins.detach(&app, login.clone(), attachment);
        ended(&login.session).await;
    }
}
