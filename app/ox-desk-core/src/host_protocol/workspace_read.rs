use super::{
    Client, Server, WORKSPACE_FILE_LITERALS, WORKSPACE_FILE_PNG, WORKSPACE_FILES, WorkspaceFile,
    read_frame, write_frame,
};
use std::{io, path::PathBuf};

/// Read a preview using only fields accepted by this connection's host hello.
/// Desktop and phone share this exchange, including the strict v1 request shape.
pub fn read_workspace_file(
    input: &mut impl io::BufRead,
    output: &mut impl io::Write,
    capabilities: &[String],
    id: &str,
    project: PathBuf,
    path: PathBuf,
    literal_path: Option<PathBuf>,
) -> io::Result<WorkspaceFile> {
    let supports = |name| capabilities.iter().any(|cap| cap == name);
    if !supports(WORKSPACE_FILES) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This host does not support workspace file previews yet. Update OX on the host, or copy the path.",
        ));
    }
    write_frame(
        output,
        &Client::ReadWorkspaceFile {
            id: id.to_owned(),
            project,
            path,
            literal_path: literal_path.filter(|_| supports(WORKSPACE_FILE_LITERALS)),
            include_png: supports(WORKSPACE_FILE_PNG),
        },
    )?;
    loop {
        match read_frame(input)? {
            Server::WorkspaceFile { id: reply, file } if reply == id => return Ok(file),
            Server::Error { id: reply, message }
                if reply.as_deref().is_none_or(|reply| reply == id) =>
            {
                return Err(io::Error::other(message));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn legacy_file_and_directory_reads_only_send_fields_advertised_by_the_host() {
        for (capabilities, name, directory) in [
            (vec![WORKSPACE_FILES], "note.md", false),
            (vec![WORKSPACE_FILES, WORKSPACE_FILE_LITERALS], "src", true),
            (vec![WORKSPACE_FILES, WORKSPACE_FILE_PNG], "note.md", false),
        ] {
            let caps = capabilities
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>();
            let path = PathBuf::from("/project").join(name);
            let literal = PathBuf::from(format!("{}:17", path.display()));
            let content = if directory {
                "lib.rs\nmain.rs"
            } else {
                "# A saved note"
            };
            let response = json!({"type":"workspace_file","id":"preview","file":{
                "path":path,"content":content,"is_directory":directory,"is_binary":false,
                "truncated":false,"total_bytes":content.len()
            }});
            let mut wire = Vec::new();
            let input = format!("{response}\n");
            let file = read_workspace_file(
                &mut input.as_bytes(),
                &mut wire,
                &caps,
                "preview",
                "/project".into(),
                path.clone(),
                Some(literal.clone()),
            )
            .unwrap();
            assert_eq!(file.content.as_deref(), Some(content));
            assert_eq!(file.is_directory, directory);
            assert!(file.png.is_none());
            let mut expected = json!({"type":"read_workspace_file","id":"preview","project":"/project","path":path});
            if capabilities.contains(&WORKSPACE_FILE_LITERALS) {
                expected["literal_path"] = json!(literal);
            }
            if capabilities.contains(&WORKSPACE_FILE_PNG) {
                expected["include_png"] = true.into();
            }
            assert_eq!(serde_json::from_slice::<Value>(&wire).unwrap(), expected);
        }
    }
}
