//! A portable identity for matching registered checkouts without disclosing their URLs.
use super::{git, line, run};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    env,
    ffi::OsString,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
use url::{Host, Url};

const ORIGIN_CACHE_CAPACITY: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    path: PathBuf,
    meta: Option<(u64, u64, u64, i64, i64, i64, i64)>,
}

impl FileStamp {
    fn capture(path: PathBuf) -> Self {
        let meta = fs::metadata(&path).ok().map(|m| {
            (
                m.dev(),
                m.ino(),
                m.len(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
        });
        Self { path, meta }
    }

    fn matches(&self) -> bool {
        Self::capture(self.path.clone()).meta == self.meta
    }
}

struct CachedOrigin {
    home: Option<OsString>,
    xdg_config_home: Option<OsString>,
    stamps: Vec<FileStamp>,
    origin: Option<String>,
}

#[derive(Default)]
struct OriginCache {
    entries: HashMap<PathBuf, CachedOrigin>,
    order: VecDeque<PathBuf>,
}

impl OriginCache {
    fn get(&self, project: &Path) -> Option<Option<String>> {
        if env::var_os("GIT_CONFIG_GLOBAL").is_some()
            || env::var_os("GIT_CONFIG_SYSTEM").is_some()
            || env::var_os("GIT_CONFIG_NOSYSTEM").is_some()
        {
            return None;
        }
        let entry = self.entries.get(project)?;
        if entry.home != env::var_os("HOME")
            || entry.xdg_config_home != env::var_os("XDG_CONFIG_HOME")
        {
            return None;
        }
        entry
            .stamps
            .iter()
            .all(FileStamp::matches)
            .then(|| entry.origin.clone())
    }

    fn put(
        &mut self,
        project: PathBuf,
        home: Option<OsString>,
        xdg_config_home: Option<OsString>,
        stamps: Vec<FileStamp>,
        origin: Option<String>,
    ) {
        if !self.entries.contains_key(&project) {
            if self.entries.len() >= ORIGIN_CACHE_CAPACITY
                && let Some(evicted) = self.order.pop_front()
            {
                self.entries.remove(&evicted);
            }
            self.order.push_back(project.clone());
        }
        self.entries.insert(
            project,
            CachedOrigin {
                home,
                xdg_config_home,
                stamps,
                origin,
            },
        );
    }
}

static ORIGIN_CACHE: LazyLock<Mutex<OriginCache>> = LazyLock::new(Mutex::default);

enum GitDirLookup {
    Found {
        dot_git_file: Option<PathBuf>,
        git_dir: PathBuf,
        common_dir: PathBuf,
    },
    NotARepo,
    Uncacheable,
}

fn resolve_git_dirs(project: &Path) -> GitDirLookup {
    for ancestor in project.ancestors() {
        let dot_git = ancestor.join(".git");
        let Ok(meta) = fs::symlink_metadata(&dot_git) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            return GitDirLookup::Uncacheable;
        }
        if meta.is_dir() {
            return GitDirLookup::Found {
                dot_git_file: None,
                git_dir: dot_git.clone(),
                common_dir: dot_git,
            };
        }
        if meta.is_file() {
            let Ok(text) = fs::read_to_string(&dot_git) else {
                return GitDirLookup::Uncacheable;
            };
            let Some(raw) = text
                .lines()
                .next()
                .and_then(|line| line.strip_prefix("gitdir:"))
                .map(str::trim)
            else {
                return GitDirLookup::Uncacheable;
            };
            let raw_path = Path::new(raw);
            let git_dir = if raw_path.is_absolute() {
                raw_path.to_path_buf()
            } else {
                ancestor.join(raw_path)
            };
            let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
                Ok(rel) => {
                    let rel = rel.trim();
                    let rel_path = Path::new(rel);
                    if rel_path.is_absolute() {
                        rel_path.to_path_buf()
                    } else {
                        git_dir.join(rel_path)
                    }
                }
                Err(_) => git_dir.clone(),
            };
            return GitDirLookup::Found {
                dot_git_file: Some(dot_git),
                git_dir,
                common_dir,
            };
        }
        return GitDirLookup::Uncacheable;
    }
    GitDirLookup::NotARepo
}

fn config_uses_includes(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let lower = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
    lower.contains("[include]") || lower.contains("[includeif")
}

/// Build filesystem stamps covering every file that can affect
/// `git -C <project> remote get-url origin`. Returns `None` when the
/// environment or git config uses overrides/includes we decline to cache.
fn origin_cache_stamps(project: &Path) -> Option<Vec<FileStamp>> {
    if env::var_os("GIT_CONFIG_GLOBAL").is_some()
        || env::var_os("GIT_CONFIG_SYSTEM").is_some()
        || env::var_os("GIT_CONFIG_NOSYSTEM").is_some()
    {
        return None;
    }
    let mut watched = Vec::new();
    let mut configs = Vec::new();
    match resolve_git_dirs(project) {
        GitDirLookup::Found {
            dot_git_file,
            git_dir,
            common_dir,
        } => {
            // Also watch `project/.git` if `project` is a subdirectory of a repo,
            // so initializing a nested repo inside `project` invalidates immediately.
            let nested_dot_git = project.join(".git");
            if nested_dot_git != git_dir && dot_git_file.as_ref() != Some(&nested_dot_git) {
                watched.push(nested_dot_git);
            }
            if let Some(dot_git_file) = dot_git_file {
                watched.push(dot_git_file);
            }
            let common_config = common_dir.join("config");
            configs.push(common_config.clone());
            watched.push(common_config);
            if git_dir != common_dir {
                let worktree_config = git_dir.join("config.worktree");
                configs.push(worktree_config.clone());
                watched.push(worktree_config);
                let local_config = git_dir.join("config");
                configs.push(local_config.clone());
                watched.push(local_config);
            }
        }
        GitDirLookup::NotARepo => {
            // Not inside a git repo: stamp every ancestor directory so creating
            // `.git` at any level invalidates the cached `None` immediately.
            for ancestor in project.ancestors() {
                watched.push(ancestor.to_path_buf());
            }
        }
        GitDirLookup::Uncacheable => return None,
    }
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        let user_gitconfig = home.join(".gitconfig");
        configs.push(user_gitconfig.clone());
        watched.push(user_gitconfig);
        let xdg_gitconfig = env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("git/config");
        configs.push(xdg_gitconfig.clone());
        watched.push(xdg_gitconfig);
    }
    let system_gitconfig = PathBuf::from("/etc/gitconfig");
    configs.push(system_gitconfig.clone());
    watched.push(system_gitconfig);
    if configs.iter().any(|path| config_uses_includes(path)) {
        return None;
    }
    Some(watched.into_iter().map(FileStamp::capture).collect())
}

pub fn repository_id(project: &Path) -> Option<String> {
    identity(&origin(project)?)
}

fn origin(project: &Path) -> Option<String> {
    if let Ok(cache) = ORIGIN_CACHE.lock()
        && let Some(cached) = cache.get(project)
    {
        return cached;
    }
    let home = env::var_os("HOME");
    let xdg_config_home = env::var_os("XDG_CONFIG_HOME");
    let stamps = origin_cache_stamps(project);
    let computed = origin_uncached(project);
    if let Some(stamps) = stamps
        && let Ok(mut cache) = ORIGIN_CACHE.lock()
    {
        cache.put(
            project.to_path_buf(),
            home,
            xdg_config_home,
            stamps,
            computed.clone(),
        );
    }
    computed
}

fn origin_uncached(project: &Path) -> Option<String> {
    let origin = line(run(git(project).args(["remote", "get-url", "origin"])).ok()?).ok()?;
    Some(origin.to_str()?.to_owned())
}

/// A repository as a person names it and as hosts match it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    /// Such as `github.com/owner/repo`, without credentials, scheme or `.git`.
    pub display: String,
    /// The same identity `repository_id` gives a checkout of it.
    pub id: String,
}

/// The repository of a checkout's `origin` remote.
pub fn origin_repository(project: &Path) -> Option<Repository> {
    remote_repository(&origin(project)?)
}

/// Reads what a person typed for a repository: `owner/repo` (on GitHub),
/// `host/owner/repo`, an https, ssh or git URL, or an scp-style `git@host:owner/repo`.
pub fn repository(input: &str) -> Option<Repository> {
    remote_repository(&typed(input)?)
}

/// The remote a typed repository names.
fn typed(input: &str) -> Option<String> {
    let input = input.trim();
    if input.contains("://") || input.contains(':') {
        return Some(input.to_owned());
    }
    let parts: Vec<_> = input.trim_end_matches('/').split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || matches!(*p, "." | ".."))
    {
        return None;
    }
    match parts.as_slice() {
        [owner, _] if !owner.contains('.') => Some(format!("https://github.com/{input}")),
        [host, _, ..] if host.contains('.') => Some(format!("https://{input}")),
        _ => None,
    }
}

/// Whether `display`, typed back in, names the repository with identity `id`.
fn reads_back(display: &str, id: &str) -> bool {
    typed(display).and_then(|r| identity(&r)).as_deref() == Some(id)
}

/// The display is the short `host/path` where that reads back as the same repository,
/// and otherwise keeps the scheme, port, SSH login or absolute scp path that tells it
/// apart, so saving the shown text again does not change the identity. Passwords, HTTP
/// user names and the whole query never appear: any of them can be a credential. A
/// remote whose query is part of its identity therefore does not read back; the edit
/// path keeps its identity by leaving an unchanged display as saved.
fn remote_repository(remote: &str) -> Option<Repository> {
    let parsed = parse(remote)?;
    let id = digest(&parsed);
    let short = format!("{}/{}", parsed.host, parsed.path);
    let display = [short.clone(), full(&parsed, remote.contains("://"))]
        .into_iter()
        .find(|d| reads_back(d, &id))
        .unwrap_or_else(|| full(&parsed, remote.contains("://")));
    Some(Repository { display, id })
}

/// Everything identity-bearing in `parsed`, as a URL or in scp form.
fn full(parsed: &Parsed, url_form: bool) -> String {
    let Parsed {
        url,
        absolute_scp,
        host,
        port,
        path,
    } = parsed;
    let login = match (url.scheme(), url.username()) {
        ("ssh", name) if !matches!(name, "" | "git") => format!("{name}@"),
        _ => String::new(),
    };
    if !url_form {
        let root = if *absolute_scp { "/" } else { "" };
        return format!("{login}{host}:{root}{path}");
    }
    let port = port.map(|p| format!(":{p}")).unwrap_or_default();
    // No query: any parameter can carry a credential (`?api_key=…`), and the display
    // is saved and sent to paired clients.
    format!("{}://{login}{host}{port}/{path}", url.scheme())
}

struct Parsed {
    url: Url,
    absolute_scp: bool,
    host: Host,
    port: Option<u16>,
    path: String,
}

pub(super) fn identity(remote: &str) -> Option<String> {
    Some(digest(&parse(remote)?))
}

fn parse(remote: &str) -> Option<Parsed> {
    if remote.chars().any(char::is_control) {
        return None;
    }
    let (url, absolute_scp) = if remote.contains("://") {
        (Url::parse(remote).ok()?, false)
    } else {
        // Colons inside a bracketed IPv6 address belong to the authority.
        let separator = if let Some(close) = remote.find(']') {
            remote[close + 1..].starts_with(':').then_some(close + 1)?
        } else {
            remote.find(':')?
        };
        let (authority, path) = remote.split_at(separator);
        let path = &path[1..];
        if authority.is_empty() || authority.contains(['/', '?', '#']) || path.starts_with(':') {
            return None;
        }
        let mut url = Url::parse(&format!("ssh://{authority}/")).ok()?;
        // Unlike HTTP URLs, scp-style paths can literally contain a question mark or hash.
        url.set_path(path.trim_start_matches('/'));
        (url, path.starts_with('/'))
    };
    let default_port = match url.scheme() {
        "https" => 443,
        "http" => 80,
        "ssh" => 22,
        "git" => 9418,
        _ => return None,
    };
    let host = Host::parse(url.host_str()?).ok()?;
    match &host {
        Host::Domain(name)
            if name.trim_end_matches('.') == "localhost"
                || name.trim_end_matches('.').ends_with(".localhost") =>
        {
            return None;
        }
        Host::Ipv4(ip) if ip.is_loopback() || ip.is_unspecified() => return None,
        Host::Ipv6(ip)
            if ip.is_loopback()
                || ip.is_unspecified()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v| v.is_loopback() || v.is_unspecified()) =>
        {
            return None;
        }
        _ => (),
    }
    let port = url.port().filter(|&p| p != default_port);
    let path = url.path().trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.is_empty() {
        return None;
    }
    // GitHub identifies an owner and repository case-insensitively.
    let path = if matches!(&host, Host::Domain(h) if h == "github.com") {
        path.to_ascii_lowercase()
    } else {
        path.to_owned()
    };
    Some(Parsed {
        absolute_scp,
        host,
        port,
        path,
        url,
    })
}

fn digest(parsed: &Parsed) -> String {
    let Parsed {
        url,
        absolute_scp,
        host,
        port,
        path,
    } = parsed;
    // On a generic SSH server a named login can select a different home repository.
    let user = match (url.scheme(), url.username()) {
        ("ssh", name) if !matches!(name, "" | "git") => name,
        _ => "",
    };
    let port = port
        .map(|p| format!("{}:{p}", url.scheme()))
        .unwrap_or_default();
    // An explicit absolute scp path can name a different checkout from the
    // home-relative namespace used by the usual git@host:owner/repo form.
    let namespace = if *absolute_scp {
        "absolute-scp"
    } else {
        "repository"
    };
    let name = format!("ox-repository-v1\0{namespace}\0{host}\0{port}\0{user}\0{path}");
    let mut digest = Sha256::new();
    digest.update(name);
    // Query parameters can address different repositories on one Git server.
    for (key, value) in url.query_pairs() {
        if matches!(key.as_ref(), "access_token" | "token") {
            continue;
        }
        for field in [key, value] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
    }
    format!("{:x}", digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_origins_match_without_transport_credentials() {
        assert_eq!(
            identity("git@github.com:Owner/Repo.git"),
            identity("https://github.com/owner/repo")
        );
        let id = identity("git@EXAMPLE.test:owner/Ox.git").unwrap();
        for remote in [
            "ssh://git@example.test:22/owner/Ox.git/",
            "https://user:password@example.test:443/owner/Ox?token=secret",
            "git://example.test/owner/Ox.git",
        ] {
            assert_eq!(identity(remote).as_deref(), Some(id.as_str()));
        }
        for remote in [
            "https://example.test/owner/ox",
            "ssh://git@example.test:8022/owner/Ox",
            "https://another.test/owner/Ox",
            "guest@example.test:owner/Ox",
            "git@example.test:/owner/Ox.git",
            "git@example.test:owner/Ox?token=different",
            "https://example.test/owner/Ox?repository=elsewhere",
        ] {
            assert_ne!(identity(remote).as_deref(), Some(id.as_str()));
        }
        for path in [
            "../Ox",
            "/tmp/clone:ox",
            "file:///tmp/Ox",
            "ext::git",
            "http://127.0.0.1/r",
            "ssh://localhost/r",
            "git@127.0.0.1:r",
            "https://[::1]/r",
        ] {
            assert!(identity(path).is_none());
        }
    }

    #[test]
    fn typed_repositories_match_their_checkouts() {
        let ox = identity("git@github.com:oxstack/ox.git").unwrap();
        for typed in [
            "oxstack/ox",
            "OxStack/OX",
            "github.com/oxstack/ox",
            "https://github.com/oxstack/ox.git",
            "git@github.com:oxstack/ox.git",
            "ssh://git@github.com/oxstack/ox",
            " oxstack/ox/ ",
        ] {
            assert_eq!(
                repository(typed),
                Some(Repository {
                    display: "github.com/oxstack/ox".into(),
                    id: ox.clone(),
                }),
                "{typed}"
            );
        }
        let other = repository("https://git.example.test:8443/Team/Tool.git").unwrap();
        // `host:8443/...` would read back as an scp path, so the port keeps its scheme.
        assert_eq!(other.display, "https://git.example.test:8443/Team/Tool");
        assert_eq!(
            Some(other.id),
            identity("https://git.example.test:8443/Team/Tool")
        );
        assert_eq!(
            repository("git.example.test/Team/Tool").unwrap().display,
            "git.example.test/Team/Tool"
        );
        for bad in [
            "",
            "ox",
            "/tmp/ox",
            "../ox",
            "a//b",
            "./a/b",
            "file:///tmp/ox",
            "localhost/a/b",
        ] {
            assert_eq!(repository(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_display_reads_back_as_the_same_repository() {
        for typed in [
            "oxstack/ox",
            "github.com/OxStack/OX",
            "git.example.test/Team/Tool",
            "https://github.com/oxstack/ox.git",
            "https://git.example.test:8443/Team/Tool",
            "http://git.example.test:8080/Team/Tool",
            "https://user:secret@git.example.test/Team/Tool?token=t",
            "ssh://git@git.example.test:2222/Team/Tool.git",
            "ssh://deploy@git.example.test/Team/Tool",
            "ssh://deploy@git.example.test:2222/Team/Tool",
            "git://git.example.test:9419/Team/Tool",
            "git@github.com:oxstack/ox.git",
            "git@git.example.test:Team/Tool.git",
            "guest@git.example.test:Team/Tool",
            "git@git.example.test:/srv/Team/Tool.git",
            "git@git.example.test:8443/Team/Tool",
            "git@[2001:db8::1]:Team/Tool",
            "https://[2001:db8::1]:8443/Team/Tool",
        ] {
            let first = repository(typed).unwrap_or_else(|| panic!("{typed}"));
            let again = repository(&first.display).unwrap_or_else(|| panic!("{}", first.display));
            assert_eq!(again, first, "{typed} -> {}", first.display);
            for secret in ["secret", "token=", "access_token"] {
                assert!(!first.display.contains(secret), "{}", first.display);
            }
        }
        // A query can carry a credential under any name, so none of it is displayed,
        // even where it is part of the identity.
        for (remote, display) in [
            (
                "https://git.example.test/repo?api_key=SECRET",
                "https://git.example.test/repo",
            ),
            (
                "https://git.example.test:8443/Team/Tool?repository=elsewhere&access_token=t",
                "https://git.example.test:8443/Team/Tool",
            ),
            (
                "https://PAT@git.example.test/Team/Tool?private_token=SECRET",
                "https://git.example.test/Team/Tool",
            ),
        ] {
            let shown = remote_repository(remote).unwrap().display;
            assert_eq!(shown, display, "{remote}");
        }
        assert_eq!(
            repository("ssh://deploy@git.example.test/Team/Tool")
                .unwrap()
                .display,
            "ssh://deploy@git.example.test/Team/Tool"
        );
        assert_eq!(
            repository("git@git.example.test:/srv/Tool")
                .unwrap()
                .display,
            "git.example.test:/srv/Tool"
        );
    }

    #[test]
    fn repository_id_cache_invalidates_on_remote_change_worktree_and_git_init() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir(&repo).unwrap();

        // Initially not a git repo -> None, cached.
        assert_eq!(repository_id(&repo), None);

        // Initializing git and adding origin must invalidate the cached None.
        run(git(&repo).args(["init", "-q"])).unwrap();
        run(git(&repo).args([
            "remote",
            "add",
            "origin",
            "https://github.com/oxstack/ox.git",
        ]))
        .unwrap();
        let expected_ox = identity("https://github.com/oxstack/ox.git").unwrap();
        assert_eq!(repository_id(&repo).as_deref(), Some(expected_ox.as_str()));

        // Second lookup hits the cache and returns the same identity.
        assert_eq!(repository_id(&repo).as_deref(), Some(expected_ox.as_str()));

        // Changing origin URL must invalidate the cached identity.
        run(git(&repo).args([
            "remote",
            "set-url",
            "origin",
            "https://github.com/oxstack/other.git",
        ]))
        .unwrap();
        let expected_other = identity("https://github.com/oxstack/other.git").unwrap();
        assert_ne!(expected_ox, expected_other);
        assert_eq!(
            repository_id(&repo).as_deref(),
            Some(expected_other.as_str())
        );

        // Linked worktrees resolve through `.git` file + `commondir` and track updates.
        run(git(&repo).args(["config", "user.email", "test@example.com"])).unwrap();
        run(git(&repo).args(["config", "user.name", "Test"])).unwrap();
        run(git(&repo).args(["commit", "--allow-empty", "-q", "-m", "init"])).unwrap();
        let wt = dir.path().join("wt");
        run(git(&repo)
            .args(["worktree", "add", "-q", "-b", "wt-branch"])
            .arg(&wt))
        .unwrap();
        assert_eq!(repository_id(&wt).as_deref(), Some(expected_other.as_str()));

        run(git(&repo).args([
            "remote",
            "set-url",
            "origin",
            "https://github.com/oxstack/third.git",
        ]))
        .unwrap();
        let expected_third = identity("https://github.com/oxstack/third.git").unwrap();
        assert_eq!(repository_id(&wt).as_deref(), Some(expected_third.as_str()));
    }
}
