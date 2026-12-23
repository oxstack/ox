//! What a finished command proves. The live scene may guess from any word in a command; a
//! finale states an outcome, so it reads the command as the shell does and gives up when the
//! exit code does not speak for every part.

/// What ran in a command whose success means that each part of it succeeded.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Steps {
    pub(super) tests: bool,
    pub(super) ships: bool,
}

/// None when success would not prove the parts: `cargo test | tail` and `cargo test; date`
/// exit with zero when the tests fail.
pub(super) fn steps(command: &str) -> Option<Steps> {
    nested(command, 3)
}

fn nested(command: &str, depth: u8) -> Option<Steps> {
    let mut found = Steps::default();
    for words in and_list(command)? {
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let words = program(&words);
        let Some((name, args)) = words.split_first() else {
            continue;
        };
        if matches!(*name, "bash" | "zsh" | "sh") {
            // Codex wraps commands as `bash -lc "…"`.
            if let [flags, script, ..] = args
                && flags.starts_with('-')
                && !flags.starts_with("--")
                && flags.ends_with('c')
            {
                let inner = nested(script, depth.checked_sub(1)?)?;
                found.tests |= inner.tests;
                found.ships |= inner.ships;
            }
        } else {
            found.tests |= runs_tests(name, args);
            found.ships |= ships(name, args);
        }
    }
    Some(found)
}

/// The words of each `&&` part, without quotes. None for anything else that joins commands,
/// and for shell syntax this does not read.
fn and_list(command: &str) -> Option<Vec<Vec<String>>> {
    let mut parts = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut last = ' ';
    let mut chars = command.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (None | Some('"'), '`') => return None,
            (None | Some('"'), '$') if chars.peek() == Some(&'(') => return None,
            (None | Some('"'), '\\') => match chars.next()? {
                '\n' => {}
                escaped => word.get_or_insert_default().push(escaped),
            },
            (Some(_), _) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, '|' | ';' | '\n' | '(' | ')') => return None,
            (None, '#') if word.is_none() => return None,
            (None, '&') if last == '>' || chars.peek() == Some(&'>') => {
                word.get_or_insert_default().push(c);
            }
            (None, '&') => {
                chars.next_if_eq(&'&')?;
                parts.last_mut()?.extend(word.take());
                parts.push(Vec::new());
            }
            (None, _) if c.is_whitespace() => parts.last_mut()?.extend(word.take()),
            (None, _) => word.get_or_insert_default().push(c),
        }
        last = c;
    }
    if quote.is_some() {
        return None;
    }
    parts.last_mut()?.extend(word);
    Some(parts)
}

/// The program and its arguments, past `KEY=value` and the commands that only start another.
fn program<'a>(mut words: &'a [&'a str]) -> Vec<&'a str> {
    while let Some((first, rest)) = words.split_first() {
        words = match *first {
            "env" | "sudo" | "time" | "exec" => rest,
            "timeout" => rest.get(1..).unwrap_or_default(),
            "uv" | "poetry" | "pipenv" if rest.first() == Some(&"run") => &rest[1..],
            "python" | "python3" if rest.first() == Some(&"-m") => &rest[1..],
            word if !word.starts_with('-') && word.contains('=') => rest,
            _ => break,
        };
    }
    let mut words = words.to_vec();
    if let Some(first) = words.first_mut() {
        *first = first.rsplit('/').next().unwrap_or(first);
    }
    words
}

/// The subcommands and targets, without flags and the values of the ones that change folder.
fn operands<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut args = args.iter().copied();
    let mut found = Vec::new();
    while let Some(arg) = args.next() {
        if matches!(arg, "-C" | "-c" | "--prefix" | "--cwd" | "--manifest-path") {
            args.next();
        } else if !arg.starts_with(['-', '+']) {
            found.push(arg);
        }
    }
    found
}

fn runs_tests(name: &str, args: &[&str]) -> bool {
    let has = |flags: &[&str]| args.iter().any(|arg| flags.contains(arg));
    // These list, build or explain tests, or pass when there are none to run.
    if has(&[
        "--no-run",
        "--list",
        "-list",
        "--collect-only",
        "--co",
        "--dry-run",
        "--if-present",
        "--help",
        "-h",
        "--version",
        "-V",
    ]) {
        return false;
    }
    let operands = operands(args);
    match name {
        "pytest" => true,
        "cargo" => matches!(operands[..], ["test", ..] | ["nextest", "run", ..]),
        "go" => operands.first() == Some(&"test") && !has(&["-c", "-n"]),
        "make" => {
            operands.contains(&"test")
                && !has(&[
                    "-n",
                    "--just-print",
                    "--recon",
                    "-q",
                    "--question",
                    "-t",
                    "--touch",
                ])
        }
        "just" => operands.first() == Some(&"test") && !has(&["-n", "--show", "-s"]),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(operands[..], ["test", ..] | ["run", "test", ..])
        }
        _ => false,
    }
}

fn ships(name: &str, args: &[&str]) -> bool {
    let has = |flags: &[&str]| args.iter().any(|arg| flags.contains(arg));
    let operands = operands(args);
    match name {
        "git" => {
            operands.first() == Some(&"push")
                && !has(&["--dry-run", "-n", "--delete", "-d", "--help", "-h"])
        }
        "gh" => {
            matches!(operands[..], ["pr", "create" | "merge", ..])
                && !has(&["--dry-run", "--web", "-w", "--help", "-h"])
        }
        _ => false,
    }
}

/// Codex names each agent call after what it asked for, such as `spawnAgent`, while Claude
/// uses the task's description. None of the Codex calls proves a result: `wait` completes
/// when it times out too.
pub(super) fn is_codex_agent_call(tool: &str) -> bool {
    tool == "wait"
        || (tool.starts_with(|c: char| c.is_ascii_lowercase())
            && tool.chars().all(|c| c.is_ascii_alphanumeric())
            && tool.contains(|c: char| c.is_ascii_uppercase()))
}
