//! Atomic local JSON preferences shared by the desktop and the headless host.
use serde::Serialize;
use std::{
    fs,
    io::{self, Write},
    path::Path,
};
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".desktop-")
        .tempfile_in(dir)?;
    {
        let mut writer = io::BufWriter::new(&mut temp);
        serde_json::to_writer(&mut writer, value)?;
        writer.flush()?;
    }
    temp.persist(path)?;
    Ok(())
}

pub fn write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".desktop-")
        .tempfile_in(dir)?;
    temp.write_all(bytes)?;
    temp.flush()?;
    temp.persist(path)?;
    Ok(())
}

pub fn update_preference_at<T: serde::de::DeserializeOwned + Serialize>(
    path: &Path,
    initial: impl FnOnce() -> T,
    edit: impl FnOnce(T) -> T,
) -> io::Result<()> {
    try_update_preference_at(path, initial, |current| Ok((edit(current), ())))
}

/// Like `update_preference_at`, but an edit that fails leaves the file as it was.
/// An unreadable file is an error, never replaced.
pub fn try_update_preference_at<T: serde::de::DeserializeOwned + Serialize, R>(
    path: &Path,
    initial: impl FnOnce() -> T,
    edit: impl FnOnce(T) -> io::Result<(T, R)>,
) -> io::Result<R> {
    fs::create_dir_all(path.parent().unwrap())?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let current = match fs::File::open(path) {
        Ok(file) => serde_json::from_reader(io::BufReader::new(file))?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => initial(),
        Err(err) => return Err(err),
    };
    let (next, result) = edit(current)?;
    write_json(path, &next)?;
    Ok(result)
}
