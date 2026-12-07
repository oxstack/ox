//! Identify a literal sudo invocation eligible for a reviewed terminal handoff.

use ox_desk_core::asks::CommandApproval;
use std::path::Path;

/// Only use an execution directory from the runtime's approval. The path
/// belongs to the execution host, so its existence is checked there.
pub fn approved_sudo(approval: &CommandApproval) -> Option<(&Path, Vec<String>)> {
    let cwd = approval.cwd.as_deref().filter(|cwd| cwd.is_absolute())?;
    Some((cwd, reviewed_sudo(&approval.command)?))
}

/// A paired command handoff deliberately supports literal sudo invocations
/// only. The execution host resolves and displays the executable before Run.
fn reviewed_sudo(command: &str) -> Option<Vec<String>> {
    let words = literal_words(command)?;
    let argv = match words.as_slice() {
        [shell, option, script]
            if matches!(
                shell.as_str(),
                "sh" | "bash"
                    | "zsh"
                    | "/bin/sh"
                    | "/bin/bash"
                    | "/bin/zsh"
                    | "/usr/bin/sh"
                    | "/usr/bin/bash"
                    | "/usr/bin/zsh"
            ) && matches!(option.as_str(), "-c" | "-lc") =>
        {
            literal_words(script)?
        }
        _ => words,
    };
    if !matches!(
        argv.first()?.as_str(),
        "sudo" | "/usr/bin/sudo" | "/bin/sudo"
    ) {
        return None;
    }
    let mut args = argv[1..].iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => return args.next().is_some().then_some(argv),
            // These options select a user or group without changing how sudo reads a password.
            "-u" | "-g" | "--user" | "--group" => {
                args.next()
                    .filter(|arg| !arg.is_empty() && !arg.starts_with('-'))?;
            }
            "-k" => (),
            name if name.split_once('=').is_some_and(|(key, value)| {
                matches!(key, "--user" | "--group") && !value.is_empty()
            }) => {}
            name if !name.is_empty() && !name.starts_with('-') => return Some(argv),
            // Unknown options and options that bypass the interactive password flow
            // are outside this handoff. The original approval stays available.
            _ => return None,
        }
    }
    None
}

fn literal_words(script: &str) -> Option<Vec<String>> {
    let mut quoted = None;
    let mut escaped = false;
    for c in script.chars() {
        if c.is_control() {
            return None;
        }
        if escaped {
            escaped = false;
        } else if c == '\\' && quoted != Some('\'') {
            escaped = true;
        } else if Some(c) == quoted {
            quoted = None;
        } else if quoted.is_none() && matches!(c, '\'' | '"') {
            quoted = Some(c);
        } else if (quoted != Some('\'') && matches!(c, '$' | '`'))
            || (quoted.is_none() && ";&|<>*?()[]{}~#".contains(c))
        {
            return None;
        }
    }
    if quoted.is_some() || escaped {
        return None;
    }
    shlex::split(script).filter(|argv| !argv.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{CommandApproval, approved_sudo, reviewed_sudo};

    #[test]
    fn accepts_literal_sudo_and_preserves_argument_boundaries() {
        assert_eq!(
            reviewed_sudo(r#"/bin/bash -lc "sudo -u root -- printf 'hello world'""#).unwrap(),
            ["sudo", "-u", "root", "--", "printf", "hello world"]
        );
        assert_eq!(
            reviewed_sudo(r#"sudo printf 'x; y'"#).unwrap(),
            ["sudo", "printf", "x; y"]
        );
    }

    #[test]
    fn handoff_requires_an_absolute_execution_directory_from_the_approval() {
        let mut approval = CommandApproval {
            command: "sudo id".into(),
            cwd: None,
            decline: 0,
        };
        assert!(approved_sudo(&approval).is_none());
        approval.cwd = Some("relative".into());
        assert!(approved_sudo(&approval).is_none());
        approval.cwd = Some("/host/project".into());
        let (cwd, argv) = approved_sudo(&approval).unwrap();
        assert_eq!(cwd, std::path::Path::new("/host/project"));
        assert_eq!(argv, ["sudo", "id"]);
    }

    #[test]
    fn leaves_scripts_and_other_password_flows_to_the_normal_approval() {
        for command in [
            "sudo",
            "./sudo id",
            "/tmp/sudo id",
            "sudo -n id",
            "sudo --non-interactive id",
            "sudo -S id",
            "sudo -A id",
            "sudo -s",
            "sudo -u -n id",
            "sudo --user= id",
            "sudo id && touch x",
            "sudo cat $HOME/file",
            "sudo cat `pwd`",
            "sudo echo id\n",
            r#"/bin/bash -lc "touch x; sudo id""#,
        ] {
            assert!(reviewed_sudo(command).is_none(), "{command}");
        }
    }
}
