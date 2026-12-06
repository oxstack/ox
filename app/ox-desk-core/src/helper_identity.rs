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
enum Parent {
    Shared,
    Fixed(String),
    AwaitingSession,
    Session(String),
    /// A stock server the host runs for one route, serving all of its sessions.
    /// The host resolves the calling session as the route's sole active one.
    Route,
}
type Binding = (Scope, Parent);
static ACTIVE: LazyLock<Mutex<HashMap<String, Binding>>> = LazyLock::new(Default::default);

pub struct Credential(String);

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
        let parent = explicit("OX_HOST_WORKER_PARENT")
            .map(|id| Parent::Fixed(id.to_owned()))
            .unwrap_or(Parent::Shared);
        let credential = Self::register(scope, parent)?;
        command.env(KEY, &credential.0);
        Ok(Some(credential))
    }

    /// ACP assigns the native session ID when it opens the session.
    pub(crate) fn awaiting_session(scope: Scope) -> io::Result<Self> {
        Self::register(scope, Parent::AwaitingSession)
    }

    /// For the OX tools of a host-owned server that runs every session of `scope`.
    pub fn route(scope: Scope) -> io::Result<Self> {
        Self::register(scope, Parent::Route)
    }

    pub fn environment(&self) -> (&'static str, &str) {
        (KEY, &self.0)
    }

    pub(crate) fn bind_session(&self, id: &str) {
        let mut registry = ACTIVE.lock().unwrap();
        let (_, parent) = registry.get_mut(&self.0).expect("live helper credential");
        assert!(matches!(parent, Parent::AwaitingSession));
        *parent = Parent::Session(id.into());
    }

    fn register(scope: Scope, parent: Parent) -> io::Result<Self> {
        let mut bytes = [0; 32];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let token = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        ACTIVE
            .lock()
            .unwrap()
            .insert(token.clone(), (scope, parent));
        Ok(Self(token))
    }
}

impl Drop for Credential {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap().remove(&self.0);
    }
}

/// ACP can initialize or list its tools while the native session is opening.
pub fn acp_scope(token: &str) -> io::Result<Scope> {
    let registry = ACTIVE.lock().unwrap();
    match registry.get(token) {
        Some((scope, Parent::AwaitingSession | Parent::Session(_) | Parent::Route)) => {
            Ok(scope.clone())
        }
        _ => Err(invalid_identity()),
    }
}

/// Return only the parent bound at launch. A multiplexed gateway must resolve
/// its sole active thread in the host, regardless of any caller-supplied hint.
pub fn verify(token: &str, scope: &Scope, hint: Option<&str>) -> io::Result<Option<String>> {
    let registry = ACTIVE.lock().unwrap();
    if let Some((bound, session)) = registry.get(token)
        && bound == scope
    {
        match session {
            Parent::Shared | Parent::Route => return Ok(None),
            Parent::Fixed(id) if Some(id.as_str()) == hint => return Ok(Some(id.clone())),
            Parent::Session(id) if hint.is_none() => return Ok(Some(id.clone())),
            _ => {}
        }
    }
    Err(invalid_identity())
}

fn invalid_identity() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Invalid hosted helper identity",
    )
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
        assert!(acp_scope(&shared.0).is_err());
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
    #[test]
    fn acp_credential_only_resolves_the_session_bound_by_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let scope = Scope {
            project: dir.path().canonicalize().unwrap(),
            route: crate::runtime::Runtime::Antigravity.route(None),
        };
        let credential = Credential::awaiting_session(scope.clone()).unwrap();
        let (_, token) = credential.environment();
        assert_eq!(acp_scope(token).unwrap(), scope);
        assert!(verify(token, &scope, None).is_err());
        assert!(verify(token, &scope, Some("antigravity:other")).is_err());
        credential.bind_session("antigravity:own");
        assert_eq!(
            verify(token, &scope, None).unwrap().as_deref(),
            Some("antigravity:own")
        );
        assert!(verify(token, &scope, Some("antigravity:other")).is_err());
    }

    #[test]
    fn a_route_credential_opens_tools_for_its_scope_and_names_no_session() {
        let dir = tempfile::tempdir().unwrap();
        let scope = Scope {
            project: dir.path().canonicalize().unwrap(),
            route: crate::runtime::Runtime::OpenCode.route(Some("api/model".into())),
        };
        let credential = Credential::route(scope.clone()).unwrap();
        let (_, token) = credential.environment();
        let token = token.to_owned();
        assert_eq!(acp_scope(&token).unwrap(), scope);
        assert_eq!(verify(&token, &scope, None).unwrap(), None);
        assert_eq!(verify(&token, &scope, Some("hint")).unwrap(), None);
        let other = Scope {
            project: scope.project.join("other"),
            route: scope.route.clone(),
        };
        assert!(verify(&token, &other, None).is_err());
        drop(credential);
        assert!(acp_scope(&token).is_err());
    }
}
