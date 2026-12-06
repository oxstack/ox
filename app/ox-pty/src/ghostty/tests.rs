use super::*;
use crate::{
    AuthorizedClipboardRead, ClipboardContent, ClipboardLocation, ClipboardWrite, PromptEvent,
    PromptKind, TerminalEffect,
};
use std::sync::mpsc;

#[test]
fn routes_scroll_and_encodes_mouse_and_focus_using_live_modes() {
    let mut engine = Engine::new((3, 10)).unwrap();
    let position = MousePosition {
        x: 15.0,
        y: 25.0,
        cell_size: [10, 20],
    };
    let mods = MouseModifiers::default();
    engine.process(b"first\r\nsecond\r\nthird\r\nfourth");
    assert_eq!(
        engine.route_scroll(-1, position, mods).unwrap(),
        ScrollOutcome::Viewport
    );
    assert!(engine.grid().unwrap().contents().starts_with("first"));
    assert!(engine.encode_focus(true).unwrap().is_empty());

    engine.process(b"\x1b[?1049h\x1b[?1007h\x1b[?1h\x1b[?1004h");
    assert_eq!(
        engine.route_scroll(-2, position, mods).unwrap(),
        ScrollOutcome::Input(b"\x1bOA\x1bOA".to_vec())
    );
    assert_eq!(engine.encode_focus(true).unwrap(), b"\x1b[I");
    assert_eq!(engine.encode_focus(false).unwrap(), b"\x1b[O");

    engine.process(b"\x1b[?1002h\x1b[?1006h");
    assert_eq!(
        engine.route_scroll(1, position, mods).unwrap(),
        ScrollOutcome::Input(b"\x1b[<65;2;2M".to_vec())
    );
    let mut event = MouseEvent {
        action: MouseAction::Press,
        button: Some(MouseButton::Left),
        position,
        modifiers: MouseModifiers {
            shift: true,
            ..mods
        },
        any_button_pressed: true,
    };
    assert_eq!(engine.encode_mouse(event).unwrap(), b"\x1b[<4;2;2M");
    event.action = MouseAction::Motion;
    event.position.x += 10.0;
    assert_eq!(engine.encode_mouse(event).unwrap(), b"\x1b[<36;3;2M");
    assert!(engine.encode_mouse(event).unwrap().is_empty());
    event.action = MouseAction::Release;
    event.any_button_pressed = false;
    assert_eq!(engine.encode_mouse(event).unwrap(), b"\x1b[<4;3;2m");

    engine.process(b"\x1b[?1016h");
    assert_eq!(
        engine.route_scroll(-1, position, mods).unwrap(),
        ScrollOutcome::Input(b"\x1b[<64;15;25M".to_vec())
    );
    event.position.x = f32::MAX;
    assert_eq!(
        engine.encode_mouse(event).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );

    engine.process(b"\x1b[?1015h");
    assert_eq!(
        engine.route_scroll(1, position, mods).unwrap(),
        ScrollOutcome::Input(b"\x1bOB".to_vec())
    );
    engine.process(b"\x1b[?1002l\x1b[?1007l\x1b[?1004l");
    assert_eq!(
        engine.route_scroll(1, position, mods).unwrap(),
        ScrollOutcome::Viewport
    );
    assert!(engine.encode_focus(false).unwrap().is_empty());
}

#[test]
fn palette_updates_recolor_existing_indexed_cells_in_a_delta() {
    use ox_terminal_grid::ViewportUpdate;
    let mut engine = Engine::new((3, 10)).unwrap();
    engine.process(b"\x1b[31mA");
    engine.viewport_update(true).unwrap();
    let mut palette = engine.palette().unwrap();
    palette[1] = [1, 23, 45];
    engine
        .set_theme(&TerminalTheme {
            palette: Some(palette),
            ..Default::default()
        })
        .unwrap();
    let ViewportUpdate::Delta(delta) = engine.viewport_update(false).unwrap() else {
        panic!("theme changed without a resize");
    };
    assert!(
        delta
            .rows
            .iter()
            .any(|(y, row)| *y == 0 && row.cells[0].foreground == Some([1, 23, 45]))
    );
}

#[test]
fn theme_queries_and_grid_use_effective_colors() {
    let mut engine = Engine::new((3, 10)).unwrap();
    let mut palette = engine.palette().unwrap();
    palette[1] = [30, 40, 50];
    engine
        .set_theme(&TerminalTheme {
            foreground: Some([1, 2, 3]),
            background: Some([4, 5, 6]),
            cursor: Some([7, 8, 9]),
            palette: Some(palette),
        })
        .unwrap();
    engine.process(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]4;1;?\x07");
    let replies: Vec<_> = engine.drain_replies().collect();
    let replies = std::str::from_utf8(&replies).unwrap();
    assert!(replies.contains("10;rgb:0101/0202/0303"), "{replies:?}");
    assert!(replies.contains("11;rgb:0404/0505/0606"), "{replies:?}");
    assert!(replies.contains("4;1;rgb:1e1e/2828/3232"), "{replies:?}");

    engine
        .process(b"\x1b]10;#112233\x07\x1b]4;1;#778899\x07\x1b[31;58;5;1;4:3;2;5;8;9;53mX\x1b[5 q");
    let grid = engine.grid().unwrap();
    assert_eq!(grid.presentation.foreground, Some([0x11, 0x22, 0x33]));
    assert_eq!(grid.presentation.background, Some([4, 5, 6]));
    assert_eq!(grid.presentation.cursor_color, Some([7, 8, 9]));
    assert_eq!(grid.presentation.cursor_shape, CursorShape::Bar);
    assert!(grid.presentation.cursor_blink);
    let cell = &grid.rows[0].cells[0];
    assert_eq!(cell.foreground, Some([0x77, 0x88, 0x99]));
    assert_eq!(cell.underline_color, cell.foreground);
    assert_eq!(cell.underline, Underline::Curly);
    assert!(cell.faint && cell.blink && cell.invisible && cell.strikethrough && cell.overline);

    engine.process(b"\x1b]110\x07\x1b]104;1\x07\x1b[4 q");
    let grid = engine.grid().unwrap();
    assert_eq!(grid.presentation.foreground, Some([1, 2, 3]));
    assert_eq!(grid.rows[0].cells[0].foreground, Some([30, 40, 50]));
    assert_eq!(grid.presentation.cursor_shape, CursorShape::Underline);
    assert!(!grid.presentation.cursor_blink);
}

#[test]
fn emits_owned_effects_and_tracks_links_and_prompt_rows() {
    let mut engine = Engine::new((3, 10)).unwrap();
    let (tx, rx) = mpsc::channel();
    engine.set_hooks(TerminalHooks {
        effect: Some(Box::new(move |effect| tx.send(effect).unwrap())),
        ..TerminalHooks::default()
    });
    engine.process(
        b"\x07\x1b]2;Build\x07\x1b]7;file://localhost/tmp/project\x07\x1b]777;notify;Build;",
    );
    engine.process(b"Ready\x1b\\\x1b]133;A\x07\x1b]8;;https://example.test\x07link\x1b]8;;\x07!\x1b]133;D;2\x07");
    assert_eq!(engine.title().unwrap(), "Build");
    assert_eq!(
        engine.working_directory().unwrap(),
        "file://localhost/tmp/project"
    );
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        [
            TerminalEffect::Bell,
            TerminalEffect::TitleChanged("Build".into()),
            TerminalEffect::WorkingDirectoryChanged("file://localhost/tmp/project".into()),
            TerminalEffect::Notification {
                title: "Build".into(),
                body: "Ready".into()
            },
            TerminalEffect::Prompt(PromptEvent::Start(PromptKind::Primary)),
            TerminalEffect::Prompt(PromptEvent::CommandEnd {
                exit_code: Some(2),
                error: String::new()
            }),
        ]
    );
    let grid = engine.grid().unwrap();
    assert_eq!(grid.rows[0].prompt, PromptMark::Prompt);
    assert_eq!(
        grid.rows[0].cells[3].hyperlink.as_deref(),
        Some("https://example.test")
    );
    assert_eq!(engine.hyperlink_at(0, 4).unwrap(), None);
}

#[test]
fn deferred_clipboard_read_does_not_send_an_empty_reply() {
    let mut engine = Engine::new((3, 10)).unwrap();
    engine.set_hooks(TerminalHooks {
        clipboard_read: Some(Box::new(|_| ClipboardReadDecision::DeferOsc52)),
        ..TerminalHooks::default()
    });
    engine.process(b"\x1b]52;c;?\x07");
    assert_eq!(engine.drain_replies().next(), None);
    engine.process(b"\x1b[6n");
    assert_eq!(engine.drain_replies().collect::<Vec<_>>(), b"\x1b[1;1R");
}

#[test]
fn clipboard_reads_require_authorization_for_each_request() {
    let mut engine = Engine::new((3, 10)).unwrap();
    engine.process(b"\x1b]52;c;?\x07");
    let denied: Vec<_> = engine.drain_replies().collect();
    assert!(denied.starts_with(b"\x1b]52;c;"));
    assert!(denied.ends_with(b";\x1b\\") || denied.ends_with(b";\x07"));
    let (tx, rx) = mpsc::channel();
    let mut allowed = true;
    engine.set_hooks(TerminalHooks {
        clipboard_write: Some(Box::new(move |write| tx.send(write).is_ok())),
        clipboard_read: Some(Box::new(move |read| {
            assert_eq!(read.location, ClipboardLocation::Standard);
            assert_eq!(read.mimes, ["text/plain"]);
            if std::mem::take(&mut allowed) {
                ClipboardReadDecision::Allow(AuthorizedClipboardRead {
                    contents: vec![ClipboardContent {
                        mime: "text/plain".into(),
                        data: b"private".to_vec(),
                    }],
                    available: vec![],
                })
            } else {
                ClipboardReadDecision::Deny
            }
        })),
        ..TerminalHooks::default()
    });
    engine.process(b"\x1b]52;c;aGVsbG8=\x07\x1b]52;c;?\x07");
    let reply: Vec<_> = engine.drain_replies().collect();
    assert!(String::from_utf8(reply).unwrap().contains("cHJpdmF0ZQ=="));
    assert_eq!(
        rx.try_recv().unwrap(),
        ClipboardWrite {
            location: ClipboardLocation::Standard,
            program: String::new(),
            contents: vec![ClipboardContent {
                mime: "text/plain".into(),
                data: b"hello".to_vec()
            }],
        }
    );
    engine.process(b"\x1b]52;c;?\x07");
    assert_eq!(engine.drain_replies().collect::<Vec<_>>(), denied);
}
