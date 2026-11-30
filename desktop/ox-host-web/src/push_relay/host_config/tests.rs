use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{
    ffi::CString,
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

fn credential() -> String {
    URL_SAFE_NO_PAD.encode([7u8; 32])
}

fn document() -> String {
    format!(
        r#"{{"origin":"https://relay.example","credential":"{}"}}"#,
        credential()
    )
}

fn file_with(content: &str, mode: u32) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE_NAME);
    fs::write(&path, content).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    (dir, path)
}

fn fifo(path: &Path) {
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

#[test]
fn an_absent_file_means_the_built_in_service() {
    let dir = tempfile::tempdir().unwrap();
    for dir in [dir.path().to_path_buf(), dir.path().join("missing")] {
        let client = crate::push_relay::Client::new(load(&dir).unwrap().unwrap()).unwrap();
        assert!(client.is_stateless());
        let built_in = Config::stateless(crate::push_service::DEFAULT_ORIGIN).unwrap();
        assert!(client.matches_config(&built_in));
    }
}

#[test]
fn enabled_false_turns_push_off_and_keeps_the_rest() {
    for content in [
        r#"{"enabled":false}"#.to_owned(),
        r#"{"origin":"https://push.example","enabled":false}"#.to_owned(),
        format!(
            r#"{{"origin":"https://relay.example","credential":"{}","enabled":false}}"#,
            credential()
        ),
    ] {
        let (dir, _) = file_with(&content, 0o600);
        assert!(load(dir.path()).unwrap().is_none(), "{content}");
        assert!(!read_setting(dir.path()).unwrap().enabled);
    }
    // What is kept is still checked, so turning push on cannot fail later.
    let (dir, _) = file_with(r#"{"origin":"http://push.example","enabled":false}"#, 0o600);
    assert_eq!(load(dir.path()).unwrap_err(), LoadError::Origin);
    // A credential is one relay's, so it cannot stand without an origin.
    let (dir, _) = file_with(&format!(r#"{{"credential":"{}"}}"#, credential()), 0o600);
    assert_eq!(load(dir.path()).unwrap_err(), LoadError::Shape);
}

#[test]
fn a_written_setting_reads_back_and_the_default_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let off = Setting {
        enabled: false,
        origin: Some("https://push.example".into()),
        credential: None,
    };
    write_setting(dir.path(), &off).unwrap();
    assert!(read_setting(dir.path()).unwrap() == off);
    let mode = fs::metadata(dir.path().join(FILE_NAME))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    write_setting(dir.path(), &Setting::default()).unwrap();
    assert!(!dir.path().join(FILE_NAME).exists());
    // Removing what is already absent is not an error.
    write_setting(dir.path(), &Setting::default()).unwrap();
}

#[test]
fn a_private_valid_file_enables_the_relay_without_exposing_the_credential() {
    let secret = credential();
    let (dir, _) = file_with(&document(), 0o600);
    let config = load(dir.path()).unwrap().expect("enabled");
    let debug = format!("{config:?}");
    assert!(debug.contains("https://relay.example"));
    assert!(!debug.contains(&secret));
}

#[test]
fn group_or_other_permissions_are_refused() {
    for mode in [0o640, 0o604, 0o660, 0o644] {
        let (dir, _) = file_with(&document(), mode);
        assert_eq!(load(dir.path()).unwrap_err(), LoadError::Unsafe, "{mode:o}");
    }
}

#[test]
fn a_symlink_is_not_followed() {
    let (dir, real) = file_with(&document(), 0o600);
    let link = dir.path().join(FILE_NAME);
    fs::rename(&real, dir.path().join("real.json")).unwrap();
    symlink(dir.path().join("real.json"), &link).unwrap();
    assert_eq!(load(dir.path()).unwrap_err(), LoadError::Unsafe);
}

#[test]
fn a_fifo_is_refused_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    fifo(&dir.path().join(FILE_NAME));
    let state = dir.path().to_owned();
    let (send, receive) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let result = load(&state).map(|config| config.map(|_| ()));
        let _ = send.send(result);
    });
    assert_eq!(
        receive.recv_timeout(Duration::from_secs(10)).unwrap(),
        Err(LoadError::Unsafe)
    );
    thread.join().unwrap();
}

#[test]
fn reads_are_bounded() {
    let base = document();
    let exact = format!("{base}{}", " ".repeat(MAX_CONFIG_BYTES - base.len()));
    let (dir, _) = file_with(&exact, 0o600);
    assert!(load(dir.path()).unwrap().is_some());

    let over = format!("{base}{}", " ".repeat(MAX_CONFIG_BYTES + 1 - base.len()));
    let (dir, _) = file_with(&over, 0o600);
    assert_eq!(load(dir.path()).unwrap_err(), LoadError::TooLarge);
}

#[test]
fn unknown_fields_are_refused_without_echoing_them() {
    let extra = "never-echo-this-value";
    let content = format!(
        r#"{{"origin":"https://relay.example","credential":"{}","extra":"{extra}"}}"#,
        credential()
    );
    let (dir, _) = file_with(&content, 0o600);
    let error = load(dir.path()).unwrap_err();
    assert_eq!(error, LoadError::Shape);
    let rendered = format!("{error} {error:?}");
    assert!(!rendered.contains(extra));
    assert!(!rendered.contains(dir.path().to_str().unwrap()));
}

#[test]
fn malformed_configuration_is_redacted() {
    let secret = "never-echo-this-credential";
    for content in [
        format!(r#"{{"origin":"https://relay.example","credential":"{secret}"}}"#),
        format!(r#"{{"origin":"https://relay.example","credential":"{secret}","#),
        format!(r#"{{"origin":"https://relay.example","credential":{secret}}}"#),
    ] {
        let (dir, _) = file_with(&content, 0o600);
        let error = load(dir.path()).unwrap_err();
        let rendered = format!("{error} {error:?}");
        assert!(!rendered.contains(secret), "{rendered}");
        assert!(!rendered.contains(dir.path().to_str().unwrap()));
    }
}

#[test]
fn the_shape_is_an_origin_and_an_optional_credential() {
    for content in [
        r#"{"origin":"https://relay.example","credential":null,"extra":1}"#,
        r#"{"origin":"https://relay.example","credential":5}"#,
        r#"{"credential":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
        r#"{"origin":5,"credential":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
        r#"["https://relay.example","AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"]"#,
        r#"{"origin":"https://relay.example","origin":"https://relay.example","credential":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
        r#"{"origin":"https://relay.example","credential":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","credential":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
    ] {
        let (dir, _) = file_with(content, 0o600);
        assert_eq!(load(dir.path()).unwrap_err(), LoadError::Shape);
    }
}

#[test]
fn a_file_with_only_an_origin_names_a_stateless_worker() {
    let (dir, _) = file_with(r#"{"origin":"https://push.example"}"#, 0o600);
    let config = load(dir.path()).unwrap().unwrap();
    let client = crate::push_relay::Client::new(config).unwrap();
    assert!(client.is_stateless());

    let (dir, _) = file_with(r#"{"origin":"http://push.example"}"#, 0o600);
    assert_eq!(load(dir.path()).unwrap_err(), LoadError::Origin);
}
