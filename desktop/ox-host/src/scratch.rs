//! Scratch folders: a new empty directory for a session that belongs to no project.
//! OX never deletes them.
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

/// Where scratch folders are made: `OX_SCRATCH_DIR` when it is set (it must be an
/// absolute path), else `~/ox-threads`.
pub(crate) fn root(env: impl Fn(&str) -> Option<OsString>) -> io::Result<PathBuf> {
    if let Some(dir) = env("OX_SCRATCH_DIR").filter(|v| !v.is_empty()) {
        let dir = PathBuf::from(dir);
        return if dir.is_absolute() {
            Ok(dir)
        } else {
            Err(io::Error::other(format!(
                "OX_SCRATCH_DIR must be an absolute path, not {}.",
                dir.display()
            )))
        };
    }
    env("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|home| home.join("ox-threads"))
        .ok_or_else(|| {
            io::Error::other("Set HOME to an absolute directory to make scratch folders.")
        })
}

pub(crate) fn root_from_env() -> io::Result<PathBuf> {
    root(|n| std::env::var_os(n))
}

/// Makes `<root>/<YYYY-MM-DD>-<8 hex>`, creating the root if needed, and returns its
/// canonical path. A name already taken is never reused.
pub(crate) fn create(root: &Path, today: &str) -> Result<PathBuf, String> {
    let failed = |e: io::Error| {
        format!(
            "OX could not make a scratch folder in {}: {e}. Set OX_SCRATCH_DIR to a folder you can write to.",
            root.display()
        )
    };
    fs::create_dir_all(root).map_err(failed)?;
    for _ in 0..16 {
        let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let dir = root.join(format!("{today}-{suffix}"));
        match fs::create_dir(&dir) {
            Ok(()) => return dir.canonicalize().map_err(failed),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(failed(e)),
        }
    }
    Err(failed(io::Error::other("every name tried was taken")))
}

/// Today's date in UTC as `YYYY-MM-DD`.
pub(crate) fn today() -> String {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400) as i64;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn the_root_is_the_override_else_ox_threads_in_home() {
        let r = |pairs: &[(&str, &str)]| root(env(pairs));
        assert_eq!(
            r(&[("OX_SCRATCH_DIR", "/s"), ("HOME", "/h")]).unwrap(),
            Path::new("/s")
        );
        assert!(r(&[("OX_SCRATCH_DIR", "rel"), ("HOME", "/h")]).is_err());
        assert_eq!(
            r(&[
                ("OX_SCRATCH_DIR", ""),
                ("XDG_DATA_HOME", "/x"),
                ("HOME", "/h")
            ])
            .unwrap(),
            Path::new("/h/ox-threads")
        );
        assert!(r(&[("HOME", "rel")]).is_err());
        assert!(r(&[]).is_err());
    }

    #[test]
    fn each_folder_is_new_empty_and_dated() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("nested/scratch");
        let a = create(&root, "2026-11-30").unwrap();
        let b = create(&root, "2026-11-30").unwrap();
        assert_ne!(a, b);
        for dir in [&a, &b] {
            assert!(dir.is_dir() && dir.is_absolute());
            assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
            let name = dir.file_name().unwrap().to_str().unwrap();
            let (date, hex) = name.rsplit_once('-').unwrap();
            assert_eq!(date, "2026-11-30");
            assert!(hex.len() == 8 && hex.chars().all(|c| c.is_ascii_hexdigit()));
        }
        assert_eq!(a, a.canonicalize().unwrap());
    }

    #[test]
    fn an_unwritable_root_is_a_sentence() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        fs::write(&file, b"").unwrap();
        let message = create(&file.join("scratch"), "2026-11-30").unwrap_err();
        assert!(
            message.starts_with("OX could not make a scratch folder in "),
            "{message}"
        );
        assert!(message.ends_with("Set OX_SCRATCH_DIR to a folder you can write to."));
    }

    #[test]
    fn today_is_a_date() {
        let t = today();
        assert_eq!(t.len(), 10);
        assert!(t.starts_with("20"));
    }
}
