# OX Mobile Design System (OX Arcade)

Every screen and native surface in `app/ox-mobile` follows the shared
**OX Arcade Design System** ([docs/design-system.md](../../docs/design-system.md)),
covering unified Desktop + Mobile button grammar, the 4-group Settings
architecture, and headless-host mobile-only parity. This file documents the
mobile-specific `crate::arcade` primitives and iOS/Android layout rules.

**Core principle:** *The cabinet is pixel, the screen is clean.*
Chrome, navigation, status, and identity use the 80s arcade palette and pixel
sprites. Transcripts, markdown, code, diffs, and forms stay calm, structured,
and highly legible at every text size.

## 1. Never hard-code ad hoc styles — use `crate::arcade`

All GPUI views in `app/ox-mobile/src/` should read `let palette = crate::arcade::Palette::get(cx);`
and build surfaces with the shared primitives in `src/arcade.rs`:

| Primitive | When to use |
| --- | --- |
| `arcade::card(palette)` | Every grouped panel, row card, or form block (`panel` fill, `1px` `line` border, `8pt` radius, `12pt` padding). Do not hand-roll `div().p_2().rounded_md().bg(cx.theme().secondary)`. |
| `arcade::selectable_card(palette, selected)` | Tappable list rows, route/model choices, and harness cards (`12pt` horizontal padding, `44pt` min height, left-aligned title + `22pt`-indented subtitle under a `14pt` cartridge; highlights with `raised` fill and `accent` border when selected). Prefer `arcade::tappable_card(id, palette, selected)` for interactive rows so touch-down (`.active`) feedback stays consistent. |
| `arcade::tab_icon(palette, TabIcon::*, active)` | Crisp 7×7 pixel navigation icons (`Home`, `Hosts`, `Settings`) for the bottom tab bar. |
| `arcade::keyboard_glyph(ink, hide)` | Pixel keyboard icon for show/hide keyboard key caps (the terminal key row). `hide` adds the down chevron. |
| `arcade::section_rule(palette, "SECTION", cx)` | Every section heading (12px accent dash, uppercase monospaced label, crisp hairline). |
| `arcade::status_pill(palette, Tone::*, "LABEL", cx)` | Every status indicator (`LIVE`, `RUNNING`, `READY`, `NEEDS YOU`, `PENDING`, `APPLIED`, `ACTIVE`, `CLOSED`). |
| `arcade::banner(palette, Tone::*, "LABEL", msg, cx)` | Errors, warnings, notices, and recovery prompts (`3px` semantic left stripe on a bordered `panel` card). |
| `arcade::primary_keycap(button(...), palette)` | At most **one** primary CTA per screen (`48pt` tall, `accent` fill, `3pt` `accent_dim` bottom key-cap bevel). The one exception is Home's start row, **New thread** and **New project**, in a wrapping row. Never style destructive actions as primary. |
| `arcade::mono_well(palette, cx)` | Shell commands, paths, patches and raw config use the theme mono. PTY screens use the same recessed surface and the [native terminal typeface and cell metrics](../../docs/design-system.md#native-terminal-typography). |
| `arcade::eyebrow(palette, Tone::*, "LABEL", cx)` | Uppercase monospaced role/card eyebrow (`YOU`, `AGENT`, `PLAN`, `COMMAND`, `FILES`, `PROJECT`). |
| `arcade::cartridge(palette, kind, vivid)` | 7×7 provider/worker icon (`arcade::cartridge_for_route(&route)` or `Cartridge::Worker`). |
| `arcade::marquee(palette, hot, compact)` | Pixel OX cabinet marquee — root headers (`Home`) and the `Pair` hero only; never duplicate on the same screen. |
| `arcade::runner::Runner` | Paints the shared `ox_desk_core::activity::Stage` at 8 fps, the same scenes as Desktop: Snake, Invaders, Breakout and Pong played continuously, plus reading, building, shell, test, worker, `INSERT COIN` and `HIGH SCORE` acts. Automatically pauses when inactive or when the phone or this app asks for reduced motion. |

## 2. Semantic color roles (Dark & Light)

`arcade::apply_theme(cx, dark, font_size)` configures every `gpui_component::Theme`
token automatically in both **OX Arcade Dark** and **OX Arcade Light**:

| Token | Role | Dark | Light |
| --- | --- | --- | --- |
| `bg` | Page canvas | `#191a29` | `#f5f5fa` |
| `nav` | Safe areas, cabinet header, composer dock, terminal wells | `#12131f` | `#ffffff` |
| `panel` | Cards, editor surface, banners | `#222538` | `#eceef8` |
| `raised` | Default buttons, active tabs | `#2d3149` | `#e3e6f4` |
| `line` / `line_strong` | Card hairlines / input & bezel borders | `#3d415a` / `#494c6c` | `#a9b0c7` / `#6875a6` |
| `fg` / `muted` | Primary / secondary ink (WCAG AA >= 4.5:1) | `#f0eff8` / `#b4b7ce` | `#191d32` / `#47516d` |
| `accent` / `accent_dim` | Selection, primary CTA / 3pt key-cap bevel | `#a6b9ff` / `#6b81c8` | `#465d9c` / `#2f4274` |
| `warning` | Needs you / approval / pending / YOLO | `#f3bc80` | `#935119` |
| `success` | Connected / running / live / applied | `#92d9bc` | `#216747` |
| `error` | Failed / destructive / closed | `#f3a598` | `#a82f35` |

Color always carries meaning: never use `warning`, `success`, or `error` decoratively,
and always pair color with visible text.

## 3. Apple HIG & Android layout rules

- **Touch targets:** Every interactive control is at least `44pt` tall (`arcade::TOUCH_TARGET`),
  and primary CTAs / approval decisions are `48pt` (`arcade::PRIMARY_HEIGHT`).
- **List alignment:** Use `mobile_list` for virtual lists. Headers, cards, and section rules share the viewport’s horizontal margins. Chips can keep their natural widths inside a wrapping row.
- **Dynamic Type / Large text:** Never clip controls horizontally. Use `.min_w_0().truncate()`
  on single-line titles/paths, and `.flex_wrap()` on horizontal action/chip rows so
  small screens (320pt) at `Largest` text size stay usable.
- **Safe areas & keyboards:** Native iOS chrome (`App.m`, `Composer.m`, `QRScanner.m`)
  must use dynamic `UIColor colorWithDynamicProvider:` with the exact OX Arcade Dark/Light
  hex values and constrain to `safeAreaLayoutGuide` / `keyboardLayoutGuide`.
- **Reduce Motion:** Rust animation reads `Palette::motion`, which combines the phone's
  setting with this app's `preferences::ReduceMotion` choice. The app follows the phone
  by default and can ask for reduced motion. The same choice sets GPUI's motion flag
  for component transitions. Objective-C uses `UIAccessibilityIsReduceMotionEnabled()`.
  Use a crisp still frame or non-animated transition when motion is reduced.
- **Restraint:** No scanlines, glow, gradients over content, blurred drop shadows, or
  sentence-length pixel labels. Keep uppercase monospaced labels to 1–4 words.

## Session hierarchy

Home, Activity and each project hub follow the [shared lead and worker rules](../../docs/design-system.md#leads-and-workers-in-session-lists). Tapping the lead opens the conversation. Its separate worker disclosure expands the nested rows and keeps the lead in place. A worker search result includes its lead even when only the child's title matches.

## All hosts scope on Home

With two or more paired hosts, Home's first row is the two-segment scope control, **All hosts** and the selected host (`<name> ▾`), both uniform-height `.selected()` buttons, followed by a quiet **More** control. More opens a small inline sheet with an explicit `Close` holding `Refresh` and, while a host connection is open, `Paste link`; choosing either closes it. It also closes when Home is left, the app goes to the background, the host changes or the scope control goes away. While a refresh runs, More reads `Loading…` and waits. The row fits one line at 390pt and default text size and wraps at larger sizes. The host segment shows Home exactly as before; tapping it while it is selected opens Hosts. With one paired host the row keeps its `Host · <name>`, `Refresh` and `Paste link` buttons unchanged. The choice is stored on the phone and survives Back from a conversation and relaunch.

All hosts follows the [shared overview contract](../../docs/design-system.md#all-hosts-overview) and selects its rows with `ox_desk_core::overview` (`src/all_hosts.rs`). Below the scope row it shows:

- **`NEEDS YOU · n`**: one card whose rows have two lines, the title and `NEEDS YOU`, then the host and either the project (a waiting lead) or `under <lead title>` (a waiting worker, listed itself so one tap opens the conversation that asked; the title named is its direct parent's). A lead that waits itself is listed here and not in its host's card. Two rows that wait keep the order the phone first saw them in. The count is the rows listed plus approvals waiting on threads not started yet, which get one row per host that opens Activity's Needs approval list there.
- **One card per host with threads to list.** Its first row is the host header (`N0RPAN · online · 74 ms`, or `offline · saved 3h ago` while it shows the copy Home saved) with what the overview left out at its trailing edge (`3 older ›`); tapping the header opens that host's own Home with the host segment selected. The threads follow under hairlines, one line each and at least 44pt tall: cartridge, title, a muted worker count when it fits beside the title (`15 workers`, dropped first when the row is tight), and `LIVE` or the idle age (`2h`). One tap opens the conversation. Workers stay hidden behind their lead, whose row shows their rolled-up state: a live worker shows the lead `LIVE`. A lead whose worker waits keeps its row here, with the state of the rest of its family and the usual idle window and cap, while the worker is listed in NEEDS YOU.
- **One line per host with nothing listed**: a quiet host, an offline host without saved rows, or a host too old to list its sessions. The outdated line keeps its running and waiting counts; tapping it shows the explanation in place, at once (no animation, so Reduce Motion changes nothing). A quiet line opens that host's Home.
- A single `New thread · <current host>` key-cap pinned below the list.

This differs from the Desktop sidebar, which keeps a family's workers behind a disclosure under the lead. A card is drawn as segments of one surface, one per virtual row, so rows measure alone and keep their identity. Tapping a thread on another host switches to that host, as Hosts does, and opens the thread there. A host the overview stopped following keeps its last list, with its running and waiting state, until the next snapshot replaces it; only a host known to be unreachable, or never seen live, shows the saved copy. The overview reads no session history from other hosts: their recent idle threads are the sessions their live list carries, plus the copy Home saved at the phone's last visit to that host and, for a host the phone just switched away from, the history Home had read there. A host never opened on this phone, or one with an old saved copy, can therefore show fewer recent idle threads than its own Home.

## Host order

Hosts › `PAIRED HOSTS` › **Reorder** turns the host list into compact rows, each with the host's name and state and `Up` and `Down` buttons (44pt, disabled at the ends); **Done** leaves. A move applies and is saved at once. The editor closes when its screen is left, the app goes to the background, the host changes or fewer than two hosts remain. Settings › `WORKSPACE` › **All hosts overview** shows the same `Reorder` control on its host list. The order is stored on the phone with the All hosts choices (`order`, by pairing) and every list of paired hosts on the phone follows it through `ox_desk_core::overview::order`: the overview's cards, lines and band, the Hosts tab, the All hosts settings list, Hosts' needs-attention buttons and the hand-off destinations. Hosts the saved order does not name, such as one paired since, follow by name. A pairing that can no longer be opened stays last.

Settings › `WORKSPACE` › **All hosts overview** also chooses the included hosts (all by default), the idle window and the idle rows per host.
