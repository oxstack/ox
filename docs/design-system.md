# OX Arcade Design System (Desktop & Mobile)

This is the single design reference for **OX Desktop** (`app/ox-desktop`) and **OX Mobile** (`app/ox-mobile`). Every UI change—whether built by a person or an agent—follows these rules so Desktop and Mobile feel like one finished, cohesive, joyful product.

> **Core principle:** *The cabinet is pixel, the screen is clean.*
> Chrome, navigation, status, and identity carry the 80s arcade palette, crisp key-cap bevels, and 7×7 / 20×11 pixel sprites. Transcripts, markdown, code, diffs, and forms stay calm, structured, and effortlessly legible at every text size.

---

## 1. Visual Language & Semantic Tokens

Desktop (`app/ox-desktop/src/appearance.rs`) and Mobile (`app/ox-mobile/src/arcade.rs`) share one semantic token set in **OX Arcade Dark**, **OX Arcade Light**, and **System (Omarchy)** (with automatic WCAG AA ≥ 4.5:1 contrast guards and hairline clamping).

| Token | Role | Dark | Light |
| --- | --- | --- | --- |
| `bg` | Page canvas | `#191a29` | `#f5f5fa` |
| `nav` | Sidebar, cabinet header, bottom tabs, composer dock, terminal wells | `#12131f` | `#ffffff` |
| `panel` | Cards, editor surfaces, banners, overlays | `#222538` | `#eceef8` |
| `raised` | Default buttons, active tabs/choices, hover fills | `#2d3149` | `#e3e6f4` |
| `line` / `line_strong` | Card hairlines / focused borders & overlay bezels | `#3d415a` / `#494c6c` | `#a9b0c7` / `#6875a6` |
| `fg` / `muted` | Primary / secondary ink (WCAG AA ≥ 4.5:1) | `#f0eff8` / `#b4b7ce` | `#191d32` / `#47516d` |
| `accent` / `accent_dim` | Selection & primary CTA fill / key-cap bottom bevel | `#a6b9ff` / `#6b81c8` | `#465d9c` / `#2f4274` |
| `warning` | Needs you, approval, pending, update ready, YOLO | `#f3bc80` | `#935119` |
| `success` | Connected, live, running, saved, added diff lines | `#92d9bc` | `#216747` |
| `error` | Failed, destructive, removed diff lines, closed error | `#f3a598` | `#a82f35` |

### Hard rules
- **Never hard-code colors or ad-hoc component boxes.** Read `Palette::get(cx)` and build surfaces from `crate::kit` (Desktop) or `crate::arcade` (Mobile). Never hand-roll `.bg(cx.theme().secondary)` or raw hex literals in views.
- **Color always carries meaning—and never stands alone.** Reserve `warning`, `success`, and `error` strictly for status, diffs, and alerts; always pair color with visible text.
- **4 px grid & typography restraint.** Pixel/mono uppercase labels (`section_rule`, `status_pill`, `eyebrow`, key hints) stay short (1–4 words). Never set prose or sentences in uppercase monospace.
- **No visual clutter.** No CRT scanlines, neon bloom/glow, gradients over readable text, or heavy blurred shadows over content. Elevation comes from surface step (`nav` → `bg` → `panel` → `raised`) and crisp `1px` `line` / `line_strong` borders.

### Native terminal typography

A shell prompt should read as a continuous line at the typeface's natural monospace rhythm. Keep the arcade styling on the terminal frame and controls. The PTY uses zero added letter spacing.

| Platform | Default text face |
| --- | --- |
| iOS | Menlo, then Courier New |
| Android | Droid Sans Mono, then an installed Roboto Mono, Noto Sans Mono or DejaVu Sans Mono |
| macOS | Menlo |
| Linux, including Omarchy | The concrete family selected by Fontconfig for `monospace` |

Phones register the bundled Liberation Mono face if the native choices are unavailable. Keep the terminal font override and zoom available across clients. Nerd Font symbols, CJK and emoji use glyph fallbacks within the same grid. ANSI text styles and the user's terminal palette continue to apply.

Measure one regular `0` with the same native shaper, family and zoomed logical font size used to paint. Keep the fractional advance all the way to painting. Apply display density once during rasterization. Use that advance for the viewport's column count, terminal resize messages, cursor, search, selections, links and pointer hit testing. Ghostty assigns each grapheme its columns. A combining sequence stays in its cell, and a double-width glyph occupies its lead and continuation cells. Both regular and styled text start on the same column boundaries.

Verify native iOS and Android at the default size and one zoom step. The terminal grid fixture compares every boundary in `Wi0.lMWi` with the untracked native text layout. Its screenshot also shows a double-width glyph, a combining mark, emoji, a Nerd Font symbol, the cursor and connected box drawing. [Native fixture](../app/ox-mobile/src/terminal_grid_smoke.rs) · [Shared renderer and geometry tests](../app/common/terminal_view.rs)

---

## 2. Button & Control Grammar

Every button on Desktop and Mobile belongs to exactly one of five roles. Do not mix them.

| Role | Visual spec | Desktop | Mobile | When to use |
| --- | --- | --- | --- | --- |
| **Primary CTA (Key-cap)** | Solid `accent` fill, `on_accent` text, bottom bevel in `accent_dim` (`2px` Desktop / `3pt` Mobile). Height `32px` Desktop / `48pt` Mobile. | `kit::button(..., primary = true, ...)` | `arcade::primary_keycap(button(...), palette)` | **At most one per view** (one exception: Mobile Home's `New thread` + `New project` start row). Never style a destructive action or a selected tab as primary. |
| **Segmented / Choice / Tab** | Uniform height (`28px` Desktop / `44pt` Mobile). Selected = `raised` fill + `accent` border/indicator; unselected = quiet. | `kit::choice_button` / `rail::segmented_button` / `rail::nav_rail_item` | `arcade::selectable_card` / `.selected(on)` chip | Tabs, radio options, harness/runtime selectors, mode switches, filter chips. **Never pass `is_selected` into `primary = true`** (it breaks hierarchy and causes a 4 px height jump). |
| **Quiet Secondary** | `raised` fill, `1px` `line` border, `28px` Desktop / `44pt` Mobile. | `kit::button(..., primary = false, ...)` | `button(...)` | Standard in-flow actions (`Refresh`, `Find`, `Switch`, `Close`, `Cancel`). |
| **Ghost / Toolbar** | Transparent fill until hovered/pressed, `muted` ink, `28px` Desktop. | `kit::toolbar_button` / `kit::icon_button` | Header/inline ghost actions | Quiet header utilities, dismiss controls, compact chips. |
| **Destructive / Stop** | `error` ink and/or border, never solid `accent` primary. | `kit::danger_button` / dedicated `■ Stop` slot | `button(...).danger()` | `Remove`, `Delete`, `Deny`, `Stop`. While a turn is running on Desktop, keep `■ Stop` in a persistent dedicated slot—never hide it when the user starts typing a steer message. |

### Interaction & confirmation rules
- **Instant tactile feedback:**
  - Copy controls must confirm visually (`Copied ✓`, auto-reverting cleanly) and scope their feedback key to the specific thread/turn/item.
  - Mobile tappable rows use `arcade::tappable_card` (touch-down `.active` feedback + `Haptic::Light` on navigation/actions, `Haptic::Warning` on destructive arm/confirm). Disabled rows must look disabled (`opacity(0.55)`, no press highlight).
- **Confirmations only for irreversible harm (per [AGENTS.md](../AGENTS.md)):**
  - Add an inline OX Arcade `Tone::Error` confirmation card only when an action causes irreversible loss (e.g., **Remove paired host** revokes pairing and clears drafts; **Delete project** removes project definition and worker rules). Always clear armed confirmation state when navigating away or switching hosts.
  - Do **not** add confirmation friction to reversible actions (e.g., archiving a thread, stopping a turn).
- **Overlays & sheets never trap the user:**
  - Desktop overlays use consistent `OVERLAY_RADIUS`, `line_strong` border, clickable dim scrim, and `Esc` dismiss.
  - Mobile inline sheets and drawers always render an explicit `≥ 44pt` `Close` control (never rely on iOS edge-swipe alone, which Android lacks).
  - Approval sheets pin primary `Allow` / `Deny` decisions in a fixed footer outside the scrollable command/detail well so `Deny` never clips below the fold.
  - On a phone, an approval shows the command or the changed lines it asks about, and a question shows every option with its description. In a short window the decisions share a row or sit beside the detail.
- **Phone conversation.** Every prompt, reply, plan and command output has its own Copy. Long output opens at its end and shows earlier lines on request. Opening a row keeps the rows above it in place, and **Latest** returns to the newest message. Only a failed step uses the error color.

- **File preview recovery.** A blocked file preview on desktop or phone identifies the host that owns the file. When that host’s workspace preview setting is the reason, offer an inline action to enable it and reopen the same link. Keep Copy path and Close available, show a save failure in the sheet, and let the user change the setting later for that host under Host & Fleet. Preserve the original thread, host, and line when retrying. Protected files and unsupported file types have their own explanations.

---

## 3. Holistic Settings Architecture (“Where Settings Go”)

Settings use the **exact same 4 groups** on Desktop (fixed left Settings rail + quick filter + `max_w(720px)` reading column) and Mobile (scannable full-width `arcade::tappable_card` disclosure rows—never double-boxed inside outer cards):

| Group | Owns | Desktop rail | Mobile disclosure rows |
| --- | --- | --- | --- |
| **`HOST & FLEET`** | Machine identity, connectivity, remote devices, active processes, updates, worker links, how agents and sessions start, idle lifecycle, file preview access | `Hosts`, `Remote access`, `Sessions`, `Updates & about` | Top `Switch host` card, `Host details`, `Host connection`, `Agents & sessions`, `Running processes`, `Host updates`, `Paired devices`, `Worker links`, `Host terminal` |
| **`ACCOUNTS & MODELS`** | Subscriptions, API providers, keys, model ordering, web search | `Accounts`, `Providers & models`, `API keys`, `Starred models`, `Web search` | Compact `Accounts` rows (with one shared `Refresh`), `Providers`, `Starred models`, `Web search`, `API keys`, `Send API keys` |
| **`WORKSPACE`** | Appearance, motion, text size, input, notifications, new-thread defaults, memory, device security | `Appearance & input`, `Notifications`, `New threads`, `Memory` | On the host: `New threads`, `Memory`. On this phone: `Notifications`, `All hosts overview`, `Text size`, `Appearance`, `Reduce motion`, `Hardware Enter key`, `Terminal` card, worktree prompt, `Device unlock` |
| **`ADVANCED`** | Raw config editors, legacy compatibility, host removal | `Advanced configuration`, `Legacy Codex provider` | `Advanced configuration`, `Remove paired host` (with inline confirmation), `About OX Mobile` |

### Settings placement & UX rules
1. **Host-owned vs. device-local:** Settings that change how the host runs agents (providers, API keys, starred models, accounts, projects, new-thread default, idle timeout, host push enrollment) belong to the active host and clearly show which host you are editing. Display/input/motion/device-lock settings are device-local. Where one group holds both, an eyebrow above each part names the host or says `ON THIS PHONE`. With no host open, Mobile hides the host-owned rows and offers the host list.
2. **Never make users tap blindly:** Every Mobile Settings row must show a live subtitle, count, or status pill plus a trailing `›` chevron (e.g., `2 LIVE`, `UPDATE`, `4 providers`, `6 starred`). Settings reads those facts when it opens. It never shows a count it has not read.
3. **Never blank the screen on save:** Distinguish initial load from background saves. Toggling a preference keeps the form visible and updates an inline header status pill (`SYNCING` → `SAVED`, cleared on navigation or error). `UNSAVED` means a form on the page differs from what is stored. Closing Desktop Settings keeps such a form, and the rail marks its page; a typed key is never kept.
4. **Keep the place and the typing:** Back from a Settings row returns to that row. A long form keeps Save and the reason it failed in a footer outside the scroll. Saving one part of a screen leaves unsaved text in the other parts. Back closes a nested form before it leaves the screen.
5. **On or off is a switch:** A setting with two states is a `Switch` with its title and one caption. The thumb keeps at least 3:1 contrast on both tracks.
6. **One source of truth:** Never show contradictory settings on two pages (e.g., Desktop keeps `End idle sessions` on `Sessions` and shows any `OX_HOST_IDLE_MINUTES` override there). Another page that needs the value links to it.
7. **Always escapable:** Desktop Settings always shows an explicit `← Back` button and closes on unmodified `Esc` whenever no text input is focused.
8. **No debug fixtures in release UI:** Internal probes (such as `"Input test"`) must be gated behind `cfg!(debug_assertions)` so beta/release users never see developer test tools.

---

## 4. Mobile-First & Headless-Host Parity Contract

A user running a **headless `ox-host`** on a server or laptop with **OX Mobile as their only screen** is a first-class user, not a companion afterthought.

When adding or changing any feature, check all six parity pillars:

1. **Zero-detour thread start:** Pressing **New thread** (from Desktop sidebar, Mobile Home, or Mobile Project Hub) immediately opens a fresh composer draft on the user's standard/default worker-capable route so they can type right away—while keeping harness/route switching 1 tap/click away inside the draft without losing typed text.
2. **Threads first inside Projects:** Opening a project on Mobile lands on a **Project Hub** showing `NEEDS YOU`, `LIVE`, and `RECENT` threads plus `+ New thread` immediately, with folder/worker-rule editing tucked consistently behind `Settings` (same for 1-folder and multi-folder projects).
3. **Real coding-session search:** Activity/sidebar search matches thread titles, defined project display names, and harness/route names with multi-word queries. Transcript Find searches prose, commands, file diffs, tool calls, and web searches with inline match highlights and a dismissible stepper bar.
4. **Clean multi-approval & worker triage:** Both platforms show `NEEDS YOU · 1 OF N`, cycle cleanly across all waiting threads (`Next waiting`), keep nested workers visually subordinate under their lead with one-tap `← Back to lead`, and let operators jump directly to live/waiting processes.
5. **Complete headless administration on phone:** A mobile-only user must be able to switch hosts, pair/revoke devices, inspect & end running processes, apply host updates, sign in to accounts, add/edit/remove providers & API keys, star models, manage projects & worker rules, read/edit OX Memory, and open reviewed terminals—without ever touching Desktop.
6. **Touch & Dynamic Type safety on Mobile:** Every interactive control is `≥ 44pt` tall (`48pt` for primary/approval CTAs), single-line titles/paths use `.min_w_0().truncate()`, action/chip rows wrap cleanly (`.flex_wrap()`), and critical header controls (`Tools`, `Back`) stay pinned outside any horizontal scroll strip.

---

## 5. Arcade Motion, Sprites & Delight Rules

The 80s arcade personality is what makes OX memorable and fun—keep it **alive, context-aware, and restrained**:

- **Fixed slots only:** Pixel sprites belong in the marquee (`OX`), list/header cartridges (`7×7`), the live activity strip (`20×11` on an 8 fps stepped clock), empty states, and approval headers. Never float sprites over prose or code.
- **React to what is actually happening:** Map real tool calls, commands, and lifecycle moments (reading, building, testing, running commands, web search, workers, memory, reviews, shipping/pushing, waiting `INSERT COIN`, and one-shot finales) to distinct pixel scenes shared between Desktop and Mobile. Each scene has its own set of acts, and a long activity moves to the next act after a while. [Shared stage](../app/ox-desk-core/src/activity.rs)
- **A finale says what the turn finished.** A completed turn ends in lift-off when a push succeeded, a checkered flag when its newest test run passed, and the herd coming home when a worker's result came back, otherwise `Done · HIGH SCORE`. Claim only what the transcript proves: `cargo test | tail` exits with zero when tests fail, so it earns nothing. Neither does a command left running in the background, `cargo test --no-run`, or a Codex agent call, whose `wait` also completes when it times out. A failed turn plays `GAME OVER` and a stopped one `Stopped`. [`finale_for`](../app/ox-desk-core/src/activity.rs)
- **Pocket Arcade waits for the player.** A game opens on `READY · PRESS START` and the first move starts it. It pauses when a request arrives or the turn ends, and names the outcome only from that turn's own result. An unfinished run with a score is kept when the cabinet closes, for as long as the app runs, and waits again when that game is reopened. The offer to resume appears only after the agent interrupted the game. On touch, a finger on the board moves the paddle or ship, and a swipe turns the snake.
- **Alive, never looping back:** Games in the activity strip (Snake, Invaders, Breakout, Pong) and processes (a growing tower, a scrolling shell, a test list) are deterministic simulations from the turn's seed that keep playing. They reset only through a game event such as a crash or a new wave. A change of act or scene is a short sweep, never a cut, and a game left for a tool call resumes where it was. Keep every frame a handful of quads with no per-tick allocation.
- **Tasteful easter eggs:** Small interactive cameos (tapping the live arcade sprite or marquee) are encouraged as long as they stay self-contained, never block primary interactions, never add layout jitter, and respect Reduce Motion.
- **Reduce Motion & battery hygiene:** Always honor both the system Reduce Motion setting and OX Mobile's local Reduce Motion toggle (`Palette::motion`), falling back to a crisp still key frame that depends only on the scene and the turn. Pause all timers when the window/app is inactive or backgrounded.

---

## 6. Pre-PR Design Checklist

Before opening a UI PR on Desktop or Mobile, verify every item:

- [ ] **One primary CTA per view** using the `accent_dim` key-cap bevel; all tabs/choices use uniform-height segmented/choice controls.
- [ ] **No raw theme/box overrides**—every surface uses `crate::kit` or `crate::arcade` tokens and looks balanced in both OX Arcade Dark and Light.
- [ ] **Settings belong in one of the 4 canonical groups**, with live Mobile disclosure summaries and non-blocking Desktop saves.
- [ ] **Mobile-only headless-host user check:** Can a phone-only user discover, reach, and exit this flow cleanly in 1–2 taps at large text sizes?
- [ ] **No UX traps:** Desktop overlays/Settings exit on `Esc` + click-outside/`← Back`; Mobile sheets have explicit `≥ 44pt` `Close`; `Deny` never clips; `Stop` stays visible while drafting.
- [ ] **Diff & status parity:** `+` = `success`, `−` = `error`, `@@` = `muted`, `+N −M` file counts, consistent status pills (`LIVE`, `NEEDS YOU`, `CONNECTING`, `IDLE`, `ENDED`).
- [ ] **Reduce Motion honored** and zero new compiler/Clippy warnings on Linux, iOS, and Android (`debug` + `release`).

## 7. Shared workbench and project navigation

Home presents **projects first, then activity across the selected host**, including threads in every project and unassigned folders. Preserve urgent items, pinned projects, full history and search. Desktop renders this navigator beside the active conversation. Mobile uses its existing Home tab. Fleet-wide browsing explicitly identifies its wider scope, as the [All hosts overview](#all-hosts-overview) does.

A project row opens a hub with its repository identity, host, mapped folders, sessions and **New thread**. The separate **+** on the row starts a thread in that project and follows the same folder and worktree rules as the hub. Use the selected host’s primary project folder for the ordinary start. A folder-specific start preserves that checkout. Home’s New thread uses scratch when supported. Resolve the command destination from stable host and project identities. The heading and draft show the actual host and cwd. Returning Home restores its unfiltered scope and previous scroll anchor.

Use one native proportional family for headings, labels, timestamps and conversation prose, with mono for code and paths. Titles, rows, tool summaries, decisions and the composer share a reading edge. Use the same edges for Settings headings, filter, live disclosure summaries, fields, errors and save feedback. Keep the desktop reading column bounded; on phones allow native wrapping, large type, safe areas, 44 pt targets and 48 pt decisions. Pin decision controls outside long command details. Keep host-owned and device-owned preferences visibly scoped.

A conversation opens at its newest message. Earlier history loads by itself when the reader scrolls within about a screen of the top, one page per request, without moving the message being read. Load more without scrolling only to fill a screen that the first page leaves short. Show nothing at the top, apart from a small floating pill while a page loads or a compact retry if it failed. Desktop and Mobile share this behavior. [Paging rules](../app/ox-desk-core/src/transcript/older.rs)

**A2A messages** carry the shared pixel relay, sender and a written status. Show the worker number and update number when available. Reserve the blue prompt stripe for the person. On Mobile, put the selectable sender below the badge and let the actions wrap below the message. Keep native agent tool activity in its tool row.

The [relay parser](../app/ox-desk-core/src/session_message.rs) uses the recorded sender first. Codex and Claude can omit application context from saved user messages. Antigravity can replay it as a resource or flattened text, and OpenCode can supply a synthetic part or a preceding synthetic message. Older records without a sender rely on complete notification envelopes. A pasted copy of an exact envelope is indistinguishable in those records. These labels only affect display and never establish authority.

Home starts compact. On Mobile, three quick taps on the OX mark reveal the game mascot and pixel scene. **Hide** tucks them away. The scene scrolls with the list. On Desktop, **Scene +** and **Scene −** change the scene visibility. The little ox opens Pocket Arcade. The sky reflects local time when painted. Catch the star five times for a visitor and tap again to replay. The scene schedules no frames, network requests or timers. Only the visibility preference persists.

The scene shows real state. Its monitors list one line per live thread on the hosts Home shows, the reading lamps burn while a request waits, and the moon has tonight's phase. Each completed round of the star hunt brings the next visitor: a saucer, a rocket, a whale, or an ox asleep on a cloud. A pumpkin, a tree and the number 256 each have their days of the year on the window sill. A frame stays within 144 quads, which a test enforces. [Home scene](../app/ox-desk-core/src/home_scene.rs)

The marquee, host selection and small activity sprites carry the cabinet finish through shared semantic tokens. Games remain Easter eggs. Honor house Dark/Light, live Omarchy System colors and native phone appearance/motion. Keep platform code in charge of clipboard, IME, accessibility and real window/phone navigation. [Paired workbench plan and mockups](design/desktop/arcade-redesign.md)

### All hosts overview

The Mobile **Hosts** tab and the Desktop sidebar let you view a single host or **All hosts**. All hosts shows a strict overview across the paired hosts, in three bands:

1. **NEEDS YOU:** every thread waiting on an approval or a question, from any host, in one band at the top. Each waiting conversation counts once, including when its family is expanded.
2. Per host, **LIVE:** threads running now.
3. Per host, **RECENT:** idle threads updated within the idle window, newest first, up to the idle rows per host. Defaults are 24 hours and 3 rows.

Older threads stay out. The Mobile host header opens that host’s Home and shows how many threads it left out. Desktop links to the host’s full activity at the end of its group. A host with nothing to show takes one line. Offline hosts stay listed with the age of their saved data. Rows keep their place while sessions update and move only when their state changes.

Switch to a host for its project list. Both scopes keep **New thread**, **New thread with…**, **New project** and **Routines** available when supported. The selected host owns these actions even when another host has the first waiting thread. Desktop names the destination above New thread. Mobile groups **New thread** with its route arrow and **New project** below a shared **Start on** label. **More** holds Routines. **Hosts** chooses the destination. Its **All hosts** option preserves that destination.

Both platforms keep workers under their lead. On Mobile, tap the worker count to open the family in place. A waiting worker also gets a direct shortcut in **NEEDS YOU** that names its parent. Opening the family keeps that shortcut available. When the lead itself is in the band, its expanded rows replace any separate shortcuts for those children. [Mobile overview](../app/ox-mobile/DESIGN.md#all-hosts-scope-on-home)

The scope choice and its three options (which hosts are included, the idle window and the idle rows per host) are device-local settings in the `WORKSPACE` group. By default every paired host is included. The [hierarchy rules](#leads-and-workers-in-session-lists) apply. A worker without a local lead appears in NEEDS YOU if waiting. Otherwise it counts toward its host’s other workers. On Mobile, tap that count to reveal their transcripts in place. Every platform selects the rows with `ox_desk_core::overview`. [Selection rules](../app/ox-desk-core/src/overview.rs)

The operator can order their hosts. The order is device-local, and every list of paired hosts on a device follows it: the overview's groups and band, the host list, the host picker and Settings. Hosts the saved order does not name, such as one paired since, follow the named ones in the order the list used before any was chosen, and which host is current never changes it. The rule is implemented once, in `ox_desk_core::overview::order`. [Order rules](../app/ox-desk-core/src/overview/order.rs)

### Leads and workers in session lists

Home, project hubs, Activity, desktop sidebars and host overviews all use the same conversation hierarchy. Top-level conversation rows represent sessions the operator talks to, including human handoffs. Show OX workers, native subagents and automated reviews beneath their recorded parent. Resolve ownership by host, scope and session ID even when a worker uses another route or checkout. Titles are display text and can be identical.

Keep ordinary worker branches collapsed by default. Show their count on the lead. A waiting worker surfaces its lead and a needs-attention indicator. Searching or filtering for a child reveals its ancestor chain and keeps the child directly openable. Paging, reconnecting, restoring saved sessions and merging live updates with history must preserve that relationship. If the parent is unavailable or belongs to another host, keep the worker discoverable in a clearly labeled, separate workers group. If any worker in that group needs approval, make the count and disclosure visible on the first page of Home and the project hub.

Apply this hierarchy on desktop, iOS and Android for every ordered pair of worker-capable harnesses. Codex, Claude Code, Antigravity and hosted OpenCode can each lead or work for each other, including another session of the same harness. An OX launch records the lead’s host, checkout, route and session independently of the worker’s. **Back to lead** opens that recorded conversation even when it uses a different harness or provider profile.

### Changes, plans and automated reviews

**Changes & plan** opens on the latest loaded turn in the selected conversation with a recorded file edit or plan. Show the turn and its files or plan together. Earlier and later move between turns with reviewable content. Offer older history when the host has more. Keep recorded paths visible when the harness saved a change without patch text. Copy uses the selected file and turn.

The lead’s Workers control counts active jobs, including workers waiting for input. Open it to see **Active** and **History** for that lead. When no jobs are active, **Worker history** opens the past sessions directly. Keep earlier transcripts reachable regardless of age. Opening a Guardian review shows its recorded approval decisions and rationales when available. Distinguish loading, a history error, and a review that finished loading with no recorded decision. Apply these rules on desktop, iOS and Android.
