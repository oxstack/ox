# OX threat model

This is the baseline for security review of OX. Read it before reporting a
finding. `SECURITY.md` has the rules for reviewers; this file describes the
system those rules apply to.

## What OX is

OX runs stock Codex and Claude Code for one person on machines that person
owns. It is a local relay to model providers, a desktop workbench, a session
host that keeps sessions running, and a phone and multi-host view that
reaches a host by the host's own key when the owner turns remote access on.

OX is a power tool. Its user is a developer who chose to give an agent a shell.
**The user may do anything to their own machine, through OX or through the
agent, and that is the product working.** OX does not protect the user from the
model they chose, from their own instructions, or from the stock clients'
behaviour. Stock Claude Code and Codex in a terminal are the baseline: OX being
as permissive as they are is never a vulnerability.

What OX must not do is act against its user on its own: leak a secret, send
data somewhere the user did not choose, let someone who is not the user in, or
install code that is not ours.

## Who is trusted

| Party | Trust |
| --- | --- |
| The local user, and any process running as that user | Fully trusted. A same-user process can read files and keys and act as the operator on the host socket, including answering pending approvals. |
| The model and the agent | Trusted as much as the user's chosen permission mode says. Their actions are the user's actions. |
| A paired device (phone, desktop, worker host) | Trusted as the user, within the grants the user gave that device. |
| iroh relays and address lookup (Number 0's public service by default) | Not trusted with content. They carry traffic that is encrypted end to end to the host's key and cannot read or alter it. They see network addresses, which keys connect and how much. They can refuse service. |
| The OX relay and gate, or a host's own iroh relay and its gate (`ox host relay`) | Trusted like the public relays, no more. With the OX relay (the default) the host asks the OX gate about its own admission every 15 minutes and vouches with its endpoint key for its peers' endpoint keys, so the gate sees those keys, which host vouched for them (it stores only that an endpoint did) and the host's address; `ox host relay use public` sends nothing to any gate. An endpoint vouch admits keys only until the signer's own admission ends and grants nothing on any host. The gate learns the endpoint keys the host vouches for with the operator token and the keys devices admit themselves with when they pair, and the address of each request. The token admits keys to that relay only; it grants nothing on any host. The host keeps it in `relay.json`, mode 0600. The OX gate also learns, from each iPhone with App Attest, that phone's key and its paired hosts' keys; an App Attest key admits ids to the OX relay only. |
| The model provider a key was saved for | Trusted with that key and the prompts sent to it. |
| Other local users, the networks between devices, the public internet | Not trusted. |
| GitHub releases of `oxstack/ox` | Trusted as the source of updates, together with the signature check on macOS. |

## What we protect

1. **Provider API keys and subscription sign-ins.** They cost money and give
   access to the user's accounts.
2. **Pairing credentials and device keys.** They are the user's identity
   towards a host.
3. **The update channel.** It installs code.
4. **Prompts, replies, file contents and terminal output.** They leave the
   machine only for the provider the user chose, or a host the user paired.
5. **The release signing keys**, which live in the CI environment
   `apple-release` and nowhere else.

## The boundaries, and what holds them

### Provider keys

- Saved keys are in `ox-api-keys.json` under the Codex home, mode 0600, owned
  by the user, opened without following links. Each key is bound to the
  provider URL it was saved for and is sent only there.
- Keys are taken out of the stock client's environment. Error text that goes
  back to a client has secrets replaced. OX has no telemetry and keeps no log
  of prompts or replies.
- The phone and web views see a key's name and whether it is set, never its
  value. They can replace a key; they cannot read one.
- Known limit: a key supplied through an environment variable is not bound to
  a URL. It is used for whatever URL the provider entry names.

### Copying keys to another host

- Only a paired operator device can start it, with a signed request. The user
  reviews the destination, the key names and what would be replaced, and the
  send is refused if anything changed since the review.
- A destination is named by its key (`iroh://…`). The invitation the
  operator carried from that host names it. The paired operator is trusted to
  pick the recipient.
- The receiver can use the keys and incur charges. That is stated to the user.

### Pairing and devices

- An invitation is a one-time code, valid for five minutes. The device proves
  a P-256 key and gets a host-only, HTTP-only cookie. Sensitive requests are
  signed with a fresh single-use nonce. A signed settings reply can carry the
  next settings nonce to a client that asks for it: the same challenge
  `/api/challenge` issues (one device, the settings purpose, single use, 60
  seconds, the same per-device limit), minted only after that request's
  signature was verified. Each signature still covers the nonce and the exact
  request text.
- A device's identity is the host key it pinned, its own credential and its
  signing key. No header and no network login names a device. Anyone who
  learns the host key can reach the pairing routes; the one-time code, its
  five minute life, and the operator's acceptance of a window request remain
  the gate.
- An invitation carries the grants the operator chose: a device by default,
  terminal access with `--terminal`, a worker-host link with
  `--worker-host`, and a host link that runs commands with `--commands`
  (alone or with `--worker-host`). Each redemption names one role. The host refuses a role
  the invitation does not grant and sets terminal access only from the
  invitation.
- A worker-host link never holds terminal access. Redeeming an invitation as
  a worker host registers no terminal grant, whatever else the invitation
  carries, and approving a host through a pairing window grants none either.
  The desktop on that machine pairs as its own device and has a terminal
  only if the operator grants that device one. Any way for a linked host to
  run commands here must be a separate grant the operator turns on for that
  link; workers and device pairing never imply it.
- That grant is a host link's command grant (`may_run_commands`). It lets
  agents on the linked host open interactive shells on this host, as this
  host's user and outside any sandbox, through `/api/host-shell`, and run
  commands in them with no further prompt, like a saved SSH key. The
  "Confirm before starting remote terminals" setting is for people's
  devices and does not apply. Only the receiving host's operator turns it
  on: in the invitation (`ox host pair --commands`, or "Run commands" under
  "Another OX host" in Desktop and Mobile), or later on the link
  (`ox host commands <device> on`, or "Allow commands" on the incoming link).
  A paired device may do either only while it holds terminal access here,
  because commands here are what terminal access already gives it. A
  pairing-window approval and a replacement key for the same source grant
  no commands. Workers never imply commands and commands never imply
  workers: a commands-only link has every worker grant off.
- Every shell call is signed by the link's key with a fresh nonce and checks
  the grant again. Turning the grant off, revoking the link or the link
  expiring ends its open shells and refuses the next call. Limits: 4 shells
  per link and 16 per host (`OX_HOST_SHELLS_PER_LINK`,
  `OX_HOST_SHELLS_PER_HOST`; `0` removes a cap), 30 minutes idle, 32 KiB per input, 1 MiB buffered
  output. The receiving host appends each open, input (first 4 KiB) and
  close, with the link, its source host and the time, to `host-commands.log`
  (mode 0600) in its state directory, rotated at 4 MiB; a command it cannot
  record is not run. Output is not recorded. On the sending host, a
  session's verified YOLO mode runs the agent tools without asking, because
  the commands run unsandboxed there. Below YOLO, including auto and
  classifier modes, the operator either allowed commands on linked hosts for
  the session (a per-session switch on Desktop and Mobile, inherited by its
  workers like the YOLO grant, 12 hours at most) or answers the agent's
  request on the session (Allow once, Allow for this session, Decline). The
  request is a host request like YOLO acceptance: a parent agent cannot
  answer it. A terminal agent has no session to ask on and needs the
  terminal worker ceiling at YOLO.
- A host that predates the command grant refuses an invitation or a toggle
  that carries it (`host_invitation`, `command_access`, `pair_device` with
  `commands`), so it is never silently narrowed to an invitation without it.
- Devices paired through Tailscale before OX dropped it are removed when the
  host loads its state. The host lists them so the operator and the client
  can show that the device must pair again. They are never accepted.
- A pairing window is the alternative to carrying a code: the operator opens
  it on the host (desktop, phone or `ox host pair --window`) for five
  minutes, and a device that reaches that origin may ask to pair meanwhile.
  The window is only the advertisement. Asking registers nothing: the request
  waits for the operator on that host to accept it, in the desktop, on a
  paired phone or with `ox host approve`, and only that decision creates the
  device, in the role it asked for. A process that can reach the host
  therefore cannot admit itself, with or without a window open. It closes on
  its own after five minutes or eight devices, when the operator closes it, on
  a restart, or when remote access is turned off.
- OX Desktop uses the Secure Enclave or Keychain on macOS and Secret
  Service or a 0600 file on Linux for its device key.
- OX Mobile generates a software P-256 signing key. Its saved credential
  contains that private key, the paired origin and the host's session token.
  On iPhone, OX stores it as an app-scoped generic password in the iOS
  Keychain with WhenUnlockedThisDeviceOnly protection.
  On Android, OX uses a 0600 file in the app's UID-private internal storage
  and excludes the credential directory from cloud backup and device transfer. Phone signing keys are
  loaded into the app process to sign requests. A compromise that can read
  the app's protected storage or memory can recover the credential and act
  within that pairing's grants until the host revokes or expires it.
- Revoking a device removes its record and closes its live sockets and
  terminals. Phone and desktop pairings expire after 30 days unused by default;
  the operator can adjust or disable this expiry with a host setting
  (`ox host pairing-expiry`).

### What is reachable from where

- Remote access is off by default. With `ox host pair` or `ox host iroh on`,
  the host answers on its own key over QUIC (iroh), reachable from other
  networks. It provides the host API and takes no identity from headers. The
  connection is encrypted and authenticated end to end to the host's key,
  which the paired device pinned from the invitation. It goes directly when
  the networks allow, otherwise through a relay that cannot read it. The host
  stores the key in `iroh-key.json` in its state directory with mode 0600.
  `ox host iroh off` closes this route until the user turns it on again.
- The host key is an address, and it is published so devices can find the
  host. Anyone who has it can connect and send requests to the host API; what
  a request may do rests on the device credential and signature it carries,
  and without them only the pairing requests are answered. Connections are
  budgeted so that this cannot keep paired devices out: the endpoint keys of
  paired devices and linked hosts have 64 connections of their own. Every
  other key shares 16, with 8 streams each, for at most two minutes, and one
  more arrival closes the oldest. A device that pairs on such a connection
  keeps it. An unpaired peer can still delay another device's first pairing
  by arriving faster than it.
- The relay and gateway bind their TCP listeners to loopback. The host's
  operator socket is a Unix socket in an owner-private directory.
- The relay uses a random token for each launch. The shared gateway uses one
  static key for all its routes. Reaching it from another device needs a
  private HTTPS proxy the user sets up, for example Tailscale Serve; who can
  reach it is that proxy's decision.

### What a paired device can do

- Send prompts, stop, fork and rename sessions, answer approvals, change a
  session's permission mode, and start workers and handoffs.
- Open a terminal on the host only if the user granted that device terminal
  access, which is off by default. Once terminal access is granted, terminals
  start immediately unless the opt-in "Confirm before starting remote
  terminals" setting is enabled on the host (command-approval transfers always
  preview before cancelling an active turn).
- Change host settings (including enabling or disabling the host's login service for future logins) with a signed request; worker host links cannot call `/api/settings`.

Workspace file previews use the policy of the host serving the file. A paired operator can enable previews outside the workspace from a refused preview or change the setting in Host & Fleet. Reads still require a known project and exclude OX credentials, host state and special filesystem nodes.

A paired device doing any of this is the user acting remotely.

### Permission modes

- Modes are read, write, classifier and YOLO, mapped to the stock clients' own
  presets. OX adds no restriction to a session beyond the stock client's.
- An agent’s launches are bounded by its active session and recorded grant.
  The operator can explicitly start or raise a worker above the parent’s mode.
  Linked hosts also apply their own grants.
- Starting a worker in YOLO needs the operator's confirmation, a standing
  grant, or a host policy the user set. Guards of this kind are settings.

### Updates and installation

- Downloads come only from GitHub's release hosts, and are checked against the
  published SHA-256.
- On macOS a build signed with our Developer ID accepts only updates and
  installer packages signed by the same team. `OX_ALLOW_UNSIGNED=1` or
  `--allow-unsigned` turns that off; it is the user's choice.
- Known limit: on Linux the only check is the SHA-256, which comes from the
  same place as the download.

### Native approval push relay

The pilot uses outbound HTTPS from an opted-in OX host to a relay. The host
authenticates each device using its existing pairing and keeps the approval
record and the authority to decide it. The relay authenticates the sending
host with a separate credential scoped to that host and treats request
headers and bodies as untrusted.

- Enrollment binds the provider routing token to the authenticated host and
  paired installation. Unpairing revokes the binding and cancels queued work
  for it. A new token starts a new generation. The relay checks registration
  state, generation and event expiry again before dispatch.
- The relay holds routing tokens, opaque installation and event references,
  and delivery timestamps and status. APNs and FCM receive the routing token,
  a fixed generic alert and an opaque event reference. For current
  installations they also receive an opaque pairing hint derived from the
  installation ID. It is stable for an enrollment and can link its alerts.
  Session titles, prompts, commands, decisions and pairing keys stay on the
  paired path.
- A notification tap fetches the current approval from the paired host. An
  alert can arrive twice, after revocation or after resolution because the
  provider may already have accepted the send. The host checks the pairing
  and current request before showing or acting on it. A relay or provider
  outage may delay the alert. The paired app can open pending approvals
  directly over the existing connection.
- The pilot uses dedicated APNs and FCM credentials for the app builds they
  serve. These are separate from the Apple distribution identity, App Store
  Connect upload key and OX host credentials. The relay sends only to the
  configured providers. Self-operated relays use credentials authorized for
  their installed builds.
- Access to the relay datastore, its WAL and backups exposes routing tokens
  and delivery metadata. Keep them on a private volume with restricted
  backups and purge retired data. The relay can suppress or send misleading
  alerts if compromised. The phone and host still authenticate each other
  for approval access and decisions.

A host uses the stateless push worker, by default the built-in one, unless its
configuration names a relay with a credential or turns native push off
(`ox host push off`). It contacts the worker only for a phone that turned
alerts on.

- The worker keeps no registration, host identity or delivery record. It
  holds the APNs key and, in a key-value store, the current APNs provider
  token. It sees a phone's routing token for the length of one request.
- It takes no host credential: the routing token is the capability. Whoever
  holds a phone's token can send that phone the fixed generic alert, at the
  rate the operator's limit allows. The alert text cannot be chosen by the
  caller, and a tap still fetches the approval over the paired path.
- Revocation is the host deleting the routing token. Nothing remains at the
  worker to revoke or to leak.
- The host associates each routable session alert's random reference with
  its recipient, exact route and thread for seven days, because a
  notification stays on the phone after its delivery deadline. The bounded
  list is kept in an owner-only file in the host state directory, so it holds
  project paths and thread IDs across a restart. The address is available
  through a signed lookup by that same paired phone while its enrollment is
  active, and the host drops a phone's addresses when it is unpaired. The
  worker receives the reference without the route or thread.

### Live Activity completion

- The iPhone must opt in to show status for one conversation. It creates a
  Live Activity and shares that activity’s routing token in a signed settings
  request to the paired host. The host checks the live turn and keeps the
  token and exact scope, thread, and turn in memory. This is separate from
  the phone’s notification enrollment.
- The host can send a confirmed running or approval phase for that exact turn
  and one completion when it ends. It rechecks the active pairing and the
  configured OX relay before sending. The worker gets only that activity’s
  token, a short expiry and the phase on an update. The APNs payload carries no
  conversation address. The token can update or end the display and grants no
  session or approval access.
- Stopping the activity ends it locally and clears its matching host binding,
  including authorization for a queued completion. A request already handed
  to the relay can still finish. A host restart discards in-memory bindings.
  An offline host or relay can leave a stale display until iOS retires it.

### The release pipeline

- The signing certificate and the App Store Connect key are in the
  `apple-release` environment. CLI signing, desktop signing, mobile signing/upload, the read-only TestFlight status workflow and the hourly delivery recheck enter it. With `TESTFLIGHT_EXTERNAL_GROUPS` set, the upload job and the recheck also add the build to those external beta groups and submit it for Beta App Review. They run only repository scripts and the Python standard library.
- Which branches and tags may enter that environment, and who may create `v*`
  tags, are repository settings.
- Merging by itself uses `AUTO_QUEUE_TOKEN`, a token of the maintainer. Only
  `auto-queue.yml` names it. That workflow runs `main`'s copy of itself and
  of its script, checks out no pull request code, and starts only for the
  maintainer's own pull requests from this repository.
- A pull request merges by itself only after the reviewer app has finished a
  review of its head commit. The app is matched by its exact account and
  type, and the merge is bound to the commit that was judged.

## Not threats

Do not report these. They are the product, or a decision already made.

- The agent or the user runs a destructive or dangerous command.
- OX does not ask for confirmation where stock Claude Code or Codex would not.
- A session runs in YOLO because the user, or a host policy the user set,
  chose it.
- A process running as the same local user reads OX's files, sockets or keys.
- A paired device, within its grants, controls sessions or changes settings.
- The user copies keys to a host they paired, or turns off the signature rule.
- The shared gateway has one key for everyone who can reach it.
- Prompts and files go to the provider the user configured.
- A provider key in a 0600 file is not encrypted at rest.
- Session titles are visible to the push service in encrypted form.

## Threats

Report these.

- A provider key, a subscription token, a pairing token, a device key or the
  gateway key reaches a log, an error message, a client's environment, the
  phone or web view, a push payload, or any host other than the one it was
  saved for.
- A key bound to one provider URL is sent to another URL, including after a
  settings change made from a paired device.
- Anyone without a device paired on the host's key reaches a session, a
  terminal or the settings. This includes a request with a forged identity
  header, from another local user, or from a device paired through Tailscale.
  The host answering on its key while remote access is off is also a finding.
- An invitation is redeemed for a role it does not grant, or gives terminal
  access the operator did not choose.
- A revoked or expired device keeps working, or a signed request can be
  replayed.
- A device gets a terminal without the terminal grant, or a worker gets more
  access than the session that started it.
- A worker tool allows an agent to answer its own approval or YOLO request, or read
  another user's or another chain's sessions.
- An update or install accepts code that fails its checksum, or on a signed
  macOS installation code that is not signed by our team, without the user
  having set the override.
- A file holding a secret is created with group or other permissions, or
  through a link someone else controls.
- A workflow change lets a job that runs third-party code, or a pull request
  from outside, read the signing secrets or the auto-queue token.
- A pull request merges by itself on the word of anyone but the reviewer app:
  a comment from another account is taken as a finished review, a commit
  pushed after the review is merged, or a lookup that failed is read as
  "nothing blocking".
- Prompts, replies, file contents or terminal output are sent anywhere the
  user did not configure.
