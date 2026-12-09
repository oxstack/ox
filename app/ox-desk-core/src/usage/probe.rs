//! Reads of subscription limits made through each stock client's own
//! supported interface, for a host with no live session of that harness.
//!
//! The host builds the command exactly as it launches the harness for a
//! session, so the stock client uses the same sign-in. Nothing here reads a
//! credential file or calls a provider endpoint itself.
use super::{
    AccountLimits,
    overview::{self, ResetCredits},
    reported::{Observation, ReportedLimits, Reporter, WorkerReport, next_sequence},
};
use crate::{
    codex::{frame::Frame, reply::Reply, request::Call},
    links::{LinkEvent, codex::Link},
    runtime::{RequestId, Route},
};
use std::{
    collections::BTreeMap,
    io::Read,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// What one read found.
pub enum Outcome {
    Codex(Result<Box<CodexRead>, String>),
    Antigravity(Result<BTreeMap<String, Vec<super::reported::ReportedWindow>>, String>),
}

pub struct CodexRead {
    email: Option<String>,
    started: u64,
    limits: AccountLimits,
}

impl ReportedLimits {
    /// Record a read in the same book live sessions report to.
    pub fn apply(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Codex(Ok(read)) => {
                let read = *read;
                let id = Reporter::verified(read.email.as_deref(), None, None);
                let route = Route::CODEX_SUBSCRIPTION;
                self.record(&route, WorkerReport::select(id));
                let credits = read
                    .limits
                    .rate_limit_reset_credits
                    .as_ref()
                    .map(ResetCredits::from_summary);
                let mut buckets = read.limits.rate_limits_by_limit_id.unwrap_or_default();
                let general = read.limits.rate_limits;
                buckets
                    .entry(general.limit_id.clone().unwrap_or_else(|| "codex".into()))
                    .or_insert(general);
                self.record(
                    &route,
                    WorkerReport::windows(
                        id,
                        Observation::codex(read.started, true, buckets.iter(), credits),
                    ),
                );
            }
            Outcome::Codex(Err(problem)) => self.failed("codex", problem),
            Outcome::Antigravity(Ok(buckets)) => {
                self.replace("agy", None, Observation::complete(next_sequence(), buckets))
            }
            Outcome::Antigravity(Err(problem)) => self.failed("agy", problem),
        }
    }
}

/// Ask a Codex app-server for the signed-in account's rate limits.
/// `command` starts `app-server` on stdio the way a session does.
pub fn codex(command: Command, timeout: Duration) -> Outcome {
    Outcome::Codex(read_codex(command, timeout).map(Box::new))
}

fn read_codex(command: Command, timeout: Duration) -> Result<CodexRead, String> {
    let (send, receive) = mpsc::channel();
    let link = Link::from_command(command, move |event| {
        let _ = send.send(event);
    })
    .map_err(|e| format!("Codex could not start: {e}"))?;
    let deadline = Instant::now() + timeout;
    let response = |seq: i64| loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match receive.recv_timeout(left) {
            Ok(LinkEvent::Frame(Frame::Reply {
                id: RequestId::Number(id),
                result,
            })) if id == seq => {
                return result.map_err(|e| format!("Codex refused the usage read: {}", e.message));
            }
            Ok(LinkEvent::Closed { .. }) => {
                return Err("Codex exited before it reported its limits.".to_owned());
            }
            Ok(_) => (),
            Err(_) => return Err("Codex did not report its limits in time.".to_owned()),
        }
    };
    let failed = |e: std::io::Error| format!("Codex could not be asked: {e}");
    link.request(1, Call::Initialize).map_err(failed)?;
    match response(1)? {
        Reply::Acknowledged => link.initialized().map_err(failed)?,
        _ => return Err("Codex answered the handshake unexpectedly.".into()),
    }
    link.request(2, Call::Account).map_err(failed)?;
    let email = match response(2)? {
        Reply::Account(account) if account.chatgpt() => account.email().map(str::to_owned),
        Reply::Account(_) => {
            return Err("Codex is not signed in with ChatGPT. Run `ox login chatgpt`.".into());
        }
        _ => return Err("Codex answered the account read unexpectedly.".into()),
    };
    let started = next_sequence();
    link.request(3, Call::Limits).map_err(failed)?;
    match response(3)? {
        Reply::Limits(limits) => Ok(CodexRead {
            email,
            started,
            limits: *limits,
        }),
        _ => Err("Codex answered the limits read unexpectedly.".into()),
    }
}

/// Run the stock Antigravity CLI's own `/usage` command and read its JSON.
/// `command` is `agy` with the session's environment; this adds the arguments.
pub fn antigravity(mut command: Command, timeout: Duration) -> Outcome {
    command
        .args(["-p", "/usage", "--output-format", "json"])
        .arg("--log-file")
        .arg("/dev/null")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let _opener = quiet_opener(&mut command);
    Outcome::Antigravity(run(command, timeout).and_then(|out| overview::antigravity_windows(&out)))
}

/// A signed-out `agy` opens a browser to sign in even when it runs headless.
/// A background read must not do that, so its opener does nothing for this one
/// process. Signing in stays with `agy` run by the person.
#[cfg(target_os = "linux")]
fn quiet_opener(command: &mut Command) -> Option<tempfile::TempDir> {
    use std::{env, path::Path};
    let truth = ["/usr/bin/true", "/bin/true"]
        .into_iter()
        .find(|p| Path::new(p).is_file())?;
    let dir = tempfile::Builder::new()
        .prefix("ox-agy-usage-")
        .tempdir()
        .ok()?;
    std::os::unix::fs::symlink(truth, dir.path().join("xdg-open")).ok()?;
    let path = command
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .and_then(|(_, value)| value.map(ToOwned::to_owned))
        .or_else(|| env::var_os("PATH"))
        .unwrap_or_default();
    let joined =
        env::join_paths(std::iter::once(dir.path().to_owned()).chain(env::split_paths(&path)))
            .ok()?;
    command.env("PATH", joined);
    Some(dir)
}
#[cfg(not(target_os = "linux"))]
fn quiet_opener(_: &mut Command) -> Option<()> {
    None
}

/// The standard output of a command that must finish within `timeout`.
///
/// One deadline covers both reading the output to its end and the exit: a
/// launcher can exit while a process it started still holds the output open.
/// The command runs in a process group of its own, and at the deadline the
/// whole group is killed. The direct child is reaped only after that, so its
/// process ID, which names the group, cannot be reused in between.
fn run(mut command: Command, timeout: Duration) -> Result<Vec<u8>, String> {
    use std::os::unix::process::CommandExt;
    let deadline = Instant::now() + timeout;
    let mut child = command
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Antigravity could not start: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let (send, read) = mpsc::channel();
    thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.by_ref().take(4 << 20).read_to_end(&mut out);
        let _ = send.send(out);
    });
    let late = |child: &mut std::process::Child| {
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
        Err(
            "Antigravity did not report its usage in time. If it needs a sign-in, run `agy` on the host."
                .to_owned(),
        )
    };
    let out = match read.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(out) => out,
        Err(mpsc::RecvTimeoutError::Timeout) => return late(&mut child),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            return Err("Antigravity's output could not be read.".into());
        }
    };
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(out),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => return late(&mut child),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::overview::view;

    fn python(script: &str) -> Command {
        let mut command = Command::new("python3");
        command.args(["-c", script]);
        command
    }

    const FAKE_CODEX: &str = r#"
import json, sys
def read(): return json.loads(sys.stdin.readline())
def reply(req, result): print(json.dumps({'id':req['id'],'result':result}),flush=True)
r=read(); assert r['method']=='initialize'; reply(r, {'userAgent':'codex/0.174.0'})
assert read()['method']=='initialized'
r=read(); assert r['method']=='account/read'
reply(r, {'account':{'type':'chatgpt','email':'fixture@example.invalid','planType':'promax'},'requiresOpenaiAuth':True})
r=read(); assert r['method']=='account/rateLimits/read'
snap={'limitId':'codex','limitName':None,'primary':{'usedPercent':88,'windowDurationMins':10080,'resetsAt':4102444800},
      'secondary':None,'credits':{'hasCredits':True,'unlimited':False,'balance':'1.0'},'planType':'promax'}
reply(r, {'rateLimits':snap,'rateLimitsByLimitId':{'codex':snap},
          'rateLimitResetCredits':{'availableCount':1,'credits':[{'id':'x','resetType':'codexRateLimits',
          'status':'available','grantedAt':1,'expiresAt':4102444800,'title':'Full reset'}]}})
sys.stdin.readline()
"#;

    #[test]
    fn a_codex_read_records_plan_windows_and_free_resets() {
        let mut book = ReportedLimits::default();
        book.apply(codex(python(FAKE_CODEX), Duration::from_secs(20)));
        let usage = book.overview(&["codex"]);
        let codex = &usage.accounts[0];
        assert_eq!(codex.harness, "codex");
        assert_eq!(codex.plan.as_deref(), Some("Pro 500"));
        assert_eq!(codex.problem, None);
        assert_eq!(codex.windows.len(), 1);
        assert_eq!(codex.windows[0].used_percent, Some(88));
        assert_eq!(codex.windows[0].window_mins, Some(10080));
        assert_eq!(
            codex.reset_credits,
            Some(ResetCredits {
                available: 1,
                next_expires_at: Some(4102444800)
            })
        );
        let shown = &view(&usage, 4102444800 - 86_400 - 3600)[0];
        assert_eq!(shown.title, "Codex");
        assert_eq!(shown.windows[0].label, "Weekly");
        assert_eq!(shown.windows[0].amount, "88%");
        assert_eq!(shown.windows[0].reset, "Resets in 1d 1h");
        assert_eq!(
            shown.credits.as_deref(),
            Some("1 free reset · next expires in 1d 1h")
        );
    }

    #[test]
    fn a_codex_without_a_chatgpt_sign_in_keeps_the_last_report_and_says_why() {
        let mut book = ReportedLimits::default();
        book.apply(codex(python(FAKE_CODEX), Duration::from_secs(20)));
        book.apply(codex(
            python(
                r#"
import json, sys
def read(): return json.loads(sys.stdin.readline())
def reply(req, result): print(json.dumps({'id':req['id'],'result':result}),flush=True)
r=read(); reply(r, {'userAgent':'codex'})
read()
r=read(); reply(r, {'account':{'type':'apiKey'},'requiresOpenaiAuth':True})
sys.stdin.readline()
"#,
            ),
            Duration::from_secs(20),
        ));
        let codex = &book.overview(&["codex"]).accounts[0];
        assert_eq!(codex.windows.len(), 1, "the last report stays");
        assert!(codex.problem.as_deref().unwrap().contains("ChatGPT"));
    }

    #[test]
    fn a_codex_that_exits_is_a_problem_not_a_hang() {
        let mut book = ReportedLimits::default();
        book.apply(codex(python("pass"), Duration::from_secs(20)));
        let codex = &book.overview(&[]).accounts[0];
        assert!(codex.problem.is_some());
        assert_eq!(codex.observed_at, None);
    }

    #[test]
    fn antigravity_usage_comes_from_its_own_usage_command() {
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/usage/overview/agy_usage.json"
        );
        let mut command = python(
            "import os, sys\nassert sys.argv[1:]==['-p','/usage','--output-format','json','--log-file','/dev/null'], sys.argv\nprint(open(os.environ['FIXTURE']).read())",
        );
        command.env("FIXTURE", fixture);
        let mut book = ReportedLimits::default();
        book.apply(antigravity(command, Duration::from_secs(20)));
        let agy = &book.overview(&["agy"]).accounts[0];
        assert_eq!(agy.problem, None);
        assert_eq!(agy.windows.len(), 4);
    }

    #[test]
    fn a_stuck_antigravity_read_times_out() {
        let command = python("import time; time.sleep(30)");
        let Outcome::Antigravity(result) = antigravity(command, Duration::from_millis(300)) else {
            panic!()
        };
        assert!(result.unwrap_err().contains("in time"));
    }

    /// A launcher that exits while a child it started still holds standard
    /// output must not hold the read past its deadline, and the child goes too.
    #[test]
    fn a_read_whose_launcher_leaves_a_child_on_its_output_ends_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut command = python(
            "import os, subprocess, sys\n\
             p = subprocess.Popen(['sleep', '60'])\n\
             open(os.environ['PID'] + '.tmp', 'w').write(str(p.pid))\n\
             os.rename(os.environ['PID'] + '.tmp', os.environ['PID'])\n\
             print('{}', flush=True)",
        );
        command.env("PID", &pid_file);
        let timeout = Duration::from_secs(3);
        let started = Instant::now();
        let Outcome::Antigravity(result) = antigravity(command, timeout) else {
            panic!()
        };
        let took = started.elapsed();
        assert!(result.unwrap_err().contains("in time"));
        // Generous against slow interpreter starts, far below the child's 60 s.
        assert!(took < timeout + Duration::from_secs(10), "took {took:?}");
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().parse().unwrap();
        let gone = Instant::now() + Duration::from_secs(10);
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(Instant::now() < gone, "the child still runs");
            thread::sleep(Duration::from_millis(50));
        }
    }
}
