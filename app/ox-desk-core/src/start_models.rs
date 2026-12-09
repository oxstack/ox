//! The model a new subscription session of each harness starts on when nobody
//! chose one for that conversation.
//!
//! Nothing is saved by default: an unset harness starts exactly as its stock
//! client does in a terminal, without `--model`. The host saves an entry when
//! the user explicitly picks a model for a new conversation before its first
//! message, and removes it again when the user picks the harness's own default
//! (Claude Code's `default` row, or the model the runtime marks as its default).
//!
//! OpenCode has no entry: its model is the API route itself, and the project's
//! default route for new threads already remembers that choice.
use crate::runtime::Runtime;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

type Saved = BTreeMap<Runtime, String>;

pub fn path() -> io::Result<PathBuf> {
    crate::desktop_behavior::directory()
        .map(|p| p.join("start_models.json"))
        .ok_or_else(|| io::Error::other("Desktop state directory unavailable"))
}

/// Whether this harness takes a saved start model.
pub fn applies(runtime: Runtime) -> bool {
    runtime != Runtime::OpenCode
}

/// The saved start model for `runtime`, if the user chose one.
pub fn read(runtime: Runtime) -> Option<String> {
    read_at(&path().ok()?, runtime)
}

/// Save (`Some`) or clear (`None`) the start model for `runtime`.
pub fn write(runtime: Runtime, model: Option<&str>) -> io::Result<()> {
    write_at(&path()?, runtime, model)
}

pub(crate) fn read_at(path: &Path, runtime: Runtime) -> Option<String> {
    if !applies(runtime) {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let saved: Saved = serde_json::from_reader(io::BufReader::new(file)).ok()?;
    saved
        .get(&runtime)
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
}

pub(crate) fn write_at(path: &Path, runtime: Runtime, model: Option<&str>) -> io::Result<()> {
    if !applies(runtime) {
        return Ok(());
    }
    let model = model.map(str::trim).filter(|m| !m.is_empty());
    crate::state_file::update_preference_at(path, Saved::new, |mut saved| {
        match model {
            Some(model) => saved.insert(runtime, model.to_owned()),
            None => saved.remove(&runtime),
        };
        saved
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_saved_until_chosen_and_the_default_choice_clears_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("start_models.json");
        for runtime in Runtime::ALL {
            assert_eq!(read_at(&path, runtime), None);
        }
        write_at(&path, Runtime::Claude, Some("opus")).unwrap();
        write_at(&path, Runtime::Codex, Some("gpt-test")).unwrap();
        write_at(&path, Runtime::Antigravity, Some("gemini-test")).unwrap();
        assert_eq!(read_at(&path, Runtime::Claude).as_deref(), Some("opus"));
        assert_eq!(read_at(&path, Runtime::Codex).as_deref(), Some("gpt-test"));
        assert_eq!(
            read_at(&path, Runtime::Antigravity).as_deref(),
            Some("gemini-test")
        );
        write_at(&path, Runtime::Claude, None).unwrap();
        assert_eq!(read_at(&path, Runtime::Claude), None);
        assert_eq!(read_at(&path, Runtime::Codex).as_deref(), Some("gpt-test"));
    }

    #[test]
    fn opencode_keeps_its_model_in_the_route() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("start_models.json");
        write_at(&path, Runtime::OpenCode, Some("provider/model")).unwrap();
        assert!(!path.exists());
        assert_eq!(read_at(&path, Runtime::OpenCode), None);
        assert!(!applies(Runtime::OpenCode));
    }
}
