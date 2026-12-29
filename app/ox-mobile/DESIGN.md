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
| `arcade::status_pill(palette, Tone::*, "LABEL", cx)` | Every status indicator (`LIVE`, `RUNNING`, `NEEDS YOU`, `PENDING`, `APPLIED`, `ACTIVE`, `CLOSED`). |
| `arcade::banner(palette, Tone::*, "LABEL", msg, cx)` | Errors, warnings, notices, and recovery prompts (`3px` semantic left stripe on a bordered `panel` card). |
| `arcade::primary_keycap(button(...), palette)` | At most **one** primary CTA per screen (`48pt` tall, `accent` fill, `3pt` `accent_dim` bottom key-cap bevel). On Home, only **New thread** gets the bevel. **New project** shares its height. Never style destructive actions as primary. |
| `arcade::stripe(color)` | The `3pt` semantic edge inside a card or banner. It is inset by the card radius, so the corners stay round. |
| `arcade::disclosure(ink, open)` | Pixel chevron for a row that folds. Text glyphs such as `▸` are missing from the Android fonts. |
| `arcade::choice_mark(palette, selected, multi)` | Round (one answer) or square (several) mark before an option. |
| `conversation_rows::prompt_card(…)`, `option_row(…)`, `selectable(…)` | A sent message, an answer with its description, and plain text the reader can select. Use `selectable_line` for the lines of a file. `gpui_base::SelectableText` has no Copy menu on a phone. |
| `code_copy::quiet_copy(…)` | Copy without a pill, for a message, plan, output or name. Use `copy_pill` inside a code or command well. |
| `arcade::mono_well(palette, cx)` | Shell commands, paths, patches and raw config use the theme mono, which is the terminal's typeface. PTY screens use the same recessed surface and the [native terminal typeface and cell metrics](../../docs/design-system.md#native-terminal-typography). |
| `arcade::eyebrow(palette, Tone::*, "LABEL", cx)` | Uppercase monospaced role/card eyebrow (`YOU`, `AGENT`, `PLAN`, `COMMAND`, `FILES`, `PROJECT`). |
| `arcade::cartridge(palette, kind, vivid)` | 7×7 provider/worker icon (`arcade::cartridge_for_route(&route)` or `Cartridge::Worker`). |
| `arcade::marquee(palette, hot, compact)` | Pixel OX cabinet marquee — root headers (`Home`) and the `Pair` hero only; never duplicate on the same screen. |
| `arcade::runner::PetOx` | The ox on an empty list. A tap makes it trot for a second, and every tenth earns a heart. It stands still otherwise, and always with reduced motion. |
| `arcade::runner::Runner` | Paints the shared `ox_desk_core::activity::Stage` at 8 fps, the same scenes as Desktop: Snake, Invaders, Breakout and Pong played continuously, plus reading, building, shell, test, worker, `INSERT COIN` and finale acts. The sprite sits in a `44pt` touch target and opens Pocket Arcade. Automatically pauses when inactive or when the phone or this app asks for reduced motion. |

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
- **Screen transitions:** `Mobile::navigate` records how a screen arrived. A deeper
  screen slides in 20pt from the right, Back slides it in from the left, and tabs fade.
  Each takes 160 ms and is over at once under Reduce Motion.
- **Back:** The header button, the iOS edge swipe and Android's system Back all call
  `Mobile::go_back`. It closes the nearest layer first (`back.rs`): the pocket game, an
  open sheet, Home's **More**, project settings, a terminal's menu, fix actions, bar or key panel,
  then the screen. Back on the game does
  what its **Close** does and keeps an unfinished run with a score. On Android an open
  keyboard closes before any of them. At the root, Android's Back leaves the app.
  Give a new sheet its own layer there. Activity opened from a conversation's
  "N other conversations need you" returns to a conversation, which keeps the way
  back it had.
- **Tabs:** Tapping the tab in front returns its screen to the top. On Home, tapping it
  again from the top refreshes. The Home badge counts what waits on every included host.
- **Little height** (`layout.rs`): In landscape or a short split-screen window an approval
  takes the whole body, with its decisions beside the detail when the window is wide, and
  the controls and transcript return with the answer. The composer grows to at most two
  lines on iPhone and three on Android, not five. A terminal's compose line follows it.
  When the keyboard leaves under 300pt, **Done** moves into the header and the
  conversation controls step aside until it closes.
- **Width:** Text and controls stay in a centered column of at most 720pt. Bars paint the
  full width. Lists and `scroll` span the side gutters, so a drag there still scrolls.
  The terminal uses every column it can get.
- **Restraint:** No scanlines, glow, gradients over content, blurred drop shadows, or
  sentence-length pixel labels. Keep uppercase monospaced labels to 1–4 words.

## Terminal input

- The terminal screen asks for the keyboard when tapped and keeps it while the
  user scrolls. Actions on a selection sit beside it, never only in the menu.
- Put the keys an agent's menus need first in the key row: a narrow phone shows
  about five. **Aa**, **•••** and the keyboard key stay pinned at its end.
- The compose line is the platform's own text field with correction, on iPhone
  the UIKit composer below the GPUI view. Direct typing turns correction and
  smart punctuation off. Keep the switch between them one tap away.
- A spelling fix has its own fixed place between the scrolling keys and the
  pinned ones. It is empty when there is no fix, so a fix never moves a key.
  Show one fix, at the full height of a key cap.
- While the user types in a small space, give it to the rows around the prompt.

## Session hierarchy

Home, Activity and each project hub follow the [shared lead and worker rules](../../docs/design-system.md#leads-and-workers-in-session-lists). Tapping the lead opens the conversation. Its separate worker disclosure expands the nested rows and keeps the lead in place. A worker search result includes its lead even when only the child's title matches.

Inside a conversation, one **Workers** control counts active work. It shares the route and access row when space allows and moves into **Tools** at narrow widths or larger type. If only history remains, **Worker history** lives in **Tools**. Keep the **Active** and **History** choices above the scrolling list. Group linked workers by host identity. The whole row opens a transcript when the lead supplies a destination. A summary without a destination has no chevron.

## All hosts scope on Home

The Home header has the OX mark, title and **More**. Three quick taps on the mark reveal the sky, star hunt and game mascot. **Hide** returns to a plain header. Five quick taps still open the cabinet, on the run left in it if there is one. Keep these extras off the default screen. The sun or moon, stars and ridge keep to the gap between the title and the buttons, and only the sky tint is left when that gap is too narrow.

Pocket Arcade stacks its board and controls. On a phone held sideways the controls stand beside the board, and on a tablet the board grows to `14pt` cells.

Search on the combined view looks through the threads of every included host and shows each match under its host and its recorded lead. Workers whose lead is not listed there follow under an **Other workers** heading. It covers what the phone holds: live lists, saved copies and the open host's history. Say so when older threads may be missing, and offer the host's own Home for the rest.

**Hosts** is the only host picker on a paired Home. With two or more paired hosts, the first choice there is **All hosts**. It returns to the combined view without changing where new work starts. Opening a specific host switches to its own Home once the connection succeeds. Keep a fallback Hosts action during recovery if the tab bar is absent.

**More** reveals **Routines**, **Refresh** and **Paste link** when supported. **Close** stays in the title bar. Selecting an action, leaving Home or backgrounding the app closes the tools.

The list follows the [shared overview contract](../../docs/design-system.md#all-hosts-overview) using `ox_desk_core::overview`.

- **NEEDS YOU** lists each waiting conversation with its host and project or its direct parent’s title. Tap the waiting conversation to open it. Approvals for threads that have yet to start share one row per host, which opens Activity’s **Needs you** list. Count each waiting conversation and draft once.
- **Host cards** start with the name, connection, saved age if applicable, and what the overview left out. Tap the header to open that host’s Home. A thread takes one line at least 44pt tall with a cartridge, title, and either `LIVE` or the idle age. A running worker makes its lead show `LIVE`. Tap the title to open the conversation or the worker count to reveal its family in place. The label shortens to a number and chevron when space is tight. Waiting workers remain directly reachable in NEEDS YOU. If a waiting lead is expanded there, its children appear under it and their separate shortcuts disappear.
- **Other workers** is a separate touch target in the header, also on a host with no visible leads. Tap to reveal families without a local lead, live first and then newest saved activity. Tap a title to open that transcript on its own host. The host name and older count still open Home.
- **One-line hosts** include quiet hosts, offline hosts without saved rows, and hosts too old to list their sessions. Tap a quiet or offline host to open Home (its saved copy while it is unreachable) or an outdated host to show its explanation beside the activity counts.
- Both views use the same creation bar above the tabs. **Start on** names the destination. The **New thread** keycap and its arrow form one split control. The arrow opens the harness and provider choices. **New project** sits next to it at the same height. Keep the arrow with its button when the row wraps at larger text sizes. Hide the bar when the search keyboard is up.

A card is drawn as segments of one surface, one per virtual row, so rows measure alone and keep their identity. Tapping a thread on another host switches to that host, as Hosts does, and opens the thread there. A host the overview stopped following keeps its last list, with its running and waiting state, until the next snapshot replaces it; only a host known to be unreachable, or never seen live, shows the saved copy. The overview reads no session history from other hosts: their recent idle threads are the sessions their live list carries, plus the copy Home saved at the phone's last visit to that host and, for a host the phone just switched away from, the history Home had read there. A host never opened on this phone, or one with an old saved copy, can therefore show fewer recent idle threads than its own Home.

## What Home and Activity know

- Every thread row ends in one state: `LIVE`, `NEEDS YOU` or the age of its last activity.
- A saved copy says when it was saved, in one line. While it refreshes, that line replaces the loading strip. When the host cannot be reached, the line offers **Retry**.
- Session history that is still loading or failed to load has its own line with **Retry** beside the affected list. An empty list claims there are no sessions only after the history has been read.
- While a lost live list reopens, its rows stay. After the first failed attempts Activity says **OFFLINE** and lists the history the phone holds. For a host that removed this phone it lists nothing and says **NOT PAIRED**.
- **+ Project** appears once per folder without a project. **See all** opens Activity.

## Pairing

The first screen asks for one thing: scan the code or paste the invitation. **Paste invitation** reads the clipboard and starts pairing only for an invitation; anything else explains below the button what was expected. Submitting an empty field focuses it and says what to enter.

## Host order

Hosts › `PAIRED HOSTS` › **Reorder** turns the host list into compact rows, each with the host's name and state and `Up` and `Down` buttons (44pt, disabled at the ends); **Done** leaves. A move applies and is saved at once. The editor closes when its screen is left, the app goes to the background, the host changes or fewer than two hosts remain. Settings › `WORKSPACE` › **All hosts overview** shows the same `Reorder` control on its host list. The order is stored on the phone with the All hosts choices (`order`, by pairing) and every list of paired hosts on the phone follows it through `ox_desk_core::overview::order`: the overview's cards, lines and band, the Hosts tab, the All hosts settings list, Hosts' needs-attention buttons and the hand-off destinations. Hosts the saved order does not name, such as one paired since, follow by name. A pairing that can no longer be opened stays last.

Settings › `WORKSPACE` › **All hosts overview** also chooses the included hosts (all by default), the idle window and the idle rows per host.
