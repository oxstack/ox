//! Put the `ox` inside a Finder-installed OX Desktop on the terminal's PATH.
//!
//! The installer writes `~/.local/bin/ox` itself. A copy dragged out of the DMG
//! keeps its CLI inside the application, where no shell looks for it.
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const MARKER: &str = "# OX Desktop command line launcher";

/// The CLI inside the application that holds `executable`, when a launcher may
/// name it: a mounted disk image and a translocated copy have no lasting path.
pub fn bundled_cli(executable: &Path) -> Option<PathBuf> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let lasting = !bundle.starts_with("/Volumes")
        && !bundle
            .components()
            .any(|part| part.as_os_str() == "AppTranslocation");
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app"
        && lasting)
        .then(|| macos.join("ox"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Missing,
    /// The launcher starts this application's CLI.
    Installed,
    /// A launcher for an application at another path, or a link to nothing.
    Stale,
    /// Another `ox`, such as the installer's. It is left alone.
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launcher {
    cli: PathBuf,
    path: PathBuf,
}

impl Launcher {
    pub fn new(cli: PathBuf, home: &Path) -> Self {
        Self {
            cli,
            path: home.join(".local/bin/ox"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A script instead of a symbolic link: macOS reports a linked executable
    /// at the link's path, and the CLI finds its host and Desktop beside itself.
    fn script(&self) -> Vec<u8> {
        let mut script = format!("#!/bin/sh\n{MARKER}\nexec '").into_bytes();
        for &byte in self.cli.as_os_str().as_encoded_bytes() {
            if byte == b'\'' {
                script.extend_from_slice(b"'\\''");
            } else {
                script.push(byte);
            }
        }
        script.extend_from_slice(b"' \"$@\"\n");
        script
    }

    pub fn status(&self) -> Status {
        if self.path.symlink_metadata().is_err() {
            return Status::Missing;
        }
        match fs::read(&self.path) {
            Ok(text) if text == self.script() => Status::Installed,
            Ok(text) if text.len() < 8192 && contains(&text, MARKER.as_bytes()) => Status::Stale,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Status::Stale,
            _ => Status::Other,
        }
    }

    pub fn install(&self) -> io::Result<()> {
        if self.status() == Status::Other {
            return Err(io::Error::other(format!(
                "{} is another ox installation.",
                self.path.display()
            )));
        }
        let directory = self.path.parent().expect("the launcher has a directory");
        fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(&self.script())?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
        file.persist(&self.path).map_err(|e| e.error)?;
        Ok(())
    }
}

fn contains(text: &[u8], needle: &[u8]) -> bool {
    text.windows(needle.len()).any(|window| window == needle)
}

/// The command that adds the launcher's directory to PATH, as the installer prints it.
pub fn path_command(shell: Option<&OsStr>) -> &'static str {
    let name = shell
        .map(Path::new)
        .and_then(Path::file_name)
        .and_then(OsStr::to_str);
    match name {
        Some("fish") => "fish_add_path ~/.local/bin",
        Some("bash") if cfg!(target_os = "macos") => {
            "echo 'export PATH=\"$HOME/.local/bin:$PATH\"' >> ~/.bash_profile"
        }
        Some("bash") => "echo 'export PATH=\"$HOME/.local/bin:$PATH\"' >> ~/.bashrc",
        Some("zsh") => "echo 'export PATH=\"$HOME/.local/bin:$PATH\"' >> ~/.zshrc",
        None if cfg!(target_os = "macos") => {
            "echo 'export PATH=\"$HOME/.local/bin:$PATH\"' >> ~/.zshrc"
        }
        _ => "echo 'export PATH=\"$HOME/.local/bin:$PATH\"' >> ~/.profile",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn only_an_application_at_a_lasting_path_offers_its_cli() {
        let cli = |path: &str| bundled_cli(Path::new(path));
        assert_eq!(
            cli("/Applications/OX Desktop.app/Contents/MacOS/ox-desktop"),
            Some("/Applications/OX Desktop.app/Contents/MacOS/ox".into())
        );
        assert_eq!(
            cli("/Users/a/Applications/Renamed.app/Contents/MacOS/ox-desktop"),
            Some("/Users/a/Applications/Renamed.app/Contents/MacOS/ox".into())
        );
        assert_eq!(
            cli("/Volumes/OX Desktop/OX Desktop.app/Contents/MacOS/ox-desktop"),
            None
        );
        assert_eq!(
            cli(
                "/private/var/folders/x/AppTranslocation/1/d/OX Desktop.app/Contents/MacOS/ox-desktop"
            ),
            None
        );
        assert_eq!(cli("/home/a/.local/bin/ox-desktop"), None);
    }

    #[test]
    fn the_launcher_runs_the_bundled_cli_from_its_own_path_with_every_argument() {
        let home = tempfile::tempdir().unwrap();
        let macos = home.path().join("It's OX $HOME.app/Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        let cli = macos.join("ox");
        std::os::unix::fs::symlink("/bin/echo", &cli).unwrap();
        let launcher = Launcher::new(cli, home.path());
        assert_eq!(launcher.status(), Status::Missing);
        launcher.install().unwrap();
        assert_eq!(launcher.status(), Status::Installed);
        assert_eq!(launcher.path(), home.path().join(".local/bin/ox"));
        let mode = launcher.path().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);

        // A sibling test's child can hold this new file open for writing until its
        // exec, so the shell reads the launcher here; a terminal executes it.
        let output = Command::new("/bin/sh")
            .arg(launcher.path())
            .args(["host", "project", "add", "a b"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"host project add a b\n");
    }

    #[test]
    fn a_moved_application_replaces_its_launcher_and_another_ox_is_kept() {
        let home = tempfile::tempdir().unwrap();
        let old = Launcher::new(
            "/Applications/Old.app/Contents/MacOS/ox".into(),
            home.path(),
        );
        old.install().unwrap();
        let new = Launcher::new(
            "/Applications/New.app/Contents/MacOS/ox".into(),
            home.path(),
        );
        assert_eq!(new.status(), Status::Stale);
        new.install().unwrap();
        assert_eq!(new.status(), Status::Installed);
        assert_eq!(old.status(), Status::Stale);

        fs::remove_file(new.path()).unwrap();
        std::os::unix::fs::symlink(home.path().join("gone"), new.path()).unwrap();
        assert_eq!(new.status(), Status::Stale);
        new.install().unwrap();
        assert_eq!(new.status(), Status::Installed);

        fs::write(new.path(), b"\x7fELF an installed ox").unwrap();
        assert_eq!(new.status(), Status::Other);
        assert!(new.install().is_err());
        assert_eq!(fs::read(new.path()).unwrap(), b"\x7fELF an installed ox");
    }

    #[test]
    fn the_path_command_matches_the_shell() {
        let command = |shell: &str| path_command(Some(OsStr::new(shell)));
        assert!(command("/bin/zsh").ends_with(">> ~/.zshrc"));
        assert_eq!(
            command("/opt/homebrew/bin/fish"),
            "fish_add_path ~/.local/bin"
        );
        assert!(command("/bin/dash").ends_with(">> ~/.profile"));
    }
}
