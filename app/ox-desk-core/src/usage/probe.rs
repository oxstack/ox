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
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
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

/// What a read reports when `agy` is not signed in. Signing in stays with
/// `agy` run by the person: a background read never starts it.
const SIGNED_OUT: &str = "Sign in to Antigravity: run `agy` on the host.";

/// Run the stock Antigravity CLI's own `/usage` command and read its JSON.
/// `check` and `read` are each `agy` with the session's environment and no
/// arguments; this adds them.
///
/// A signed-out `agy -p` starts Google's sign-in: it opens a browser and waits
/// for an authorization code that nobody can paste. So the read first asks
/// `agy acp` (`check`), which answers "Authentication required" instead of
/// signing in, and runs `/usage` only when that does not say signed out. Both
/// processes run without a way to open a browser, and the `/usage` run is
/// stopped as soon as it starts a sign-in anyway.
pub fn antigravity(mut check: Command, mut read: Command, timeout: Duration) -> Outcome {
    let deadline = Instant::now() + timeout;
    let openers = quiet_openers();
    let openers = openers.as_ref().map(|dir| dir.path());
    check.args(["acp", "--log-file", "/dev/null"]);
    no_browser(&mut check, openers);
    read.args(["-p", "/usage", "--output-format", "json"])
        .args(["--log-file", "/dev/null"]);
    no_browser(&mut read, openers);
    Outcome::Antigravity(
        signed_in(check, deadline)
            .and_then(|yes| if yes { Ok(()) } else { Err(SIGNED_OUT.into()) })
            .and_then(|()| run(read, deadline))
            .and_then(|out| overview::antigravity_windows(&out)),
    )
}

/// Leave `command` no way to open a browser: every opener a CLI looks up on
/// `PATH` does nothing, `BROWSER` names a program that does nothing, and there
/// is no display. Everything else, including what `agy` needs to read its
/// stored sign-in (`HOME`, `XDG_*`, `DBUS_SESSION_BUS_ADDRESS`), stays.
fn no_browser(command: &mut Command, openers: Option<&Path>) {
    use std::env;
    command.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    if let Some(truth) = truth() {
        command.env("BROWSER", truth);
    }
    let Some(openers) = openers else { return };
    let path = command
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .and_then(|(_, value)| value.map(ToOwned::to_owned))
        .or_else(|| env::var_os("PATH"))
        .unwrap_or_default();
    if let Ok(joined) =
        env::join_paths(std::iter::once(openers.to_owned()).chain(env::split_paths(&path)))
    {
        command.env("PATH", joined);
    }
}

/// A program that does nothing and succeeds.
fn truth() -> Option<&'static str> {
    ["/usr/bin/true", "/bin/true"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
}

/// A directory of URL openers that do nothing: `xdg-open` and the Debian
/// alternatives on Linux, `open` on macOS. It lives as long as the read.
fn quiet_openers() -> Option<tempfile::TempDir> {
    let truth = truth()?;
    let dir = tempfile::Builder::new()
        .prefix("ox-agy-usage-")
        .tempdir()
        .ok()?;
    for name in [
        "xdg-open",
        "x-www-browser",
        "www-browser",
        "sensible-browser",
        "open",
    ] {
        std::os::unix::fs::symlink(truth, dir.path().join(name)).ok()?;
    }
    Some(dir)
}

/// Ask `agy acp` whether it is signed in, through the session list that a
/// signed-out server refuses with "Authentication required". `Ok(false)` only
/// when it says so. An answer that does not tell (an `agy` without the list)
/// is `Ok(true)` and leaves the decision to the guarded `/usage` run.
fn signed_in(mut command: Command, deadline: Instant) -> Result<bool, String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Antigravity could not start: {e}"))?;
    let mut input = child.stdin.take().expect("piped stdin");
    let output = child.stdout.take().expect("piped stdout");
    let (send, replies) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(output.take(4 << 20)).lines() {
            let Ok(line) = line else { break };
            if let Ok(reply) = serde_json::from_str::<Value>(&line)
                && send.send(reply).is_err()
            {
                break;
            }
        }
    });
    let unanswered =
        |what: &str| format!("Antigravity {what} whether it is signed in. {SIGNED_OUT}");
    let mut ask = |id: i64, method: &str, params: Value| -> Result<Value, String> {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(input, "{request}")
            .and_then(|()| input.flush())
            .map_err(|_| unanswered("exited before it said"))?;
        loop {
            match replies.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(reply) if reply["id"] == id => return Ok(reply),
                Ok(_) => (),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(unanswered("did not say in time"));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(unanswered("exited before it said"));
                }
            }
        }
    };
    let initialize = json!({"protocolVersion": 1, "clientCapabilities": {}});
    let answer = ask(1, "initialize", initialize).and_then(|_| ask(2, "session/list", json!({})));
    stop(&mut child);
    let refused = answer?["error"]["message"]
        .as_str()
        .is_some_and(|message| message.to_lowercase().contains("auth"));
    Ok(!refused)
}

/// Kill the process group `child` leads, then reap it. Reaping last keeps its
/// process ID, which names the group, from being reused in between.
fn stop(child: &mut Child) {
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.wait();
}

/// What `agy` prints when it starts a sign-in, before it waits for a code.
fn starts_sign_in(line: &str) -> bool {
    [
        "Authentication required",
        "visit the URL to log in",
        "paste the authorization code",
    ]
    .iter()
    .any(|said| line.contains(said))
}

enum Heard {
    Output(Vec<u8>),
    SignIn,
}

/// The standard output of a command that must finish by `deadline`.
///
/// One deadline covers both reading the output to its end and the exit: a
/// launcher can exit while a process it started still holds the output open.
/// The command runs in a process group of its own, and at the deadline, or as
/// soon as it starts a sign-in, the whole group is killed.
fn run(mut command: Command, deadline: Instant) -> Result<Vec<u8>, String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Antigravity could not start: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (send, heard) = mpsc::channel();
    let prompt = send.clone();
    thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.by_ref().take(4 << 20).read_to_end(&mut out);
        let _ = send.send(Heard::Output(out));
    });
    thread::spawn(move || {
        // Read to the end so that `agy` never blocks on a full pipe.
        let mut told = false;
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if !told && starts_sign_in(&line) {
                told = true;
                let _ = prompt.send(Heard::SignIn);
            }
        }
    });
    let late = |child: &mut Child| {
        stop(child);
        Err(
            "Antigravity did not report its usage in time. If it needs a sign-in, run `agy` on the host."
                .to_owned(),
        )
    };
    let out = match heard.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Heard::Output(out)) => out,
        Ok(Heard::SignIn) => {
            stop(&mut child);
            return Err(SIGNED_OUT.into());
        }
        Err(mpsc::RecvTimeoutError::Timeout) => return late(&mut child),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            stop(&mut child);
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

    /// How a stand-in `agy acp` answers the session list.
    const SIGNED_IN: &str = "{'result': {'sessions': []}}";
    const SIGNED_OUT_ACP: &str =
        "{'error': {'code': -32000, 'message': 'Authentication required'}}";
    /// An `agy` too old to list sessions: the check cannot tell.
    const NO_LIST: &str = "{'error': {'code': -32601, 'message': 'Method not found'}}";

    /// A stand-in `agy`: `acp` answers the handshake and then the session list
    /// with `listed`; `-p /usage` runs `print`. Every start appends what it was
    /// given about browsers and its sign-in to the file in `$SEEN`, if set.
    fn fake_agy(listed: &str, print: &str) -> Command {
        python(&format!(
            r#"import json, os, shutil, sys
if os.environ.get('SEEN'):
    null = os.stat('/dev/null')
    stdin = os.fstat(0)
    with open(os.environ['SEEN'], 'a') as f:
        f.write(json.dumps({{
            'args': sys.argv[1:],
            'openers': {{n: shutil.which(n) and os.path.realpath(shutil.which(n))
                        for n in ['xdg-open', 'x-www-browser', 'www-browser', 'sensible-browser', 'open']}},
            'env': {{k: os.environ.get(k) for k in ['BROWSER', 'DISPLAY', 'WAYLAND_DISPLAY', 'HOME',
                                                   'XDG_CONFIG_HOME', 'DBUS_SESSION_BUS_ADDRESS', 'GEMINI_API_KEY']}},
            'stdin_is_null': (stdin.st_dev, stdin.st_ino) == (null.st_dev, null.st_ino),
        }}) + '\n')
if sys.argv[1:] == ['acp', '--log-file', '/dev/null']:
    for line in sys.stdin:
        message = json.loads(line)
        if message['method'] == 'initialize':
            answer = {{'result': {{'protocolVersion': 1}}}}
        elif message['method'] == 'session/list':
            answer = {listed}
        else:
            answer = {{'error': {{'code': -32601, 'message': 'Method not found'}}}}
        print(json.dumps(dict(answer, jsonrpc='2.0', id=message['id'])), flush=True)
    sys.exit(0)
assert sys.argv[1:] == ['-p', '/usage', '--output-format', 'json', '--log-file', '/dev/null'], sys.argv
{print}
"#
        ))
    }

    /// Read with two starts of `command`, as the host passes two `agy`s.
    fn agy_twice(command: Command, timeout: Duration) -> Outcome {
        let mut check = Command::new(command.get_program());
        check.args(command.get_args());
        for (key, value) in command.get_envs() {
            match value {
                Some(value) => check.env(key, value),
                None => check.env_remove(key),
            };
        }
        antigravity(check, command, timeout)
    }

    const PRINT_FIXTURE: &str = "print(open(os.environ['FIXTURE']).read())";
    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/usage/overview/agy_usage.json"
    );

    fn read_agy(command: Command, timeout: Duration) -> Result<usize, String> {
        let mut book = ReportedLimits::default();
        book.apply(agy_twice(command, timeout));
        let agy = &book.overview(&["agy"]).accounts[0];
        match &agy.problem {
            Some(problem) => Err(problem.clone()),
            None => Ok(agy.windows.len()),
        }
    }

    #[test]
    fn antigravity_usage_comes_from_its_own_usage_command() {
        let mut command = fake_agy(SIGNED_IN, PRINT_FIXTURE);
        command.env("FIXTURE", FIXTURE);
        assert_eq!(read_agy(command, Duration::from_secs(20)), Ok(4));
    }

    /// Both starts keep what `agy` needs to find its stored sign-in, and get no
    /// browser, no display and openers that do nothing.
    #[test]
    fn the_read_leaves_agy_its_sign_in_and_no_way_to_open_a_browser() {
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("seen");
        let mut command = fake_agy(SIGNED_IN, PRINT_FIXTURE);
        command
            .env("FIXTURE", FIXTURE)
            .env("SEEN", &seen)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus")
            .env("DISPLAY", ":0")
            .env("WAYLAND_DISPLAY", "wayland-1")
            .env("BROWSER", "firefox")
            // What the session scrub removed stays removed.
            .env_remove("GEMINI_API_KEY");
        assert_eq!(read_agy(command, Duration::from_secs(20)), Ok(4));
        let starts: Vec<Value> = std::fs::read_to_string(&seen)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(starts.len(), 2, "{starts:?}");
        assert_eq!(starts[0]["args"][0], "acp");
        assert_eq!(starts[1]["args"][0], "-p");
        assert_eq!(starts[1]["stdin_is_null"], true);
        let does_nothing = std::fs::canonicalize(truth().unwrap()).unwrap();
        for start in &starts {
            for (name, found) in start["openers"].as_object().unwrap() {
                assert_eq!(
                    found.as_str().map(Path::new),
                    Some(does_nothing.as_path()),
                    "{name}"
                );
            }
            let env = &start["env"];
            assert_eq!(env["BROWSER"].as_str(), truth());
            assert_eq!(env["DISPLAY"], Value::Null);
            assert_eq!(env["WAYLAND_DISPLAY"], Value::Null);
            assert_eq!(env["GEMINI_API_KEY"], Value::Null);
            assert_eq!(env["HOME"].as_str().map(Path::new), Some(dir.path()));
            assert_eq!(
                env["XDG_CONFIG_HOME"].as_str().map(Path::new),
                Some(dir.path().join("config").as_path())
            );
            assert_eq!(
                env["DBUS_SESSION_BUS_ADDRESS"],
                "unix:path=/nonexistent/bus"
            );
        }
    }

    /// A signed-out `agy -p` would start a sign-in, so it is not run at all.
    #[test]
    fn a_signed_out_agy_is_not_asked_for_its_usage() {
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let mut command = fake_agy(SIGNED_OUT_ACP, "open(os.environ['RAN'], 'w')");
        command.env("RAN", &ran);
        assert_eq!(
            read_agy(command, Duration::from_secs(20)),
            Err(SIGNED_OUT.into())
        );
        assert!(!ran.exists(), "agy -p ran");
    }

    /// When the check cannot tell and `agy -p` starts a sign-in after all, the
    /// read ends at once instead of leaving it waiting for a code.
    #[test]
    fn an_agy_that_starts_a_sign_in_anyway_is_stopped_at_once() {
        let command = fake_agy(
            NO_LIST,
            "import time\n\
             print('Authentication required. Please visit the URL to log in:', file=sys.stderr, flush=True)\n\
             print('  https://accounts.google.com/o/oauth2/auth?client_id=x', file=sys.stderr, flush=True)\n\
             time.sleep(30)",
        );
        let started = Instant::now();
        assert_eq!(
            read_agy(command, Duration::from_secs(25)),
            Err(SIGNED_OUT.into())
        );
        // Far below the 25 s deadline and the stand-in's 30 s wait.
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_stuck_antigravity_check_times_out() {
        let command = python("import time; time.sleep(30)");
        let Outcome::Antigravity(result) = agy_twice(command, Duration::from_millis(300)) else {
            panic!()
        };
        assert!(result.unwrap_err().contains("in time"));
    }

    #[test]
    fn a_stuck_antigravity_read_times_out() {
        let command = fake_agy(SIGNED_IN, "import time; time.sleep(30)");
        let Outcome::Antigravity(result) = agy_twice(command, Duration::from_secs(3)) else {
            panic!()
        };
        assert!(
            result
                .unwrap_err()
                .contains("did not report its usage in time")
        );
    }

    /// A launcher that exits while a child it started still holds standard
    /// output must not hold the read past its deadline, and the child goes too.
    #[test]
    fn a_read_whose_launcher_leaves_a_child_on_its_output_ends_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut command = fake_agy(
            SIGNED_IN,
            "import subprocess\n\
             p = subprocess.Popen(['sleep', '60'])\n\
             open(os.environ['PID'] + '.tmp', 'w').write(str(p.pid))\n\
             os.rename(os.environ['PID'] + '.tmp', os.environ['PID'])\n\
             print('{}', flush=True)",
        );
        command.env("PID", &pid_file);
        let timeout = Duration::from_secs(5);
        let started = Instant::now();
        let Outcome::Antigravity(result) = agy_twice(command, timeout) else {
            panic!()
        };
        let took = started.elapsed();
        assert!(
            result
                .unwrap_err()
                .contains("did not report its usage in time")
        );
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
