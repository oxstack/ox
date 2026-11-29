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

## Native push enrollment state

The enrollment store keeps `mobile-push-enrollment.json` in the same state directory. It
holds one enrollment per already-paired device: the relay installation id, the
push provider, the routing token while the registration is live, an operation
generation and any pending registration or revocation. The file is mode `0600`
in the private state directory and at most 256 KiB.

New enrollments default to 32 entries so a relay outage cannot fill the state
file with pending work and prevent existing devices from rotating or revoking.
Set `OX_HOST_PUSH_MAX_ENROLLMENTS` in the host process environment and restart
to change that limit. Set it to `0` to disable the count limit. The file-size
bound still applies. Lowering the count keeps existing enrollments readable
and revocable.

A registration or rotation is pending, and no delivery is enabled, until the
relay confirms it. A local revocation takes effect immediately, removes the
routing token and keeps a tombstone until the relay confirms the revocation;
that confirmation removes the tombstone and frees its slot, so a later
enrollment gets a fresh installation id. A confirmation must match both the
installation id and the generation, and the delivery integration uses one operation
at a time per installation.

The file contains provider routing tokens. Protect the state directory and its
backups as credentials. Diagnostics never include a token or the file path.
