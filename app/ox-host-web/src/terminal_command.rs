//! Identify a literal sudo invocation eligible for a reviewed terminal handoff.

use ox_desk_core::asks::CommandApproval;
use std::path::{Path, PathBuf};

const SYSTEM_SUDO_PATHS: [&str; 3] = ["/usr/bin/sudo", "/bin/sudo", "/run/wrappers/bin/sudo"];

/// Resolve sudo to a system-managed path, including the wrapper on NixOS.
pub fn system_sudo_path(program: &Path) -> Option<PathBuf> {
    let resolved = program.canonicalize().ok()?;
    SYSTEM_SUDO_PATHS
        .iter()
        .any(|path| {
            Path::new(path)
                .canonicalize()
                .is_ok_and(|path| path == resolved)
        })
        .then_some(resolved)
}

/// Only use an execution directory from the runtime's approval. The path
/// belongs to the execution host, so its existence is checked there.
pub fn approved_sudo(approval: &CommandApproval) -> Option<(&Path, Vec<String>)> {
    let cwd = approval.cwd.as_deref().filter(|cwd| cwd.is_absolute())?;
    let codex_action = approval
        .codex_execution
        .as_ref()
        .and_then(|execution| execution.action.as_deref());
    let outer = literal_words(&approval.command)?;
    let argv = match outer.as_slice() {
        [shell, flag, script]
            if matches!(
                shell.as_str(),
                "/bin/bash"
                    | "/usr/bin/bash"
                    | "/bin/zsh"
                    | "/usr/bin/zsh"
                    | "/bin/sh"
                    | "/usr/bin/sh"
                    | "bash"
                    | "zsh"
                    | "sh"
            ) && matches!(flag.as_str(), "-c" | "-lc")
                && codex_action == Some(script.as_str()) =>
        {
            literal_words(script)?
        }
        _ => outer,
    };
    Some((cwd, reviewed_sudo(argv)?))
}

/// A paired command handoff deliberately supports literal sudo invocations
/// only. The execution host resolves and displays the executable before Run.
fn reviewed_sudo(argv: Vec<String>) -> Option<Vec<String>> {
    let program = argv.first()?.as_str();
    if program != "sudo" && !SYSTEM_SUDO_PATHS.contains(&program) {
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
    use super::{CommandApproval, approved_sudo};
    use ox_desk_core::asks::CodexApprovalExecution;

    fn reviewed_sudo(command: &str) -> Option<Vec<String>> {
        approved_sudo(&CommandApproval {
            command: command.into(),
            cwd: Some("/project".into()),
            decline: 0,
            allow_once: None,
            codex_execution: None,
        })
        .map(|(_, argv)| argv)
    }

    #[test]
    fn accepts_literal_sudo_and_preserves_argument_boundaries() {
        assert_eq!(
            reviewed_sudo("sudo -u root -- printf 'hello world'").unwrap(),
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
            allow_once: None,
            codex_execution: None,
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
    fn unwraps_only_the_shell_that_corresponds_to_a_native_codex_action() {
        let mut approval = CommandApproval {
            command: "/usr/bin/bash -lc 'sudo -- true'".into(),
            cwd: Some("/project".into()),
            decline: 1,
            allow_once: None,
            codex_execution: None,
        };
        assert!(approved_sudo(&approval).is_none());
        approval.codex_execution = Some(CodexApprovalExecution {
            action: Some("sudo -- true".into()),
            cancels_turn: true,
        });
        assert_eq!(approved_sudo(&approval).unwrap().1, ["sudo", "--", "true"]);
        approval.codex_execution.as_mut().unwrap().action = Some("sudo -- id".into());
        assert!(approved_sudo(&approval).is_none());
        let script = "bash -lc 'sudo -- true'";
        approval.command = shlex::try_join(["/usr/bin/bash", "-lc", script]).unwrap();
        approval.codex_execution.as_mut().unwrap().action = Some(script.into());
        assert!(approved_sudo(&approval).is_none());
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
            r#"/bin/bash -lc "sudo id""#,
            r#"/bin/bash -lc "touch x; sudo id""#,
        ] {
            assert!(reviewed_sudo(command).is_none(), "{command}");
        }
    }
}
