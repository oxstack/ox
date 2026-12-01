//! Bind a hosted gateway's credential to the scope and session the host launched.
use crate::host_protocol::Scope;
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read},
    process::Command,
    sync::{LazyLock, Mutex},
};

const KEY: &str = "OX_HOST_HELPER_TOKEN";
type Binding = (Scope, Option<String>);
static ACTIVE: LazyLock<Mutex<HashMap<String, Binding>>> = LazyLock::new(Default::default);

pub(crate) struct Credential(String);

impl Credential {
    pub(crate) fn issue(command: &mut Command) -> io::Result<Option<Self>> {
        let explicit = |name: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == name)
                .and_then(|(_, v)| v)
                .and_then(|s| s.to_str())
        };
        let Some(route) = explicit("OX_HOST_WORKER_ROUTE") else {
            return Ok(None);
        };
        let scope = Scope {
            project: command
                .get_current_dir()
                .ok_or_else(|| io::Error::other("Missing helper project"))?
                .canonicalize()?,
            route: serde_json::from_str(route)?,
        };
        let parent = explicit("OX_HOST_WORKER_PARENT").map(str::to_owned);
        let mut bytes = [0; 32];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let token = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        ACTIVE
            .lock()
            .unwrap()
            .insert(token.clone(), (scope, parent));
        command.env(KEY, &token);
        Ok(Some(Self(token)))
    }
}

impl Drop for Credential {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap().remove(&self.0);
    }
}

/// Return only the parent bound at launch. A multiplexed gateway must resolve
/// its sole active thread in the host, regardless of any caller-supplied hint.
pub fn verify(token: &str, scope: &Scope, hint: Option<&str>) -> io::Result<Option<String>> {
    let registry = ACTIVE.lock().unwrap();
    if let Some((bound, session)) = registry.get(token)
        && bound == scope
        && session.as_deref().is_none_or(|id| Some(id) == hint)
    {
        return Ok(session.clone());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Invalid hosted helper identity",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Route;

    #[test]
    fn a_gateway_only_resolves_its_own_scope_and_bound_session() {
        let dir = tempfile::tempdir().unwrap();
        let scope = Scope {
            project: dir.path().canonicalize().unwrap(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut command = Command::new("ox");
        command.current_dir(&scope.project).env(
            "OX_HOST_WORKER_ROUTE",
            serde_json::to_string(&scope.route).unwrap(),
        );
        let shared = Credential::issue(&mut command).unwrap().unwrap();
        assert_eq!(verify(&shared.0, &scope, Some("other")).unwrap(), None);
        command.env("OX_HOST_WORKER_PARENT", "one");
        let single = Credential::issue(&mut command).unwrap().unwrap();
        assert_eq!(
            verify(&single.0, &scope, Some("one")).unwrap().as_deref(),
            Some("one")
        );
        assert!(verify(&single.0, &scope, Some("two")).is_err());
        let wrong = Scope {
            project: scope.project.join("other"),
            route: scope.route.clone(),
        };
        assert!(verify(&single.0, &wrong, Some("one")).is_err());
        let token = single.0.clone();
        drop(single);
        assert!(verify(&token, &scope, Some("one")).is_err());
    }
}
