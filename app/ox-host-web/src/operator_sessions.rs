//! Owns the PTY and any native handoff until the supervisor reaps the process.
use super::super::operator_handoff::Lease;
use crate::terminal_protocol::{TerminalSession, WireViewport};
use ox_pty::{Outcome, Screen, Terminal};
use ox_terminal_grid::{Grid, RowDelta, ViewportUpdate};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, atomic::AtomicBool},
};
use tokio::sync::watch;

#[derive(Clone, Default)]
pub(crate) struct Registry {
    sessions: Arc<Mutex<BTreeMap<String, Arc<Session>>>>,
    pub(super) logins: super::logins::Logins,
}

pub(super) struct Session {
    pub(super) info: Option<TerminalSession>,
    pub(super) pty: Mutex<Option<Arc<Terminal>>>,
    pub(super) input: Arc<tokio::sync::Mutex<()>>,
    pub(super) interrupted_paste: Mutex<Option<Vec<u8>>>,
    pub(super) scrolled: AtomicBool,
    pub(super) screen: Arc<Mutex<Screen>>,
    pub(super) changed: watch::Sender<()>,
    pub(super) effects: super::effects::Effects,
    viewport: Mutex<Viewport>,
}

impl Session {
    pub(super) fn new(
        info: Option<TerminalSession>,
        pty: Terminal,
        screen: Arc<Mutex<Screen>>,
        effects: super::effects::Effects,
    ) -> Self {
        Self {
            info,
            pty: Mutex::new(Some(Arc::new(pty))),
            input: Arc::default(),
            interrupted_paste: Mutex::default(),
            scrolled: AtomicBool::default(),
            screen,
            changed: watch::channel(()).0,
            viewport: Mutex::default(),
            effects,
        }
    }

    pub(super) fn close(&self) {
        self.pty.lock().unwrap().take();
    }

    /// Publishes the screen and its outcome together. Returns whether the
    /// published viewport carries the outcome, so its subscribers will see
    /// the exit.
    pub(super) fn refresh(&self) -> bool {
        let mut screen = self.screen.lock().unwrap();
        let mut viewport = self.viewport.lock().unwrap();
        viewport.outcome.clone_from(&screen.outcome);
        if screen.started() {
            let needs_snapshot = viewport.grid.is_none();
            if let Ok(update) = screen.viewport_update(needs_snapshot) {
                let echo = screen.echo;
                let captured = screen.take_captured_line();
                viewport.publish(update, echo, captured);
            }
        }
        let finished = viewport.outcome.is_some();
        self.changed.send_replace(());
        finished
    }

    pub(super) fn viewport(
        &self,
        last: &mut Option<u64>,
        sequence: &mut u64,
    ) -> (Option<WireViewport>, Option<Outcome>) {
        let viewport = self.viewport.lock().unwrap();
        let update = viewport.frame(*last).and_then(|(update, login_url)| {
            *sequence = sequence.checked_add(1)?;
            *last = Some(viewport.revision);
            Some(WireViewport {
                sequence: *sequence,
                update,
                echo: viewport.echo,
                login_url,
            })
        });
        (update, viewport.outcome.clone())
    }

    pub(super) fn command_output(
        &self,
        last: Option<u64>,
        row: u16,
        column: u16,
    ) -> Option<String> {
        let mut screen = self.screen.lock().unwrap();
        let viewport = self.viewport.lock().unwrap();
        let displayed = viewport.grid.as_ref()?;
        if last != Some(viewport.revision) || screen.grid().ok()?.rows != displayed.rows {
            return None;
        }
        screen.command_output(row, column).ok().flatten()
    }

    #[cfg(test)]
    pub(super) fn contains(&self, text: &str) -> bool {
        self.viewport
            .lock()
            .unwrap()
            .grid
            .as_ref()
            .is_some_and(|grid| grid.contents().contains(text))
    }

    pub(super) fn info(&self) -> Option<TerminalSession> {
        let mut info = self.info.clone()?;
        (info.working_directory, info.title) = self.effects.location();
        Some(info)
    }

    fn running(&self) -> bool {
        self.pty.lock().unwrap().is_some() && {
            let screen = self.screen.lock().unwrap();
            screen.started() && screen.outcome.is_none()
        }
    }
}

/// One publisher consumes Ghostty dirty state. A slow client catches up from
/// the latest row revisions without forcing another client's viewport full.
#[derive(Default)]
struct Viewport {
    grid: Option<Grid>,
    revision: u64,
    reset: u64,
    row_revisions: Vec<u64>,
    echo: Option<bool>,
    login_url: Option<(u64, String)>,
    outcome: Option<Outcome>,
}

impl Viewport {
    fn publish(&mut self, update: ViewportUpdate, echo: Option<bool>, captured: Option<String>) {
        self.revision += 1;
        let revision = self.revision;
        self.echo = echo;
        if let Some(url) = captured {
            self.login_url = Some((revision, url));
        }
        match update {
            ViewportUpdate::Full(grid) => {
                self.row_revisions = vec![revision; grid.rows.len()];
                self.reset = revision;
                self.grid = Some(grid);
            }
            ViewportUpdate::Delta(delta) => {
                let Some(grid) = &mut self.grid else {
                    return;
                };
                grid.cursor = delta.cursor;
                grid.presentation = delta.presentation;
                for (index, row) in delta.rows {
                    let index = usize::from(index);
                    if grid.rows[index] != row {
                        grid.rows[index] = row;
                        self.row_revisions[index] = revision;
                    }
                }
            }
        }
    }

    fn frame(&self, last: Option<u64>) -> Option<(ViewportUpdate, Option<String>)> {
        let grid = self.grid.as_ref()?;
        let since = last.filter(|&revision| revision >= self.reset);
        let update = if let Some(since) = since {
            let rows = grid
                .rows
                .iter()
                .enumerate()
                .filter(|(index, _)| self.row_revisions[*index] > since)
                .map(|(index, row)| (index as u16, row.clone()))
                .collect();
            ViewportUpdate::Delta(RowDelta {
                size: grid.size,
                cursor: grid.cursor,
                presentation: grid.presentation,
                rows,
            })
        } else {
            ViewportUpdate::Full(grid.clone())
        };
        let login_url = self
            .login_url
            .as_ref()
            .filter(|(revision, _)| since.is_none_or(|since| *revision > since))
            .map(|(_, url)| url.clone());
        Some((update, login_url))
    }
}

impl Registry {
    pub(super) fn publish(
        &self,
        session: Session,
        events: flume::Receiver<()>,
        lease: Option<Lease>,
        activity: crate::host_updates::TerminalActivityGuard,
    ) -> Arc<Session> {
        let session = Arc::new(session);
        if let Some(info) = &session.info {
            self.sessions
                .lock()
                .unwrap()
                .insert(info.id.clone(), session.clone());
        }
        let registry = self.clone();
        let active = session.clone();
        tokio::spawn(async move {
            let _activity = activity;
            // Stop on the outcome this refresh published, not on a second
            // read of the screen. The PTY thread can record the outcome in
            // between; the loop would then stop with the outcome unpublished
            // and never read the wakeup sent after it, so attached clients
            // would wait for an exit forever.
            while events.recv_async().await.is_ok() {
                if active.refresh() {
                    break;
                }
            }
            active.close();
            if let Some(info) = &active.info {
                registry.sessions.lock().unwrap().remove(&info.id);
            }
            active.changed.send_replace(());
            // The native handoff is returned only after the PTY supervisor reaps it.
            drop(lease);
        });
        session
    }

    pub(super) fn list(&self) -> Vec<TerminalSession> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .filter(|session| session.running())
            .filter_map(|session| session.info())
            .collect()
    }

    pub(super) fn get(&self, id: &str) -> Option<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .get(id)
            .filter(|session| session.running())
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The publisher stops on what `refresh` returns. An outcome the PTY
    /// thread recorded after an earlier refresh must still be published, and
    /// reported, by the next one; otherwise attached clients never get the exit.
    #[test]
    fn refresh_publishes_and_reports_an_outcome_recorded_after_the_last_refresh() {
        let directory = tempfile::tempdir().unwrap();
        let (pty, screen, events) = Terminal::start(
            directory.path().into(),
            ox_pty::TerminalCommand {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "printf DONE; exit 7".into()],
            },
            Box::new(|| Ok(())),
            (24, 80),
        )
        .unwrap();
        let session = Session::new(None, pty, screen, super::super::effects::Effects::default());
        while session.screen.lock().unwrap().outcome.is_none() {
            events.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        let (mut last, mut sequence) = (None, 0);
        assert_eq!(session.viewport(&mut last, &mut sequence).1, None);
        assert!(session.refresh());
        let (frame, outcome) = session.viewport(&mut last, &mut sequence);
        assert_eq!(outcome, Some(Ok(Some(7))));
        assert!(frame.is_some());
        assert!(session.contains("DONE"));
    }
}
