//! The subscription usage overview the host serves in its host info.
//!
//! Live sessions report into `subscription_limits` as they run. When a client
//! asks, the host also reads the stock clients that can answer outside a
//! session, at most once per `READ_EVERY_SECS` (or `FORCED_READ_EVERY_SECS`
//! when a person pressed refresh), on a thread of its own.
use super::{Engine, Message, wire};
use ox_desk_core::usage::{
    overview::{self, SubscriptionUsage},
    probe,
};
use std::{
    io,
    sync::mpsc::SyncSender,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Reads {
    running: bool,
    last: Option<Instant>,
    /// Clients waiting for the read in progress.
    waiting: Vec<u64>,
}

impl Engine {
    pub(super) fn subscription_usage(&self) -> SubscriptionUsage {
        let installed = self.config.installed_runtimes();
        let installed: Vec<&str> = installed.iter().map(|r| r.executable()).collect();
        self.subscription_limits.overview(&installed)
    }

    /// Answer `HostStatus` now, or once the read this starts has finished.
    pub(super) fn refresh_subscription_usage(&mut self, id: u64, force: bool) -> io::Result<()> {
        self.read_subscription_usage_if_due(force);
        if self.usage_reads.running {
            self.usage_reads.waiting.push(id);
            return Ok(());
        }
        let host = self.host_info();
        self.reply(id, wire::Server::HostStatus { host })
    }

    /// Start a read of the stock clients when the last one is old enough and none
    /// is running. A fleet summary asks this without waiting for the read.
    pub(super) fn read_subscription_usage_if_due(&mut self, force: bool) {
        let every = Duration::from_secs(if force {
            overview::FORCED_READ_EVERY_SECS
        } else {
            overview::READ_EVERY_SECS
        });
        let reads = &mut self.usage_reads;
        if !reads.running && reads.last.is_none_or(|at| at.elapsed() >= every) {
            reads.running = true;
            reads.last = Some(Instant::now());
            let config = self.config.clone();
            spawn_read(self.tx.clone(), move || config.read_subscription_usage());
        }
    }

    pub(super) fn subscription_usage_read(
        &mut self,
        outcomes: Vec<probe::Outcome>,
    ) -> io::Result<()> {
        self.usage_reads.running = false;
        for outcome in outcomes {
            self.subscription_limits.apply(outcome);
        }
        let waiting = std::mem::take(&mut self.usage_reads.waiting);
        if waiting.is_empty() {
            return Ok(());
        }
        let host = self.host_info();
        for id in waiting {
            self.reply(id, wire::Server::HostStatus { host: host.clone() })?;
        }
        Ok(())
    }
}

/// Run `read` on a thread of its own. The engine always hears back, even if
/// the read panics, so the read in progress never stays marked as running.
fn spawn_read(
    tx: SyncSender<Message>,
    read: impl FnOnce() -> Vec<probe::Outcome> + Send + 'static,
) {
    struct Report {
        tx: SyncSender<Message>,
        outcomes: Vec<probe::Outcome>,
    }
    impl Drop for Report {
        fn drop(&mut self) {
            let outcomes = std::mem::take(&mut self.outcomes);
            let _ = self.tx.send(Message::SubscriptionUsage(outcomes));
        }
    }
    std::thread::spawn(move || {
        let mut report = Report {
            tx,
            outcomes: Vec::new(),
        };
        report.outcomes = read();
    });
}

#[cfg(test)]
mod tests {
    use super::super::{ClientState, Engine, Message};
    use crate::runtime::RuntimeConfig;
    use ox_desk_core::host_protocol::{self as wire, Client, Server};
    use std::time::Duration;

    #[test]
    fn a_read_that_panics_still_reports_so_the_next_read_can_start() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        super::spawn_read(tx, || panic!("the read failed"));
        let Message::SubscriptionUsage(outcomes) =
            rx.recv_timeout(Duration::from_secs(20)).unwrap()
        else {
            panic!("not a usage report")
        };
        assert!(outcomes.is_empty());
    }

    #[test]
    fn a_refresh_reads_the_stock_clients_once_and_answers_with_the_overview() {
        const WAIT: Duration = Duration::from_secs(20);
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let (bin, state) = (root.join("bin"), root.join("state"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let runs = root.join("runs");
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ox-desk-core/src/usage/overview/agy_usage.json"
        );
        // A stand-in for the stock CLI: `agy acp` says it is signed in, and then
        // it must be asked for its own /usage.
        crate::executable::write(
            &bin.join("agy"),
            &format!(
                "#!/bin/sh\n\
                 if [ \"$*\" = 'acp --log-file /dev/null' ]; then\n\
                 read -r _; echo '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1}}}}'\n\
                 read -r _; echo '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{\"sessions\":[]}}}}'\n\
                 exit 0\n\
                 fi\n\
                 [ \"$*\" = '-p /usage --output-format json --log-file /dev/null' ] || exit 9\n\
                 echo run >> '{}'\nexec /bin/cat '{fixture}'\n",
                runs.display()
            ),
        );
        // The settings helper names the credentials the read must strip; none here.
        let snapshot = ox_desk_core::settings_protocol::model::Snapshot {
            version: ox_desk_core::settings_protocol::VERSION,
            ..Default::default()
        };
        crate::executable::write(
            &bin.join("ox"),
            &format!(
                "#!/bin/sh\ncase \"$(/bin/cat)\" in *'\"read_rows\"'*) printf '%s\\n' '{}' ;; *) exit 1 ;; esac\n",
                serde_json::to_string(&snapshot).unwrap()
            ),
        );
        let config = RuntimeConfig {
            ox: bin.join("ox"),
            // Only the stand-in: no stock client of the machine running the test.
            path: bin.clone().into_os_string(),
            desktop: root.join("desktop"),
            home: None,
            codex_home: None,
            stock_clients: None,
        };
        let (mailbox, rx) = std::sync::mpsc::sync_channel(64);
        let mut engine = Engine::open(config, &state, mailbox.clone()).unwrap();
        let (peer, frames) = crate::transport::test_peer();
        engine.clients.insert(
            1,
            ClientState {
                update_lease: None,
                peer,
                version: None,
                prepared: None,
                subscription: None,
                catalog: false,
                watch_resources: false,
                terminal: false,
                surface: None,
            },
        );
        let serving = std::thread::spawn(move || engine.serve(rx));
        let ask = |client: Client| {
            mailbox.send(Message::Request(1, Box::new(client))).unwrap();
            serde_json::from_slice::<Server>(&frames.recv_timeout(WAIT).expect("a reply")).unwrap()
        };
        let Server::Hello {
            capabilities, host, ..
        } = ask(Client::Hello {
            version: wire::VERSION,
        })
        else {
            panic!("hello")
        };
        assert!(
            capabilities
                .iter()
                .any(|c| c == ox_desk_core::usage::overview::CAPABILITY)
        );
        let before = host.unwrap().subscription_usage.unwrap();
        assert_eq!(before.accounts[0].harness, "agy");
        assert_eq!(before.accounts[0].observed_at, None);

        let Server::HostStatus { host } = ask(Client::RefreshSubscriptionUsage { force: false })
        else {
            panic!("status")
        };
        let agy = &host.subscription_usage.unwrap().accounts[0];
        assert_eq!(agy.problem, None);
        assert_eq!(agy.windows.len(), 4);
        assert!(agy.observed_at.is_some());

        // A second ask moments later is answered from what the host holds.
        let Server::HostStatus { host } = ask(Client::RefreshSubscriptionUsage { force: true })
        else {
            panic!("status")
        };
        assert_eq!(
            host.subscription_usage.unwrap().accounts[0].windows.len(),
            4
        );
        assert_eq!(std::fs::read_to_string(&runs).unwrap(), "run\n");

        // The fleet card's summary carries the same overview, the resources and
        // the catalog's counts, without a read of its own this soon.
        let Server::FleetSummary { id, summary } = ask(Client::FleetSummary { id: "f".into() })
        else {
            panic!("summary")
        };
        assert_eq!(id, "f");
        assert_eq!(summary.activity, Default::default());
        assert!(summary.resources.is_some());
        assert_eq!(
            summary.subscription_usage.unwrap().accounts[0]
                .windows
                .len(),
            4
        );
        assert_eq!(std::fs::read_to_string(&runs).unwrap(), "run\n");
        mailbox.send(Message::Stop).unwrap();
        serving.join().unwrap().unwrap();
    }
}
