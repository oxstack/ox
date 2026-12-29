//! Runs one program in OX's own terminal for `app/tests/stock_terminal_replace.py`.
//!
//! `terminal_drive AGENT ROWS COLS PROGRAM ARG...` reads one command per line
//! and answers each with one line. Text is hex. The commands are what a paired
//! client sends: `typed`, `paste`, `replace OLD NEW SUFFIX`, `resize` and
//! `screen`.
use ox_pty::{Agent, PtyInput, ReplaceOutcome, Terminal, TerminalCommand, TerminalOptions};
use std::{
    io::{BufRead, Write},
    sync::mpsc,
    time::Instant,
};

fn text(hex: Option<&str>) -> String {
    let hex = hex.unwrap_or_default();
    let bytes = (0..hex.len() / 2)
        .map(|at| u8::from_str_radix(&hex[at * 2..at * 2 + 2], 16).expect("hex"))
        .collect();
    String::from_utf8(bytes).expect("UTF-8")
}

fn hex(text: &str) -> String {
    text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let agent = match args.next().as_deref() {
        Some("claude") => Some(Agent::Claude),
        Some("codex") => Some(Agent::Codex),
        Some("opencode") => Some(Agent::OpenCode),
        _ => None,
    };
    let mut number = || -> u16 { args.next().and_then(|n| n.parse().ok()).expect("size") };
    let size = (number(), number());
    let command = TerminalCommand {
        program: args.next().expect("program").into(),
        args: args.map(Into::into).collect(),
    };
    let (terminal, screen, _changed) = Terminal::start_with_options(
        std::env::current_dir().expect("directory"),
        command,
        Box::new(|| Ok(())),
        size,
        TerminalOptions {
            agent,
            ..Default::default()
        },
    )
    .expect("start the program");
    let (outcomes, answers) = mpsc::channel();
    let mut output = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let line = line.expect("command");
        let mut words = line.split(' ');
        let answer = match words.next() {
            Some("typed") => {
                let sent = terminal.queue_input(PtyInput::typed(text(words.next()).into()));
                sent.to_string()
            }
            Some("paste") => {
                let modes = screen.lock().unwrap().input_modes();
                let sent = terminal.queue_input(PtyInput::paste(&text(words.next()), modes));
                sent.to_string()
            }
            Some("replace") => {
                let [old, new, suffix] = [(); 3].map(|()| text(words.next()));
                let (outcomes, asked) = (outcomes.clone(), Instant::now());
                let answer = Box::new(move |outcome| {
                    let _ = outcomes.send((outcome, asked.elapsed()));
                });
                let sent = terminal.queue_input(PtyInput::replace(old, new, suffix, answer));
                sent.to_string()
            }
            // The next outcome, and how long the answer took.
            Some("outcome") => match answers.recv_timeout(std::time::Duration::from_secs(5)) {
                Ok((outcome, took)) => {
                    let outcome = match outcome {
                        ReplaceOutcome::Applied => "applied",
                        ReplaceOutcome::Unconfirmed => "unconfirmed",
                        ReplaceOutcome::Refused(reason) => reason.as_str(),
                    };
                    format!("{outcome} {}", took.as_micros())
                }
                Err(_) => "none 0".into(),
            },
            Some("resize") => {
                let mut size = || -> u16 { words.next().and_then(|n| n.parse().ok()).unwrap() };
                terminal.resize((size(), size()));
                "true".into()
            }
            Some("screen") => {
                let mut screen = screen.lock().unwrap();
                let paste = screen.input_modes().bracketed_paste;
                let ended = screen.outcome.is_some();
                let grid = screen.grid().expect("screen");
                let cursor = screen.cursor_position().expect("cursor");
                let (y, x) = cursor.unwrap_or((u16::MAX, u16::MAX));
                let rows: Vec<_> = (grid.rows.iter())
                    .map(|row| {
                        // One field per cell keeps columns exact for wide text.
                        let cells: Vec<_> = row.cells.iter().map(|cell| hex(&cell.text)).collect();
                        cells.join(",")
                    })
                    .collect();
                format!("{y} {x} {paste} {ended} {}", rows.join(";"))
            }
            _ => "unknown".into(),
        };
        writeln!(output, "{answer}")
            .and_then(|()| output.flush())
            .expect("answer");
    }
}
