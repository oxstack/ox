//! Typed companion operations for the local browser.
use std::{path::Path, process::Command};

pub(crate) enum PreviewPort {
    Ready(u16),
    NeedsInstall,
}

fn parse_port(endpoint: &str) -> Option<u16> {
    let line = endpoint
        .strip_suffix("\r\n")
        .or_else(|| endpoint.strip_suffix('\n'))
        .unwrap_or(endpoint);
    let port = line.strip_prefix("http://127.0.0.1:")?;
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().filter(|port| *port != 0)
}

fn companion() -> Command {
    let mut command = Command::new(super::ox());
    command.arg("browser").env("PATH", super::child_path());
    command
}

fn command(project: &Path, label: &str) -> Command {
    let mut command = companion();
    command.args(["--session", label]).current_dir(project);
    command
}

pub(crate) fn open(project: &Path, label: &str, url: &str) -> Result<(), String> {
    let output = command(project, label)
        .args(["open", url])
        .output()
        .map_err(|error| format!("Could not open the local browser. {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(command_error(
        &output.stderr,
        "Could not open the local browser.",
    ))
}

pub(crate) fn close(project: &Path, label: &str) -> Result<(), String> {
    let output = command(project, label)
        .arg("close")
        .output()
        .map_err(|error| format!("Could not stop the browser session. {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(
            &output.stderr,
            "Could not stop the browser session.",
        ))
    }
}

pub(crate) fn install() -> Result<(), String> {
    let output = companion()
        .arg("install")
        .output()
        .map_err(|error| format!("Could not install the browser component. {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(
            &output.stderr,
            "Could not install the browser component.",
        ))
    }
}

fn command_error(stderr: &[u8], fallback: &str) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with("--- AGENT_BROWSER_PAGE_CONTENT ")
                && !line.starts_with("--- END_AGENT_BROWSER_PAGE_CONTENT ")
        })
        .map(|line| line.strip_prefix("ox: ").unwrap_or(line))
        .filter(|line| !line.is_empty())
        .map(|line| line.chars().take(200).collect())
        .unwrap_or_else(|| fallback.into())
}

pub(crate) fn page_address(project: &Path, label: &str) -> Result<String, String> {
    let output = command(project, label)
        .arg("url")
        .output()
        .map_err(|error| format!("Could not read the page address. {error}"))?;
    if !output.status.success() {
        return Err(
            "Could not read the page address. Check that the browser is still open.".into(),
        );
    }
    let address = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|text| {
            text.strip_suffix("\r\n")
                .or_else(|| text.strip_suffix('\n'))
        })
        .filter(|text| {
            (text.starts_with("http://") || text.starts_with("https://"))
                && !text.chars().any(char::is_control)
        })
        .ok_or("OX returned an invalid page address.")?;
    Ok(address.to_owned())
}

pub(crate) fn preview_port(project: &Path, label: &str) -> Result<PreviewPort, String> {
    let output = command(project, label)
        .arg("preview")
        .output()
        .map_err(|error| format!("Could not find OX’s browser component: {error}"))?;
    match output.status.code() {
        Some(0) => std::str::from_utf8(&output.stdout)
            .ok()
            .and_then(parse_port)
            .map(PreviewPort::Ready)
            .ok_or_else(|| "OX returned an invalid local browser address.".to_owned()),
        Some(2) => Ok(PreviewPort::NeedsInstall),
        Some(3) => {
            Err("Enter your dev server’s URL or connect to a browser your agent started.".into())
        }
        _ => Err("Could not find the local browser session.".into()),
    }
}

/// Capture a crisp PNG screenshot from `ox browser --session <label> screenshot`
/// into an isolated private directory and read it back with `O_NOFOLLOW`,
/// regular-file, PNG-header, and size validation.
pub(crate) fn capture_screenshot(project: &Path, label: &str) -> Result<Vec<u8>, String> {
    let temp = tempfile::Builder::new()
        .prefix("ox-browser-shot-")
        .tempdir()
        .map_err(|error| format!("Could not prepare temporary screenshot folder: {error}"))?;
    let shot_path = temp.path().join("browser-preview.png");
    let output = command(project, label)
        .arg("screenshot")
        .arg(&shot_path)
        .output()
        .map_err(|error| format!("Could not capture browser screenshot: {error}"))?;
    if !output.status.success() {
        return Err(command_error(
            &output.stderr,
            "Could not capture a screenshot from the local browser.",
        ));
    }
    super::attachments::read_validated_png_file(&shot_path)
}

/// Convert a live viewport JPEG frame into validated PNG bytes when the stream
/// already holds an active frame and the companion binary cannot re-snapshot.
pub(crate) fn jpeg_frame_to_png(jpeg: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder =
        image::ImageReader::with_format(std::io::Cursor::new(jpeg), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(80 * 1024 * 1024);
    decoder.limits(limits);
    let decoded = decoder
        .decode()
        .map_err(|_| "Browser viewport frame could not be converted to PNG.".to_owned())?;
    let mut png = Vec::new();
    decoded
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|_| "Could not encode browser preview PNG.".to_owned())?;
    ox_desk_core::host_protocol::WorkspacePng::validate_attachment(
        &png,
        ox_desk_core::mentions::MAX_UPLOAD_BYTES,
    )?;
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::{command_error, parse_port};

    #[test]
    fn shows_browser_error_inside_the_content_boundary() {
        let stderr = b"--- AGENT_BROWSER_PAGE_CONTENT nonce=fixture origin=unknown ---\n\
            Chrome not found.\n--- END_AGENT_BROWSER_PAGE_CONTENT nonce=fixture ---\n";
        assert_eq!(command_error(stderr, "Start failed."), "Chrome not found.");
        assert_eq!(command_error(b"\n", "Start failed."), "Start failed.");
    }

    #[test]
    fn accepts_only_the_companion_loopback_origin() {
        assert_eq!(parse_port("http://127.0.0.1:5678\n"), Some(5678));
        for value in [
            "http://127.0.0.1:0",
            "http://127.0.0.1:+5678",
            "http://127.0.0.1:5678/",
            "http://127.0.0.1:5678\n\n",
            "http://127.0.0.1:5678\nextra",
            "http://127.0.0.1:5678@external.test",
            "http://localhost:5678",
            "https://127.0.0.1:5678",
        ] {
            assert!(parse_port(value).is_none(), "{value}");
        }
    }
}
