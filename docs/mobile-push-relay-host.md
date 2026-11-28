# Approval relay host configuration

The OX host reads one optional file, `mobile-push-relay.json`, from its
existing state directory. With no file, approval relay push is disabled and
the rest of the host works normally. `ox host status` prints the state
directory, usually `$XDG_STATE_HOME/ox/host` on Linux, falling back to
`~/.local/state/ox/host` when `XDG_STATE_HOME` is unset. On macOS the fallback
is `~/Library/Application Support/ox/host`.

The file must be a regular file owned by your user with no group or other
permissions. It must not be a symlink and must be at most 4096 bytes. It has
exactly two string fields:

```json
{
  "origin": "https://relay.example",
  "credential": "<43-character base64url value>"
}
```

- `origin` is a canonical HTTPS origin: no path, query, fragment, userinfo or
  trailing slash.
- `credential` is the relay's 32-byte bearer value, written as 43 base64url
  characters.

Create the file with mode `0600`, for example:

```sh
chmod 600 "$STATE_DIR/mobile-push-relay.json"
```

The host does not read either value from the environment. It does not follow a
symlink, refuses a FIFO without blocking, and reads no more than 4096 bytes. A
missing file disables push quietly; a malformed or unsafe file is reported
with a sanitized diagnostic and disables only the approval relay path.
Diagnostics never include the file's content.
