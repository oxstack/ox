use super::{Agent, PtyInput, RefuseReason, ReplaceOutcome, Screen, Terminal};
use super::{TerminalCommand, quote};
use std::{
    collections::VecDeque,
    ffi::OsString,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

type State = (Terminal, Arc<Mutex<Screen>>, flume::Receiver<()>);
fn command(project: &Path, script: &str, args: &[&str]) -> State {
    let mut argv = vec!["-c".into(), script.into(), "fixture".into()];
    argv.extend(args.iter().map(OsString::from));
    Terminal::start(
        project.into(),
        TerminalCommand {
            program: "/bin/sh".into(),
            args: argv,
        },
        Box::new(|| Ok(())),
        (24, 80),
    )
    .unwrap()
}
#[track_caller]
fn wait(
    screen: &Mutex<Screen>,
    updates: &flume::Receiver<()>,
    until: impl Fn(&mut Screen) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if until(&mut screen.lock().unwrap()) {
            return;
        }
        if let Err(error) = updates.recv_deadline(deadline) {
            let mut screen = screen.lock().unwrap();
            if until(&mut screen) {
                return;
            }
            let text = output(&mut screen);
            panic!(
                "PTY did not reach its expected state: {error}; outcome: {:?}; screen: {text:?}",
                screen.outcome,
            );
        }
    }
}
fn output(s: &mut Screen) -> String {
    s.grid().unwrap().contents()
}
fn code(s: &Screen) -> Option<i32> {
    s.outcome
        .as_ref()
        .and_then(|r| *r.as_ref().expect("terminal failed"))
}

#[test]
fn the_output_tap_sees_every_byte_the_child_writes_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let tap = Arc::clone(&seen);
    let (_pty, screen, updates) = Terminal::start_with_options(
        dir.path().into(),
        TerminalCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "printf 'one\\033[1mtwo\\n'".into()],
        },
        Box::new(|| Ok(())),
        (24, 80),
        super::TerminalOptions {
            output: Some(Box::new(move |bytes| {
                tap.lock().unwrap().extend_from_slice(bytes)
            })),
            ..Default::default()
        },
    )
    .unwrap();
    wait(&screen, &updates, |s| s.outcome.is_some());
    assert_eq!(&*seen.lock().unwrap(), b"one\x1b[1mtwo\r\n");
}

#[test]
fn observes_echo_changes_even_when_the_child_writes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let (tty, screen, events) = command(
        temp.path(),
        "stty echo; read -r first; stty -echo; read -r secret; stty echo; read -r last",
        &[],
    );
    tty.observe_echo();
    wait(&screen, &events, |s| s.echo == Some(true));
    assert!(tty.send(b"first\r".to_vec()));
    wait(&screen, &events, |s| s.echo == Some(false));
    assert!(tty.send(b"private-fixture\r".to_vec()));
    wait(&screen, &events, |s| s.echo == Some(true));
    assert!(tty.send(b"last\r".to_vec()));
    wait(&screen, &events, |s| s.outcome.is_some());
    assert!(!output(&mut screen.lock().unwrap()).contains("private-fixture"));
}

#[test]
fn real_terminal_honors_noecho_and_size() {
    let temp = tempfile::tempdir().unwrap();
    let (tty, screen, events) = command(
        temp.path(),
        "test -t 0 && test -t 1 && test -t 2 || exit 2; stty -echo; printf 'Credential>'; IFS= read -r pw </dev/tty; stty echo; test \"$pw\" = \"$1\" || exit 3; stty size; printf 'accepted'; exit 17",
        &["fixture-private-canary"],
    );
    wait(&screen, &events, |s| output(s).contains("Credential>"));
    tty.resize((31, 91));
    wait(&screen, &events, |s| s.size() == (31, 91));
    assert!(tty.send(b"fixture-private-canary\r".to_vec()));
    wait(&screen, &events, |s| s.outcome.is_some());
    let mut s = screen.lock().unwrap();
    assert_eq!(code(&s), Some(17));
    let text = output(&mut s);
    assert!(
        text.contains("accepted") && text.contains("31 91"),
        "{text}"
    );
    assert!(!text.contains("fixture-private-canary"));
}

#[test]
fn copied_preview_and_direct_argv_preserve_literal_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let values = [
        "a b",
        "a'b",
        "$HOME;echo ignored",
        "line one\nline\ttwo\n",
        "",
    ];
    let script = "printf '%s\\0' \"$@\" > received; pwd > directory";
    let (tty, screen, updates) = command(temp.path(), script, &values);
    wait(&screen, &updates, |s| s.outcome.is_some());
    assert_eq!(code(&screen.lock().unwrap()), Some(0));
    drop(tty);
    let expected = values
        .iter()
        .flat_map(|v| v.bytes().chain([0]))
        .collect::<Vec<_>>();
    assert_eq!(
        std::fs::read(temp.path().join("received")).unwrap(),
        expected
    );
    assert_eq!(
        Path::new(
            std::fs::read_to_string(temp.path().join("directory"))
                .unwrap()
                .trim()
        )
        .canonicalize()
        .unwrap(),
        temp.path().canonicalize().unwrap()
    );
    let mut args = vec!["-c".into(), script.into(), "fixture".into()];
    args.extend(values.iter().map(OsString::from));
    let preview = TerminalCommand {
        program: "/bin/sh".into(),
        args,
    }
    .preview()
    .unwrap();
    assert!(
        Command::new("/bin/sh")
            .arg("-c")
            .arg(preview)
            .current_dir(temp.path())
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        std::fs::read(temp.path().join("received")).unwrap(),
        expected
    );
    assert!(quote("hidden\x1b[2J".as_ref()).is_err());
    assert!(quote("hidden\u{202e}abc".as_ref()).is_err());
}

#[test]
fn interrupt_goes_through_terminal_line_discipline() {
    let temp = tempfile::tempdir().unwrap();
    // A signal arriving just before the shell blocks in read leaves the trap
    // pending until input arrives. Keep evaluating shell commands so the trap runs.
    let (tty, s, u) = command(
        temp.path(),
        "trap 'exit 23' INT; printf 'waiting'; while :; do :; done",
        &[],
    );
    wait(&s, &u, |s| output(s).contains("waiting"));
    assert!(tty.send(vec![3]));
    wait(&s, &u, |s| s.outcome.is_some());
    assert_eq!(code(&s.lock().unwrap()), Some(23));
}

#[test]
fn eof_goes_through_terminal_line_discipline() {
    let temp = tempfile::tempdir().unwrap();
    let (tty, s, u) = command(temp.path(), "printf 'waiting'; exec cat", &[]);
    wait(&s, &u, |s| output(s).contains("waiting"));
    assert!(tty.send(vec![4]));
    wait(&s, &u, |s| s.outcome.is_some());
    assert_eq!(code(&s.lock().unwrap()), Some(0));
}

#[test]
fn closing_panel_while_the_child_is_writing_reaps_the_shell() {
    let temp = tempfile::tempdir().unwrap();
    let (tty, screen, updates) = command(
        temp.path(),
        "while :; do printf 'still-writing\\r'; done",
        &[],
    );
    wait(&screen, &updates, |s| output(s).contains("still-writing"));
    drop(tty);
    wait(&screen, &updates, |s| s.outcome.is_some());
    assert_eq!(code(&screen.lock().unwrap()), None);
}

#[test]
fn closing_panel_terminates_background_job_group() {
    let temp = tempfile::tempdir().unwrap();
    let (tty, s, u) = command(
        temp.path(),
        "set -m; sleep 90 & echo $! > job; printf ready; wait",
        &[],
    );
    wait(&s, &u, |s| output(s).contains("ready"));
    let pid = std::fs::read_to_string(temp.path().join("job")).unwrap();
    drop(tty);
    wait(&s, &u, |s| s.outcome.is_some());
    assert_eq!(code(&s.lock().unwrap()), None);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let found = Command::new("ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()
            .unwrap();
        if !found.status.success()
            || String::from_utf8_lossy(&found.stdout)
                .trim()
                .starts_with('Z')
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Background terminal job survived closing the panel"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn rejected_preflight_cannot_start_program() {
    let temp = tempfile::tempdir().unwrap();
    let (_tty, s, u) = Terminal::start(
        temp.path().into(),
        TerminalCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "touch marker".into()],
        },
        Box::new(|| Err("Mapping changed".into())),
        (24, 80),
    )
    .unwrap();
    wait(&s, &u, |s| s.outcome.is_some());
    assert_eq!(
        s.lock().unwrap().outcome,
        Some(Err("Mapping changed".into()))
    );
    assert!(!temp.path().join("marker").exists());
}

#[test]
fn ghostty_snapshot_preserves_graphemes_styles_and_alternate_screen() {
    use super::{CellWidth, ghostty::Engine};

    let mut engine = Engine::new((3, 4)).unwrap();
    engine.process(b"\x1b[1;3;7;38;2;1;2;3m");
    let text = "e\u{301}界ab".as_bytes();
    engine.process(&text[..2]);
    engine.process(&text[2..]);
    let original = engine.grid().unwrap();
    assert_eq!(original.size, (3, 4));
    assert_eq!(original.cursor, Some((1, 1)));
    assert_eq!(original.contents(), "e\u{301}界ab");
    assert!(original.rows[0].wrapped);
    let cells = &original.rows[0].cells;
    assert_eq!(cells[0].text, "e\u{301}");
    assert_eq!(cells[0].foreground, Some([1, 2, 3]));
    assert!(cells[0].bold && cells[0].italic && cells[0].inverse);
    assert_eq!(cells[1].width, CellWidth::Double);
    assert_eq!(cells[2].width, CellWidth::Continuation);

    engine.process(b"\x1b[?1049h\x1b[H\x1b[?25lalt");
    let alt = engine.grid().unwrap();
    assert_eq!(alt.contents(), "alt");
    assert_eq!(alt.cursor, None);
    engine.process(b"\x1b[?1049l");
    assert_eq!(engine.grid().unwrap().contents(), original.contents());
}

#[test]
fn ghostty_modes_and_scrollback_follow_terminal_state() {
    use super::ghostty::Engine;

    let mut engine = Engine::new((2, 8)).unwrap();
    let modes = engine.input_modes();
    assert!(!modes.application_cursor);
    assert_eq!(modes.encode_paste("a\nb"), b"a\rb");
    engine.process(b"\x1b[?1h\x1b[?2004hfirst\r\nsecond\r\nthird");
    let modes = engine.input_modes();
    assert!(modes.application_cursor);
    assert_eq!(modes.encode_paste("a\nb"), b"\x1b[200~a\nb\x1b[201~");
    assert_eq!(engine.grid().unwrap().contents(), "second\nthird");
    engine.scroll(Some(-1)).unwrap();
    assert_eq!(engine.grid().unwrap().contents(), "first\nsecond");
    engine.scroll(None).unwrap();
    assert_eq!(engine.grid().unwrap().contents(), "second\nthird");
    engine.process(b"\x1b[?1l\x1b[?2004l");
    assert_eq!(engine.input_modes(), super::InputModes::default());
    engine.resize((3, 10)).unwrap();
    let resized = engine.grid().unwrap();
    assert_eq!(resized.size, (3, 10));
    assert_eq!(resized.contents(), "first\nsecond\nthird");
    engine.process(b"\x1b[18t");
    assert_eq!(engine.drain_replies().collect::<Vec<_>>(), b"\x1b[8;3;10t");
}

#[test]
fn ghostty_writes_device_status_reply_to_the_child() {
    let temp = tempfile::tempdir().unwrap();
    let (_tty, screen, updates) = command(
        temp.path(),
        r#"stty -echo -icanon min 1 time 0
           printf '\033[5n'
           reply=$(dd bs=1 count=4 2>/dev/null)
           test "$reply" = "$(printf '\033[0n')""#,
        &[],
    );
    wait(&screen, &updates, |s| s.outcome.is_some());
    assert_eq!(code(&screen.lock().unwrap()), Some(0));
}

#[test]
fn ghostty_reply_backpressure_drops_a_whole_batch_and_recovers() {
    let mut screen = Screen {
        engine: super::ghostty::Engine::new((24, 80)).unwrap(),
        started: false,
        outcome: None,
        echo: None,
        line_capture: None,
        captured_line: None,
        output: None,
    };
    let mut pending = std::collections::VecDeque::from(vec![b'x'; 64 * 1024 - 1]);
    screen.process(b"\x1b[5n");
    screen.queue_replies(&mut pending);
    assert_eq!(pending.len(), 64 * 1024 - 1);
    pending.clear();
    screen.process(b"\x1b[5n");
    screen.queue_replies(&mut pending);
    assert_eq!(pending.make_contiguous(), b"\x1b[0n");
}

#[test]
fn login_line_capture_survives_viewport_wrapping_and_scrolling() {
    let temp = tempfile::tempdir().unwrap();
    let url = "https://example.test/device?code=fixture";
    let (_tty, screen, updates) = Terminal::start_with_line_capture(
        temp.path().into(),
        TerminalCommand {
            program: "/bin/sh".into(),
            args: ["-c", "printf '%s\n' \"$1\"", "fixture", url]
                .map(Into::into)
                .to_vec(),
        },
        Box::new(|| Ok(())),
        (2, 12),
        Some(Box::new(|line| line.starts_with("https://"))),
    )
    .unwrap();
    wait(&screen, &updates, |s| s.outcome.is_some());
    let mut screen = screen.lock().unwrap();
    assert_eq!(code(&screen), Some(0));
    assert!(!output(&mut screen).contains(url));
    assert_eq!(screen.take_captured_line().as_deref(), Some(url));
    assert_eq!(screen.take_captured_line(), None);
}

#[test]
fn ghostty_encodes_terminal_keys_with_current_modes() {
    use super::{KeyEvent, ghostty::Engine};

    let mut engine = Engine::new((24, 80)).unwrap();
    let up = KeyEvent {
        key: "up",
        utf8: Some("\u{f700}"),
        ..Default::default()
    };
    assert_eq!(engine.encode_key(up).unwrap(), b"\x1b[A");
    engine.process(b"\x1b[?1h");
    assert_eq!(engine.encode_key(up).unwrap(), b"\x1bOA");
    assert_eq!(
        engine
            .encode_key(KeyEvent {
                control: true,
                ..up
            })
            .unwrap(),
        b"\x1b[1;5A"
    );
    engine.process(b"\x1b[?1l");
    assert_eq!(engine.encode_key(up).unwrap(), b"\x1b[A");

    for (key, shift, expected) in [
        ("return", false, &b"\r"[..]),
        ("delete", false, b"\x1b[3~"),
        ("pageup", false, b"\x1b[5~"),
        ("f12", false, b"\x1b[24~"),
        ("tab", true, b"\x1b[Z"),
        ("backspace", false, b"\x7f"),
    ] {
        let event = KeyEvent {
            key,
            utf8: Some("\x7f"),
            shift,
            ..Default::default()
        };
        assert_eq!(engine.encode_key(event).unwrap(), expected, "{key}");
    }
}

#[test]
fn ghostty_encodes_logical_text_and_modifiers() {
    use super::{KeyEvent, ghostty::Engine};

    let engine = Engine::new((24, 80)).unwrap();
    let encode = |event| engine.encode_key(event).unwrap();
    let ctrl_c = KeyEvent {
        key: "c",
        utf8: Some("\x03"),
        control: true,
        ..Default::default()
    };
    assert_eq!(encode(ctrl_c), b"\x03");
    assert_eq!(
        encode(KeyEvent {
            alt: true,
            ..ctrl_c
        }),
        b"\x1b\x03"
    );
    assert_eq!(
        encode(KeyEvent {
            shift: true,
            ..ctrl_c
        }),
        b"\x1b[99;6u"
    );
    assert_eq!(
        encode(KeyEvent {
            key: "x",
            alt: true,
            ..Default::default()
        }),
        b"\x1bx"
    );
    assert_eq!(
        encode(KeyEvent {
            key: "space",
            control: true,
            ..Default::default()
        }),
        b"\0"
    );
    let text = "e\u{301} 한글 ".repeat(10);
    assert_eq!(
        encode(KeyEvent {
            key: "unknown",
            utf8: Some(&text),
            ..Default::default()
        }),
        text.as_bytes()
    );
    assert!(
        encode(KeyEvent {
            key: "dead_acute",
            ..Default::default()
        })
        .is_empty()
    );
}

#[test]
fn ghostty_encodes_kitty_presses_and_repeats() {
    use super::{KeyEvent, ghostty::Engine};

    let mut engine = Engine::new((24, 80)).unwrap();
    let key = KeyEvent {
        key: "a",
        utf8: Some("a"),
        ..Default::default()
    };
    engine.process(b"\x1b[>31u");
    assert_eq!(engine.encode_key(key).unwrap(), b"\x1b[97;;97u");
    let non_ascii_layout = KeyEvent {
        key: "a",
        utf8: Some("ф"),
        ..key
    };
    assert_eq!(
        engine.encode_key(non_ascii_layout).unwrap(),
        b"\x1b[1092;;1092u"
    );
    assert_eq!(
        engine
            .encode_key(KeyEvent {
                repeat: true,
                ..key
            })
            .unwrap(),
        b"\x1b[97;1:2;97u"
    );
    let shifted = KeyEvent {
        utf8: Some("A"),
        shift: true,
        ..key
    };
    assert_eq!(engine.encode_key(shifted).unwrap(), b"\x1b[97:65;2;65u");
    assert_eq!(
        engine
            .encode_key(KeyEvent {
                control: true,
                ..key
            })
            .unwrap(),
        b"\x1b[97;5u"
    );
    engine.process(b"\x1b[<u");
    assert_eq!(engine.encode_key(shifted).unwrap(), b"A");
}

#[test]
fn ghostty_viewport_updates_use_dirty_rows_and_reset_after_resize_or_resync() {
    use ox_terminal_grid::{ViewportState, ViewportUpdate};

    let mut engine = super::ghostty::Engine::new((8, 20)).unwrap();
    let mut client = ViewportState::default();
    let initial = engine.viewport_update(false).unwrap();
    assert!(matches!(initial, ViewportUpdate::Full(_)));
    client.apply(1, initial).unwrap();

    engine.process(b"\x1b[3;2Hnew");
    // A concurrent handoff snapshot reader leaves dirty rows available.
    let expected = engine.grid().unwrap();
    let update = engine.viewport_update(false).unwrap();
    let ViewportUpdate::Delta(delta) = &update else {
        panic!("expected dirty rows");
    };
    assert!(delta.rows.len() < usize::from(delta.size.0));
    assert!(delta.rows.iter().any(|(index, _)| *index == 2));
    assert_eq!(client.apply(2, update), Some(&expected));

    engine.process(b"\x1b[1;1H");
    let update = engine.viewport_update(false).unwrap();
    let ViewportUpdate::Delta(delta) = &update else {
        panic!("expected an incremental update after moving the cursor");
    };
    assert!(delta.rows.len() < usize::from(delta.size.0));
    assert_eq!(client.apply(3, update).unwrap().cursor, Some((0, 0)));

    let ViewportUpdate::Delta(idle) = engine.viewport_update(false).unwrap() else {
        panic!("expected an incremental idle update");
    };
    assert!(idle.rows.is_empty());

    engine.resize((9, 21)).unwrap();
    let update = engine.viewport_update(false).unwrap();
    assert!(matches!(update, ViewportUpdate::Full(_)));
    assert_eq!(client.apply(4, update).unwrap().size, (9, 21));

    let update = engine.viewport_update(true).unwrap();
    assert!(matches!(update, ViewportUpdate::Full(_)));
    assert_eq!(client.apply(7, update), Some(&engine.grid().unwrap()));
}

#[test]
fn cached_encoder_uses_fresh_text_and_terminal_modes() {
    use super::{KeyEvent, ghostty::Engine};

    let mut engine = Engine::new((24, 80)).unwrap();
    for (name, symbol) in [("7", "|"), ("2", "@")] {
        let event = KeyEvent {
            key: name,
            utf8: Some(symbol),
            ..Default::default()
        };
        assert_eq!(engine.encode_key(event).unwrap(), symbol.as_bytes());
        let meta = KeyEvent {
            utf8: None,
            alt: true,
            ..event
        };
        assert_eq!(
            engine.encode_key(meta).unwrap(),
            format!("\x1b{name}").as_bytes()
        );
    }
    engine.process(b"\x1b[?1h");
    let up = KeyEvent {
        key: "up",
        ..Default::default()
    };
    assert_eq!(engine.encode_key(up).unwrap(), b"\x1bOA");
    engine.process(b"\x1b[?1l");
    assert_eq!(engine.encode_key(up).unwrap(), b"\x1b[A");
}

#[test]
fn paste_stream_wraps_once_and_normalizes_across_chunks() {
    use super::{InputModes, Paste};

    for bracketed_paste in [true, false] {
        let modes = InputModes {
            bracketed_paste,
            ..Default::default()
        };
        let mut paste = Paste::new(modes);
        let mut output = paste.chunk("first\r", true, false);
        output.extend(paste.chunk("\nsecond\x1b[201~", false, false));
        output.extend(paste.chunk("\nfinal", false, true));
        assert_eq!(
            output,
            modes.encode_paste("first\r\nsecond\x1b[201~\nfinal")
        );
        if bracketed_paste {
            assert_eq!(output, b"\x1b[200~first\r\nsecond[201~\nfinal\x1b[201~");
            assert_eq!(paste.end(), b"\x1b[201~");
        } else {
            assert_eq!(output, b"first\rsecond[201~\rfinal");
            assert!(paste.end().is_empty());
        }
    }
}

#[test]
fn interactive_shell_becomes_idle_after_grace_while_non_shell_stays_busy() {
    use super::{Terminal, TerminalCommand};
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().unwrap();
    let (shell, screen, updates) = Terminal::start_shell(
        temp.path().to_path_buf(),
        TerminalCommand {
            program: "/bin/sh".into(),
            args: vec!["-i".into()],
        },
        Box::new(|| Ok(())),
        (24, 80),
    )
    .unwrap();
    wait(&screen, &updates, |s| s.started());
    let probe = shell.activity_probe();
    // Wait until the shell settles past a short grace window with no foreground child.
    let deadline = Instant::now() + Duration::from_secs(5);
    while probe.is_busy(Duration::from_millis(200)) {
        assert!(
            Instant::now() < deadline,
            "idle interactive shell never became idle"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // Sending input marks it busy again until quiet.
    assert!(shell.send(b"echo hi\n".to_vec()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !probe.is_busy(Duration::from_secs(5)) {
        assert!(Instant::now() < deadline, "shell I/O did not mark busy");
        std::thread::sleep(Duration::from_millis(20));
    }
    // A quiet background job keeps the shell busy even after the I/O grace window passes.
    assert!(shell.send(b"sleep 1.2 &\n".to_vec()));
    std::thread::sleep(Duration::from_millis(450));
    assert!(
        probe.is_busy(Duration::from_millis(150)),
        "quiet background job must keep shell busy past idle grace"
    );
    // Once the background job finishes and the shell settles, it becomes idle again.
    let deadline = Instant::now() + Duration::from_secs(6);
    while probe.is_busy(Duration::from_millis(200)) {
        assert!(
            Instant::now() < deadline,
            "shell did not return to idle after background job exited"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(shell);

    // Non-shell commands remain busy until they exit.
    let (non_shell, screen, updates) = Terminal::start(
        temp.path().to_path_buf(),
        TerminalCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "sleep 0.4".into()],
        },
        Box::new(|| Ok(())),
        (24, 80),
    )
    .unwrap();
    wait(&screen, &updates, |s| s.started());
    let probe = non_shell.activity_probe();
    assert!(probe.is_busy(Duration::ZERO));
    wait(&screen, &updates, |s| s.outcome.is_some());
    assert!(!probe.is_busy(Duration::ZERO));
}

#[path = "../../common/terminal_keys.rs"]
#[allow(dead_code)]
mod soft_keys;

/// Every soft key on the phone terminal writes the bytes a terminal expects.
/// The phone sends `Key` actions as key events without text, as here.
#[test]
fn phone_soft_keys_encode_to_terminal_bytes() {
    use super::{KeyEvent, ghostty::Engine};
    use soft_keys::Action;

    let engine = Engine::new((24, 80)).unwrap();
    let expected = |id: &str| -> Option<&'static [u8]> {
        Some(match id {
            "terminal-escape" => b"\x1b",
            "terminal-tab" => b"\t",
            "terminal-back-tab" => b"\x1b[Z",
            "terminal-interrupt" | "terminal-key-ctrl-c" => b"\x03",
            "terminal-enter" => b"\r",
            "terminal-backspace" => b"\x7f",
            "terminal-left" | "terminal-key-left" => b"\x1b[D",
            "terminal-up" | "terminal-key-up" => b"\x1b[A",
            "terminal-down" | "terminal-key-down" => b"\x1b[B",
            "terminal-right" | "terminal-key-right" => b"\x1b[C",
            "terminal-key-ctrl-d" => b"\x04",
            "terminal-key-ctrl-z" => b"\x1a",
            "terminal-key-ctrl-l" => b"\x0c",
            "terminal-key-ctrl-r" => b"\x12",
            "terminal-key-ctrl-a" => b"\x01",
            "terminal-key-ctrl-e" => b"\x05",
            "terminal-key-ctrl-u" => b"\x15",
            "terminal-key-ctrl-w" => b"\x17",
            "terminal-key-ctrl-k" => b"\x0b",
            "terminal-key-home" => b"\x1b[H",
            "terminal-key-end" => b"\x1b[F",
            "terminal-key-pageup" => b"\x1b[5~",
            "terminal-key-pagedown" => b"\x1b[6~",
            "terminal-key-delete" => b"\x1b[3~",
            "terminal-key-insert" => b"\x1b[2~",
            "terminal-key-f1" => b"\x1bOP",
            "terminal-key-f2" => b"\x1bOQ",
            "terminal-key-f3" => b"\x1bOR",
            "terminal-key-f4" => b"\x1bOS",
            "terminal-key-f5" => b"\x1b[15~",
            "terminal-key-f6" => b"\x1b[17~",
            "terminal-key-f7" => b"\x1b[18~",
            "terminal-key-f8" => b"\x1b[19~",
            "terminal-key-f9" => b"\x1b[20~",
            "terminal-key-f10" => b"\x1b[21~",
            "terminal-key-f11" => b"\x1b[23~",
            "terminal-key-f12" => b"\x1b[24~",
            _ => return None,
        })
    };
    let mut keys = 0;
    for soft in soft_keys::all() {
        match soft.action {
            Action::Key(key) => {
                keys += 1;
                let bytes = engine
                    .encode_key(KeyEvent {
                        key: key.name,
                        shift: key.shift,
                        control: key.control,
                        ..Default::default()
                    })
                    .unwrap();
                let want = expected(soft.id)
                    .unwrap_or_else(|| panic!("no expected bytes for {}", soft.id));
                assert_eq!(bytes, want, "{} ({})", soft.id, soft.accessible);
            }
            // Typed text goes to the terminal as written.
            Action::Text(text) => {
                assert!(
                    text.len() == 1 && text.bytes().all(|b| b.is_ascii_graphic()),
                    "{} types {text:?}",
                    soft.id
                );
                assert_eq!(soft.label, text, "{}", soft.id);
            }
            Action::StickyControl | Action::StickyAlt | Action::Paste => {}
        }
    }
    assert!(keys >= 40, "only {keys} soft keys were encoded");
}

#[test]
fn fast_exiting_command_preserves_burst_output_over_64kib() {
    let temp = tempfile::tempdir().unwrap();
    // Emit >128 KiB of lines followed by a trailing sentinel and exit immediately.
    let script = "i=0; while [ $i -lt 3000 ]; do printf 'line-%04d-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\\n' \"$i\"; i=$((i + 1)); done; printf 'END-BURST-MARKER\\n'";
    let (_tty, screen, updates) = Terminal::start(
        temp.path().into(),
        TerminalCommand {
            program: "/bin/sh".into(),
            args: ["-c", script].map(Into::into).to_vec(),
        },
        Box::new(|| Ok(())),
        (24, 80),
    )
    .unwrap();
    wait(&screen, &updates, |s| s.outcome.is_some());
    let mut screen = screen.lock().unwrap();
    assert_eq!(code(&screen), Some(0));
    let text = output(&mut screen);
    assert!(
        text.contains("END-BURST-MARKER"),
        "trailing sentinel was truncated: {text:?}"
    );
}

#[test]
fn backspace_removes_a_whole_letter_in_a_program_that_reads_lines() {
    let temp = tempfile::tempdir().unwrap();
    let (tty, screen, events) = command(temp.path(), "printf ready; cat > received", &[]);
    wait(&screen, &events, |s| output(s).contains("ready"));
    for key in ["blå", "\x7f", "åbær", "\r", "\x04"] {
        assert!(tty.send(key.as_bytes().to_vec()));
    }
    wait(&screen, &events, |s| s.outcome.is_some());
    assert_eq!(
        std::fs::read(temp.path().join("received")).unwrap(),
        "blåbær\n".as_bytes()
    );
}

/// A stand-in for an agent: `script` draws its prompt and keeps what it reads.
fn agent(project: &Path, script: &str) -> State {
    Terminal::start_with_options(
        project.into(),
        TerminalCommand {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!("stty raw -echo; printf '\\033[?2004h\\342\\235\\257 '; {script}").into(),
            ],
        },
        Box::new(|| Ok(())),
        (24, 80),
        super::TerminalOptions {
            agent: Some(Agent::Claude),
            ..Default::default()
        },
    )
    .unwrap()
}

fn replace(tty: &Terminal, old: &str, new: &str) -> flume::Receiver<ReplaceOutcome> {
    let (answer, outcome) = flume::bounded(1);
    assert!(tty.queue_input(PtyInput::replace(
        old.into(),
        new.into(),
        " ".into(),
        Box::new(move |outcome| answer.try_send(outcome).unwrap()),
    )));
    outcome
}

fn typed(tty: &Terminal, text: &str) {
    assert!(tty.queue_input(PtyInput::typed(text.into())));
}

const LIMIT: Duration = Duration::from_secs(8);

#[test]
fn a_correction_waits_for_the_word_and_holds_what_follows() {
    let temp = tempfile::tempdir().unwrap();
    let swap = "\x7f\x7f\x7f\x1b[200~the \x1b[201~";
    // Each part is read whole before the prompt shows it, so nothing the
    // terminal sends early can be missed.
    let (tty, screen, events) = agent(
        temp.path(),
        &format!(
            "dd bs=1 count=7 of=typed 2>/dev/null; printf 'fix teh'; \
             dd bs=1 count={} of=swap 2>/dev/null; printf '\\rx\\r\\342\\235\\257 fix the '; \
             dd bs=1 count=2 of=after 2>/dev/null; printf DONE",
            swap.len()
        ),
    );
    wait(&screen, &events, |s| s.input_modes().bracketed_paste);
    typed(&tty, "fix teh");
    let outcome = replace(&tty, "teh", "the");
    typed(&tty, "n");
    typed(&tty, "\r");
    assert_eq!(outcome.recv_timeout(LIMIT), Ok(ReplaceOutcome::Applied));
    wait(&screen, &events, |s| output(s).contains("DONE"));
    let read = |name: &str| std::fs::read_to_string(temp.path().join(name)).unwrap();
    assert_eq!(
        [read("typed"), read("swap"), read("after")],
        ["fix teh", swap, "n\r"]
    );
}

#[test]
fn a_word_the_program_never_shows_stays_as_typed() {
    let temp = tempfile::tempdir().unwrap();
    let (tty, screen, events) = agent(
        temp.path(),
        "dd bs=1 count=9 of=read 2>/dev/null; printf DONE",
    );
    wait(&screen, &events, |s| s.input_modes().bracketed_paste);
    typed(&tty, "fix teh");
    let outcome = replace(&tty, "teh", "the");
    typed(&tty, "n");
    assert_eq!(
        outcome.recv_timeout(LIMIT),
        Ok(ReplaceOutcome::Refused(RefuseReason::Timeout))
    );
    wait(&screen, &events, |s| output(s).contains("DONE"));
    let read = std::fs::read_to_string(temp.path().join("read")).unwrap();
    assert_eq!(read, "fix teh n");
}

#[test]
fn a_correction_waits_behind_more_input_than_the_terminal_takes_at_once() {
    let temp = tempfile::tempdir().unwrap();
    // The program reads nothing until more input is waiting than the system
    // takes at once. The change itself goes out after all of it.
    let filler = "\x1b[D".repeat(4000);
    let (tty, screen, events) = agent(
        temp.path(),
        &format!(
            "while [ ! -e go ]; do sleep 0.01; done; \
             dd bs=1 count={} of=filler 2>/dev/null; printf 'fix teh'; \
             dd bs=1 count=19 of=swap 2>/dev/null; printf '\\rx\\r\\342\\235\\257 fix the '; cat",
            filler.len() + 8
        ),
    );
    wait(&screen, &events, |s| s.input_modes().bracketed_paste);
    typed(&tty, &filler);
    typed(&tty, " fix teh");
    let outcome = replace(&tty, "teh", "the");
    std::fs::write(temp.path().join("go"), "").unwrap();
    // The wait starts when the earlier input is written, which is before a
    // slow machine has read all of it. Either answer is right; half is not.
    let outcome = outcome.recv_timeout(LIMIT).unwrap();
    if outcome == ReplaceOutcome::Applied {
        let swap = std::fs::read(temp.path().join("swap")).unwrap();
        assert_eq!(swap, b"\x7f\x7f\x7f\x1b[200~the \x1b[201~");
    } else {
        assert_eq!(outcome, ReplaceOutcome::Refused(RefuseReason::Timeout));
    }
}

/// Takes a few bytes at a time, and nothing every other time.
#[derive(Default)]
struct Narrow {
    taken: Vec<u8>,
    writes: usize,
}

impl std::io::Write for Narrow {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.writes += 1;
        if self.writes.is_multiple_of(2) {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        let count = bytes.len().min(3);
        self.taken.extend(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_correction_written_in_parts_stays_whole_and_in_order() {
    let screen = Mutex::new(Screen::with_engine(
        super::ghostty::Engine::new((10, 40)).unwrap(),
    ));
    let show = |output: &str| screen.lock().unwrap().process(output.as_bytes());
    show("\x1b[?2004h❯ fix teh");
    let (input, queue) = flume::unbounded();
    let (answer, outcome) = flume::bounded(1);
    input.send(PtyInput::typed("fix teh".into())).unwrap();
    let answer = Box::new(move |outcome| answer.try_send(outcome).unwrap());
    let replace = PtyInput::replace("teh".into(), "the".into(), " ".into(), answer);
    input.send(replace).unwrap();
    for later in ["now", "\r"] {
        input.send(PtyInput::typed(later.into())).unwrap();
    }
    let change = "fix teh\x7f\x7f\x7f\x1b[200~the \x1b[201~";
    let mut corrector = super::Corrector::new(Some(Agent::Claude));
    let (mut master, mut pending) = (Narrow::default(), VecDeque::new());
    let mut settled = false;
    // As in `pump`: the next step waits until everything before it is written.
    while master.taken.len() < change.len() + 4 {
        corrector.take_input(&queue);
        while pending.is_empty()
            && super::advance_input(
                &mut master,
                &mut pending,
                &mut corrector,
                &screen,
                true,
                || false,
            )
            .unwrap()
            .is_some()
        {
            corrector.take_input(&queue);
        }
        if master.taken.len() == change.len() && !settled {
            assert_eq!(master.taken, change.as_bytes());
            assert!(outcome.is_empty(), "the prompt has not shown it");
            show("\r\x1b[2K❯ fix the ");
            settled = true;
        }
        super::write_input(&mut master, &mut pending).unwrap();
        assert!(master.writes < 1000);
    }
    assert_eq!(outcome.try_recv(), Ok(ReplaceOutcome::Applied));
    assert_eq!(master.taken, format!("{change}now\r").as_bytes());
}

#[test]
fn a_program_or_terminal_that_ends_during_the_wait_is_answered() {
    let ended = Ok(ReplaceOutcome::Refused(RefuseReason::Ended));
    let temp = tempfile::tempdir().unwrap();
    let (tty, screen, events) = agent(temp.path(), "dd bs=1 count=7 of=read 2>/dev/null");
    wait(&screen, &events, |s| s.input_modes().bracketed_paste);
    typed(&tty, "fix teh");
    assert_eq!(replace(&tty, "teh", "the").recv_timeout(LIMIT), ended);

    // Closing the terminal, as a host that stops does, writes nothing either.
    let temp = tempfile::tempdir().unwrap();
    let (tty, screen, events) = agent(temp.path(), "cat > read");
    wait(&screen, &events, |s| s.input_modes().bracketed_paste);
    typed(&tty, "fix teh");
    let read = temp.path().join("read");
    let deadline = Instant::now() + LIMIT;
    while std::fs::read(&read).unwrap_or_default() != b"fix teh" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let screen_in_use = screen.lock().unwrap();
    let outcome = replace(&tty, "teh", "the");
    drop(tty);
    drop(screen_in_use);
    assert_eq!(outcome.recv_timeout(LIMIT), ended);
    wait(&screen, &events, |s| s.outcome.is_some());
    assert_eq!(std::fs::read(&read).unwrap(), b"fix teh");
}

#[test]
fn a_correction_queued_as_the_program_ends_is_answered() {
    for _ in 0..20 {
        let temp = tempfile::tempdir().unwrap();
        let (tty, screen, _events) = agent(temp.path(), "exit");
        // Ask all the time, so some requests cross the end of the program.
        let deadline = Instant::now() + LIMIT;
        let mut asked = Vec::new();
        loop {
            let (answer, outcome) = flume::bounded(1);
            let answer = Box::new(move |outcome| answer.try_send(outcome).unwrap());
            let replace = PtyInput::replace("teh".into(), "the".into(), String::new(), answer);
            tty.queue_input(replace);
            asked.push(outcome);
            if screen.lock().unwrap().outcome.is_some() {
                break;
            }
            assert!(Instant::now() < deadline);
        }
        for outcome in asked {
            let outcome = outcome.recv_timeout(LIMIT);
            assert!(
                matches!(outcome, Ok(ReplaceOutcome::Refused(_))),
                "{outcome:?}"
            );
        }
    }
}

#[test]
fn a_shell_is_never_corrected() {
    let temp = tempfile::tempdir().unwrap();
    let (tty, screen, events) = command(
        temp.path(),
        "stty raw -echo; printf '\\033[?2004h\\342\\235\\257 fix teh'; \
         dd bs=1 count=8 of=read 2>/dev/null",
        &[],
    );
    wait(&screen, &events, |s| output(s).contains("fix teh"));
    typed(&tty, "fix teh");
    assert_eq!(
        replace(&tty, "teh", "the").recv_timeout(LIMIT),
        Ok(ReplaceOutcome::Refused(RefuseReason::Unsupported))
    );
    wait(&screen, &events, |s| s.outcome.is_some());
    assert_eq!(
        std::fs::read(temp.path().join("read")).unwrap(),
        b"fix teh "
    );
}
