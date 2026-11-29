# Approval relay host configuration

Native enrollment uses an optional file, `mobile-push-relay.json`, in the
existing OX host state directory. This document describes the file format.
The enrollment and delivery paths are introduced separately. `ox host status` prints the state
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
missing file produces no configuration. The loader returns a fixed diagnostic
for a malformed or unsafe file and keeps the file contents private.
