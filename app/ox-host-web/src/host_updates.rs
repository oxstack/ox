//! Operator controls shared by local administration, signed remote settings
//! and the phone. The host keeps every update decision: a client may read the
//! status, choose the stored mode or channel, and ask for an update at the
//! host's next idle point.
use serde::{Deserialize, Serialize};
#[path = "../../../src/update_preferences.rs"]
pub mod preferences;
pub use preferences::{Channel, Mode, Preferences};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Status,
    SetMode { mode: Mode },
    SetChannel { channel: Channel },
    UpdateWhenIdle,
    UpdateNow,
    Cancel,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub installed: String,
    pub managed: bool,
    pub mode: Mode,
    pub channel: Channel,
    pub scheduled: bool,
    pub message: String,
}

/// A status read should follow a scheduled or running installation.
pub fn status_in_progress(status: &Status) -> bool {
    status.scheduled
        || status.message.starts_with("Checking")
        || status.message.starts_with("Waiting")
        || status.message.starts_with("Installing")
        || status.message.starts_with("Restarting")
        || status.message.starts_with("Update scheduled")
}

/// The body of the signed `settings` request that carries one [`Command`].
///
/// The paired native clients share this envelope with the host's settings
/// action.
pub fn request(command: Command) -> serde_json::Value {
    serde_json::json!({"action": "host_update", "command": command})
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_command_is_the_json_the_host_settings_endpoint_reads() {
        // The phone builds these from the same enum, so this is the whole
        // contract: a changed tag here changes what every client sends.
        for (command, expected) in [
            (Command::Status, json!({"type": "status"})),
            (
                Command::SetMode {
                    mode: Mode::Download,
                },
                json!({"type": "set_mode", "mode": "download"}),
            ),
            (
                Command::SetChannel {
                    channel: Channel::Dev,
                },
                json!({"type": "set_channel", "channel": "dev"}),
            ),
            (Command::UpdateWhenIdle, json!({"type": "update_when_idle"})),
            (Command::UpdateNow, json!({"type": "update_now"})),
            (Command::Cancel, json!({"type": "cancel"})),
        ] {
            assert_eq!(serde_json::to_value(command).unwrap(), expected);
            assert_eq!(
                request(command),
                json!({"action": "host_update", "command": expected})
            );
        }
    }

    #[test]
    fn a_host_status_reply_deserializes_and_newer_fields_are_ignored() {
        let status: Status = serde_json::from_value(json!({
            "installed": "1.2.3",
            "managed": true,
            "mode": "automatic",
            "channel": "stable",
            "scheduled": true,
            "message": "Update scheduled for the next idle point",
            // A newer host may report more than this client reads.
            "download": {"progress": 0.5}
        }))
        .unwrap();
        assert_eq!(status.installed, "1.2.3");
        assert!(status.managed);
        assert_eq!(status.mode, Mode::Automatic);
        assert_eq!(status.channel, Channel::Stable);
        assert!(status.scheduled);

        let unmanaged: Status = serde_json::from_value(json!({
            "installed": "1.2.3",
            "managed": false,
            "mode": "manual",
            "channel": "dev",
            "scheduled": false,
            "message": "Install OX with install.sh --host or --desktop to manage updates."
        }))
        .unwrap();
        assert!(!unmanaged.managed);
        assert_eq!(unmanaged.mode, Mode::Manual);
        assert_eq!(unmanaged.channel, Channel::Dev);
    }
}

// Terminal sessions live in the web service, outside the agent engine's turn count.
// The shared gate serializes starting a PTY with reserving an idle host for update,
// and lets idle interactive shells yield to updates while active commands still wait.
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub static TERMINALS: TerminalGate = TerminalGate::new();

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalReserveError {
    AlreadyReserved,
    Busy(usize),
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub struct TerminalGate {
    state: std::sync::Mutex<TerminalGateState>,
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
struct TerminalGateState {
    reserved: bool,
    starting: usize,
    active_inputs: usize,
    next_id: u64,
    live: std::collections::BTreeMap<u64, std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
impl TerminalGate {
    pub const fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(TerminalGateState {
                reserved: false,
                starting: 0,
                active_inputs: 0,
                next_id: 1,
                live: std::collections::BTreeMap::new(),
            }),
        }
    }

    pub fn enter_starting(&'static self) -> Option<TerminalActivityGuard> {
        let mut s = self.state.lock().unwrap();
        if s.reserved {
            return None;
        }
        s.starting += 1;
        Some(TerminalActivityGuard {
            gate: self,
            live_id: None,
        })
    }

    /// Serialize forwarding new input to an existing terminal with update reservations.
    pub fn try_begin_input(&'static self) -> Option<TerminalInputGuard> {
        let mut s = self.state.lock().unwrap();
        if s.reserved {
            return None;
        }
        s.active_inputs += 1;
        Some(TerminalInputGuard { gate: self })
    }

    pub fn try_reserve(&'static self) -> Result<TerminalUpdateLease, TerminalReserveError> {
        let mut s = self.state.lock().unwrap();
        if s.reserved {
            return Err(TerminalReserveError::AlreadyReserved);
        }
        let active =
            s.starting + s.active_inputs + s.live.values().filter(|is_busy| is_busy()).count();
        if active > 0 {
            return Err(TerminalReserveError::Busy(active));
        }
        s.reserved = true;
        Ok(TerminalUpdateLease { gate: self })
    }

    pub fn active_count(&self) -> usize {
        let s = self.state.lock().unwrap();
        s.starting + s.active_inputs + s.live.values().filter(|is_busy| is_busy()).count()
    }
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub struct TerminalInputGuard {
    gate: &'static TerminalGate,
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
impl Drop for TerminalInputGuard {
    fn drop(&mut self) {
        let mut s = self.gate.state.lock().unwrap();
        s.active_inputs = s.active_inputs.saturating_sub(1);
    }
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
impl Default for TerminalGate {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub struct TerminalActivityGuard {
    gate: &'static TerminalGate,
    live_id: Option<u64>,
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
impl TerminalActivityGuard {
    pub fn attach(&mut self, is_busy: std::sync::Arc<dyn Fn() -> bool + Send + Sync>) {
        if self.live_id.is_some() {
            return;
        }
        let mut s = self.gate.state.lock().unwrap();
        s.starting = s.starting.saturating_sub(1);
        let id = s.next_id;
        s.next_id = s.next_id.wrapping_add(1).max(1);
        s.live.insert(id, is_busy);
        self.live_id = Some(id);
    }
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
impl Drop for TerminalActivityGuard {
    fn drop(&mut self) {
        {
            let mut s = self.gate.state.lock().unwrap();
            if let Some(id) = self.live_id.take() {
                s.live.remove(&id);
            } else {
                s.starting = s.starting.saturating_sub(1);
            }
        }
        notify_idle_hint();
    }
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub struct TerminalUpdateLease {
    gate: &'static TerminalGate,
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
impl Drop for TerminalUpdateLease {
    fn drop(&mut self) {
        {
            let mut s = self.gate.state.lock().unwrap();
            s.reserved = false;
        }
        notify_idle_hint();
    }
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub use controller::*;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod controller {
    use super::*;
    use std::{
        fs::File,
        io,
        path::{Path, PathBuf},
        sync::{Condvar, Mutex, OnceLock},
        time::Duration,
    };
    struct State {
        prefs: Preferences,
        immediate: bool,
        message: String,
        revision: u64,
        waiting_for_idle: bool,
        idle_tick: u64,
    }
    pub struct Controller {
        path: PathBuf,
        installed: String,
        managed: bool,
        state: Mutex<State>,
        snapshot: Mutex<Status>,
        wake: Condvar,
    }
    pub static UPDATES: OnceLock<Controller> = OnceLock::new();
    impl Controller {
        pub fn open(dir: &Path, store: Option<&Path>, version: &str) -> io::Result<Self> {
            let path = store.unwrap_or(dir).join("update-preferences.json");
            let mut prefs = Preferences {
                mode: if store.is_some() {
                    preferences::mode(None)
                } else {
                    Mode::Download
                },
                channel: preferences::installed_channel(version),
                scheduled: false,
                generation: store.and_then(preferences::generation),
            };
            let mut message = if store.is_some() {
                "Ready"
            } else {
                "Install OX with install.sh --host or --desktop to manage updates."
            };
            if let Some(store) = store {
                match preferences::read(store) {
                    Ok(Some(saved)) => {
                        prefs.mode = preferences::mode(Some(&saved));
                        prefs.channel = preferences::effective_channel(&saved, store, version);
                        prefs.scheduled = saved.scheduled && prefs.generation == saved.generation;
                    }
                    Ok(None) => (),
                    Err(_) => {
                        prefs.mode = Mode::Manual;
                        message = "Could not read update settings. Choose an update mode to restore them.";
                    }
                }
            }
            let initial_status = Status {
                installed: version.to_owned(),
                managed: store.is_some(),
                mode: prefs.mode,
                channel: prefs.channel,
                scheduled: prefs.scheduled,
                message: message.into(),
            };
            Ok(Self {
                path,
                managed: store.is_some(),
                installed: version.to_owned(),
                state: Mutex::new(State {
                    prefs,
                    immediate: false,
                    revision: 0,
                    message: message.into(),
                    waiting_for_idle: false,
                    idle_tick: 0,
                }),
                snapshot: Mutex::new(initial_status),
                wake: Condvar::new(),
            })
        }
        fn publish_snapshot(&self, s: &State) -> Status {
            let status = Status {
                installed: self.installed.clone(),
                managed: self.managed,
                mode: s.prefs.mode,
                channel: s.prefs.channel,
                scheduled: s.prefs.scheduled,
                message: s.message.clone(),
            };
            *self.snapshot.lock().unwrap() = status.clone();
            status
        }
        fn save(&self, prefs: &Preferences) -> io::Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
            serde_json::to_writer(&mut file, prefs)?;
            file.as_file().sync_all()?;
            file.persist(&self.path)?;
            File::open(self.path.parent().unwrap())?.sync_all()?;
            Ok(())
        }
        pub fn command(&self, op: Command) -> io::Result<Status> {
            if matches!(op, Command::Status) {
                return Ok(self.snapshot.lock().unwrap().clone());
            }
            let mut s = self.state.lock().unwrap();
            if !self.managed {
                return Err(io::Error::other(s.message.clone()));
            }
            let mut next = s.prefs.clone();
            let mut immediate = s.immediate;
            match op {
                Command::SetMode { mode } => {
                    next.mode = mode;
                    next.scheduled = false;
                    immediate = false;
                }
                Command::SetChannel { channel } => next.channel = channel,
                Command::UpdateWhenIdle => {
                    next.scheduled = true;
                    immediate = false;
                }
                Command::UpdateNow => {
                    next.scheduled = true;
                    immediate = true;
                }
                Command::Cancel => {
                    next.scheduled = false;
                    immediate = false;
                }
                Command::Status => unreachable!(),
            }
            self.save(&next)?;
            s.prefs = next.clone();
            s.immediate = immediate;
            s.revision += 1;
            s.message = if immediate {
                "Checking and installing update now"
            } else if next.scheduled {
                "Update scheduled for the next idle point"
            } else {
                "Preferences saved"
            }
            .into();
            let status = self.publish_snapshot(&s);
            self.wake.notify_all();
            Ok(status)
        }
        pub fn current(&self) -> (u64, Preferences) {
            let s = self.state.lock().unwrap();
            (s.revision, s.prefs.clone())
        }
        pub fn current_request(&self) -> (u64, Preferences, bool) {
            let s = self.state.lock().unwrap();
            (s.revision, s.prefs.clone(), s.immediate)
        }
        pub fn wait(&self, rev: u64, delay: Duration) {
            drop(
                self.wake
                    .wait_timeout_while(self.state.lock().unwrap(), delay, |s| s.revision == rev)
                    .unwrap(),
            );
        }
        pub fn wait_idle(&self, rev: u64, delay: Duration) {
            let mut s = self.state.lock().unwrap();
            if s.revision != rev {
                return;
            }
            s.waiting_for_idle = true;
            let tick = s.idle_tick;
            let (mut s, _) = self
                .wake
                .wait_timeout_while(s, delay, |s| s.revision == rev && s.idle_tick == tick)
                .unwrap();
            s.waiting_for_idle = false;
        }
        pub fn notify_idle(&self) {
            let mut s = self.state.lock().unwrap();
            if s.waiting_for_idle {
                s.idle_tick = s.idle_tick.wrapping_add(1);
                self.wake.notify_all();
            }
        }
        pub fn is_current(&self, rev: u64) -> bool {
            self.state.lock().unwrap().revision == rev
        }
        pub fn message(&self, rev: u64, message: String) {
            let mut s = self.state.lock().unwrap();
            if s.revision == rev {
                s.message = message;
                let _ = self.publish_snapshot(&s);
            }
        }
        /// Admit conversations to a staged package under the same revision as its download.
        pub fn while_current<T>(
            &self,
            rev: u64,
            apply: impl FnOnce() -> io::Result<T>,
        ) -> io::Result<Option<T>> {
            let state = self.state.lock().unwrap();
            if state.revision != rev {
                return Ok(None);
            }
            apply().map(Some)
        }
        /// Serialize the final package switch with an operator's channel or mode change.
        pub fn finish<T>(
            &self,
            rev: u64,
            message: &str,
            apply: impl FnOnce() -> io::Result<T>,
        ) -> io::Result<Option<T>> {
            let mut s = self.state.lock().unwrap();
            if s.revision != rev {
                return Ok(None);
            }
            let result = apply()?;
            if s.prefs.scheduled || s.immediate {
                let next = Preferences {
                    scheduled: false,
                    ..s.prefs.clone()
                };
                self.save(&next)?;
                s.prefs = next.clone();
                s.immediate = false;
            }
            s.message = message.into();
            let _ = self.publish_snapshot(&s);
            Ok(Some(result))
        }
    }
    pub fn control(command: Command) -> io::Result<Status> {
        UPDATES
            .get()
            .ok_or_else(|| io::Error::other("Host update service is starting"))?
            .command(command)
    }
    pub fn notify_idle_hint() {
        if let Some(controller) = UPDATES.get() {
            controller.notify_idle();
        }
    }
}

#[cfg(all(
    test,
    feature = "server",
    not(any(target_os = "ios", target_os = "android"))
))]
mod tests {
    use super::*;
    #[test]
    fn desktop_defaults_to_automatic_and_preserves_explicit_download_only() {
        let root = tempfile::tempdir().unwrap();
        let store = root.path();
        let open = || Controller::open(store, Some(store), "1.0.0").unwrap();
        assert_eq!(open().current().1.mode, Mode::Automatic);
        open()
            .command(Command::SetMode {
                mode: Mode::Download,
            })
            .unwrap();
        assert_eq!(open().current().1.mode, Mode::Download);
    }

    #[test]
    fn headless_defaults_to_auto_and_remembers_the_operators_channel_and_mode() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        std::fs::write(dir.join("headless"), "").unwrap();
        let open = || Controller::open(dir, Some(dir), "1.0.0-dev.1").unwrap();
        let controller = open();
        let status = controller.command(Command::Status).unwrap();
        assert_eq!(
            (status.mode, status.channel),
            (Mode::Automatic, Channel::Dev)
        );
        controller
            .command(Command::SetMode { mode: Mode::Manual })
            .unwrap();
        controller
            .command(Command::SetChannel {
                channel: Channel::Stable,
            })
            .unwrap();
        controller.command(Command::UpdateWhenIdle).unwrap();
        let restarted = open();
        let status = restarted.command(Command::Status).unwrap();
        assert!(status.scheduled);
        assert_eq!(
            (status.mode, status.channel),
            (Mode::Manual, Channel::Stable)
        );
        let (rev, _) = restarted.current();
        restarted.command(Command::Cancel).unwrap();
        assert!(
            restarted
                .finish(rev, "Installed", || -> std::io::Result<()> {
                    panic!("cancelled update ran")
                })
                .unwrap()
                .is_none()
        );
        assert!(!open().current().1.scheduled);
    }
}

#[cfg(all(
    test,
    feature = "server",
    not(any(target_os = "ios", target_os = "android"))
))]
mod recovery_tests {
    use super::*;
    #[test]
    fn broken_preferences_preserve_the_host_and_can_be_repaired_in_settings() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        std::fs::write(dir.join("update-preferences.json"), "broken").unwrap();
        let c = Controller::open(dir, Some(dir), "1.0.0").unwrap();
        let initial = c.command(Command::Status).unwrap();
        assert_eq!(initial.mode, Mode::Manual);
        assert!(initial.message.contains("restore"));
        c.command(Command::SetMode {
            mode: Mode::Automatic,
        })
        .unwrap();
        assert_eq!(
            Controller::open(dir, Some(dir), "1.0.0")
                .unwrap()
                .current()
                .1
                .mode,
            Mode::Automatic
        );
    }

    #[test]
    fn a_new_installer_generation_supersedes_an_earlier_channel_choice() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        for name in ["one", "two"] {
            std::fs::create_dir(dir.join(name)).unwrap();
        }
        std::os::unix::fs::symlink("one", dir.join("current")).unwrap();
        let c = Controller::open(dir, Some(dir), "1.0.0").unwrap();
        c.command(Command::SetChannel {
            channel: Channel::Stable,
        })
        .unwrap();
        std::fs::remove_file(dir.join("current")).unwrap();
        std::os::unix::fs::symlink("two", dir.join("current")).unwrap();
        assert_eq!(
            Controller::open(dir, Some(dir), "1.1.0-dev.1")
                .unwrap()
                .current()
                .1
                .channel,
            Channel::Dev
        );
    }

    #[test]
    fn terminal_gate_allows_idle_shells_blocks_active_terminals_and_serializes_reservation() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        static GATE: TerminalGate = TerminalGate::new();

        let mut term = GATE.enter_starting().expect("not reserved yet");
        assert_eq!(
            GATE.try_reserve().err(),
            Some(TerminalReserveError::Busy(1))
        );

        let busy = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&busy);
        term.attach(Arc::new(move || flag.load(Ordering::Relaxed)));
        assert_eq!(
            GATE.try_reserve().err(),
            Some(TerminalReserveError::Busy(1))
        );

        // An idle interactive shell does not block reserving an update,
        // unless it is actively forwarding input.
        busy.store(false, Ordering::Relaxed);
        let input = GATE
            .try_begin_input()
            .expect("input allowed before reserve");
        assert_eq!(
            GATE.try_reserve().err(),
            Some(TerminalReserveError::Busy(1))
        );
        drop(input);

        let lease = GATE.try_reserve().expect("idle shell yields to update");
        assert!(
            GATE.enter_starting().is_none(),
            "reserved host refuses new terminals"
        );
        assert!(
            GATE.try_begin_input().is_none(),
            "reserved host refuses input on existing terminals"
        );
        assert_eq!(
            GATE.try_reserve().err(),
            Some(TerminalReserveError::AlreadyReserved)
        );

        drop(lease);
        drop(term);
        assert!(GATE.enter_starting().is_some());
    }

    #[test]
    fn status_reads_do_not_block_while_finish_serializes_activation() {
        use std::sync::{Arc, mpsc};
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let controller = Arc::new(Controller::open(dir, Some(dir), "1.0.0").unwrap());
        let (rev, _) = controller.current();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let worker = Arc::clone(&controller);
        let handle = std::thread::spawn(move || {
            worker
                .finish(rev, "Restarting on the selected release", || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .unwrap()
        });
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let started = Instant::now();
        let status = controller.command(Command::Status).unwrap();
        assert_eq!(status.installed, "1.0.0");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "Status must not block while finish runs"
        );

        release_tx.send(()).unwrap();
        assert_eq!(handle.join().unwrap(), Some(()));
        assert_eq!(
            controller.command(Command::Status).unwrap().message,
            "Restarting on the selected release"
        );
    }

    #[test]
    fn controller_idle_wait_wakes_immediately_on_idle_hint() {
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let controller = Arc::new(Controller::open(dir, Some(dir), "1.0.0").unwrap());
        let (rev, _) = controller.current();

        let waiter = Arc::clone(&controller);
        let start = Instant::now();
        let handle = std::thread::spawn(move || {
            waiter.wait_idle(rev, Duration::from_secs(10));
        });
        std::thread::sleep(Duration::from_millis(50));
        controller.notify_idle();
        handle.join().unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "wait_idle should wake immediately on notify_idle"
        );
        assert_eq!(controller.current().0, rev, "idle hint keeps revision");
    }
}
