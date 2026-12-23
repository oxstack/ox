//! Native window chrome, integrated titlebar regions, Linux CSD controls, and macOS app menus.
use crate::appearance::{Palette, Step, mix};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{Icon, IconName, InteractiveElementExt as _, Sizable as _};

/// Standard height for integrated top window chrome.
/// On macOS, traffic lights at `y = 13` (14 px tall) centre cleanly inside 40 px.
pub const TITLEBAR_HEIGHT: f32 = 40.;
/// Leading horizontal clearance for macOS traffic lights (`x = 14`, width ~54 px, + 10 px gap).
const MACOS_TRAFFIC_LIGHT_INSET: f32 = 78.;
/// Vertical position of macOS traffic lights inside the integrated titlebar.
const MACOS_TRAFFIC_LIGHT_ORIGIN: (f32, f32) = (14., 13.);
/// Height of the sidebar's top Living Sky header when no leading window chrome shares it.
pub const SKY_HEADER_HEIGHT: f32 = 56.;
/// Height of the sidebar's continuous Living Sky header when macOS traffic lights or
/// left-side Linux window buttons float in its upper band.
pub const SKY_HEADER_CHROME_HEIGHT: f32 = 88.;

actions!(
    ox_desktop,
    [
        Quit,
        Hide,
        HideOthers,
        ShowAll,
        CloseWindow,
        MinimizeWindow,
        ZoomWindow,
        ToggleFullScreen,
        About,
        OpenSettings,
        CheckForUpdates,
        NewThread,
        NewProject,
        CommandPalette,
        ToggleSidebar,
        ToggleChanges,
        FindInTranscript,
        NextThread,
        PreviousThread,
        KeyboardShortcuts,
        Documentation,
    ]
);

const DOCUMENTATION: &str = "https://github.com/oxstack/ox/tree/main/docs";

/// The menu bar's commands. They act on the main window, wherever the keyboard is.
/// The shortcuts stay with the window that handles them: a second binding here would
/// run a command twice.
fn install_menu_commands(cx: &mut App) {
    use crate::{app::in_main_window, preferences::Page};
    use ox_desk_core::keys::Command;
    fn run(cx: &mut App, command: Command) {
        in_main_window(cx, move |workspace, window, cx| {
            workspace.run_command(command, window, cx)
        });
    }
    fn settings(cx: &mut App, page: Option<Page>) {
        in_main_window(cx, move |workspace, window, cx| {
            workspace.in_workbench(window, cx, move |host, window, cx| {
                host.open_settings_at(page, window, cx)
            })
        });
    }
    cx.on_action(|_: &About, cx| settings(cx, Some(Page::About)));
    cx.on_action(|_: &OpenSettings, cx| settings(cx, None));
    cx.on_action(|_: &CheckForUpdates, cx| {
        crate::updates::check_now(cx);
        settings(cx, Some(Page::About));
    });
    cx.on_action(|_: &NewThread, cx| run(cx, Command::New));
    cx.on_action(|_: &NewProject, cx| {
        in_main_window(cx, |workspace, window, cx| {
            workspace.in_workbench(window, cx, |host, _, cx| host.new_project(cx))
        });
    });
    cx.on_action(|_: &CommandPalette, cx| run(cx, Command::Palette));
    cx.on_action(|_: &ToggleSidebar, cx| run(cx, Command::Sidebar));
    cx.on_action(|_: &ToggleChanges, cx| run(cx, Command::Changes));
    cx.on_action(|_: &FindInTranscript, cx| run(cx, Command::Find));
    cx.on_action(|_: &NextThread, cx| run(cx, Command::Next));
    cx.on_action(|_: &PreviousThread, cx| run(cx, Command::Previous));
    cx.on_action(|_: &KeyboardShortcuts, cx| run(cx, Command::Shortcuts));
    cx.on_action(|_: &Documentation, cx| cx.open_url(DOCUMENTATION));
}

/// Standard native window options for every OX Desktop window.
///
/// - On macOS: full-size content view with transparent titlebar, positioned traffic lights,
///   and app-owned drag handling so interactive controls in the header respond immediately.
/// - On Linux: requests client-side decorations (`WindowDecorations::Client`), which
///   eliminates the legacy server titlebar on Wayland and composited X11 while falling back
///   cleanly to `Decorations::Server` on non-composited X11 (such as Xvfb CI).
pub fn window_options(
    title: impl Into<SharedString>,
    bounds: Bounds<Pixels>,
    min_size: Option<Size<Pixels>>,
    app_id: Option<&'static str>,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            appears_transparent: true,
            traffic_light_position: Some(point(
                px(MACOS_TRAFFIC_LIGHT_ORIGIN.0),
                px(MACOS_TRAFFIC_LIGHT_ORIGIN.1),
            )),
        }),
        app_owns_titlebar_drag: true,
        window_decorations: Some(WindowDecorations::Client),
        window_min_size: min_size,
        app_id: app_id.map(Into::into),
        ..Default::default()
    }
}

/// Observe platform chrome state that affects integrated window controls.
pub fn observe_window(window: &mut Window) {
    window
        .observe_button_layout_changed(|window, _| {
            window.refresh();
        })
        .detach();
}

/// Register native application actions and menu bar entries.
pub fn install_app_menus(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.on_action(|_: &MinimizeWindow, cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.minimize_window());
        }
    });
    cx.on_action(|_: &ZoomWindow, cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.zoom_window());
        }
    });
    cx.on_action(|_: &ToggleFullScreen, cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.toggle_fullscreen());
        }
    });

    if cfg!(target_os = "macos") {
        install_menu_commands(cx);
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("cmd-alt-h", HideOthers, None),
            KeyBinding::new("cmd-w", CloseWindow, None),
            KeyBinding::new("cmd-m", MinimizeWindow, None),
            KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
        ]);
        cx.set_menus(vec![
            Menu {
                name: "OX Desktop".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("About OX Desktop", About),
                    MenuItem::action("Check for Updates…", CheckForUpdates),
                    MenuItem::separator(),
                    MenuItem::action("Settings…", OpenSettings),
                    MenuItem::separator(),
                    MenuItem::os_submenu("Services", SystemMenuType::Services),
                    MenuItem::separator(),
                    MenuItem::action("Hide OX Desktop", Hide),
                    MenuItem::action("Hide Others", HideOthers),
                    MenuItem::action("Show All", ShowAll),
                    MenuItem::separator(),
                    MenuItem::action("Quit OX Desktop", Quit),
                ],
            },
            Menu {
                name: "File".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("New Thread", NewThread),
                    MenuItem::action("New Project…", NewProject),
                ],
            },
            Menu {
                name: "Edit".into(),
                disabled: false,
                items: vec![
                    MenuItem::os_action("Undo", gpui_component::input::Undo, OsAction::Undo),
                    MenuItem::os_action("Redo", gpui_component::input::Redo, OsAction::Redo),
                    MenuItem::separator(),
                    MenuItem::os_action("Cut", gpui_component::input::Cut, OsAction::Cut),
                    MenuItem::os_action("Copy", gpui_component::input::Copy, OsAction::Copy),
                    MenuItem::os_action("Paste", gpui_component::input::Paste, OsAction::Paste),
                    MenuItem::os_action(
                        "Select All",
                        gpui_component::input::SelectAll,
                        OsAction::SelectAll,
                    ),
                ],
            },
            Menu {
                name: "View".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("Command Palette…", CommandPalette),
                    MenuItem::action("Find in Transcript…", FindInTranscript),
                    MenuItem::separator(),
                    MenuItem::action("Show or Hide Sidebar", ToggleSidebar),
                    MenuItem::action("Show or Hide Changes & Plan", ToggleChanges),
                    MenuItem::separator(),
                    MenuItem::action("Next Thread", NextThread),
                    MenuItem::action("Previous Thread", PreviousThread),
                ],
            },
            Menu {
                name: "Window".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("Minimize", MinimizeWindow),
                    MenuItem::action("Zoom", ZoomWindow),
                    MenuItem::separator(),
                    MenuItem::action("Enter Full Screen", ToggleFullScreen),
                    MenuItem::separator(),
                    MenuItem::action("Close Window", CloseWindow),
                ],
            },
            Menu {
                name: "Help".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("Keyboard Shortcuts", KeyboardShortcuts),
                    MenuItem::action("OX Documentation", Documentation),
                ],
            },
        ]);
    }
}

/// Pure decision helper for whether Linux client-side window control buttons should render.
///
/// Tiling compositors (Hyprland/Omarchy, Sway) tile all four edges without setting `maximized`,
/// so omitting min/max/close buttons keeps tiled windows pure and edge-to-edge while floating,
/// half-snapped, and maximized windows on GNOME/KDE/etc. get native integrated controls.
fn should_show_linux_controls(decorations: Decorations, maximized: bool, fullscreen: bool) -> bool {
    if fullscreen {
        return false;
    }
    match decorations {
        Decorations::Server => false,
        Decorations::Client { tiling } => {
            let fully_tiled = tiling.top && tiling.bottom && tiling.left && tiling.right;
            !(fully_tiled && !maximized)
        }
    }
}

/// Whether this window should draw Linux client-side window control buttons.
pub fn show_linux_controls(window: &Window) -> bool {
    cfg!(target_os = "linux")
        && should_show_linux_controls(
            window.window_decorations(),
            window.is_maximized(),
            window.is_fullscreen(),
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlSide {
    Left,
    Right,
}

fn button_layout_for_side(
    side: ControlSide,
    layout: WindowButtonLayout,
    controls: WindowControls,
) -> Vec<WindowButton> {
    let slots = match side {
        ControlSide::Left => layout.left,
        ControlSide::Right => layout.right,
    };
    slots
        .into_iter()
        .flatten()
        .filter(|button| match button {
            WindowButton::Minimize => controls.minimize,
            WindowButton::Maximize => controls.maximize,
            WindowButton::Close => true,
        })
        .collect()
}

fn linux_layout(cx: &App) -> WindowButtonLayout {
    #[cfg(target_os = "linux")]
    let fallback = WindowButtonLayout::linux_default();
    #[cfg(not(target_os = "linux"))]
    let fallback = WindowButtonLayout {
        left: [None; gpui::MAX_BUTTONS_PER_SIDE],
        right: [
            Some(WindowButton::Minimize),
            Some(WindowButton::Maximize),
            Some(WindowButton::Close),
        ],
    };
    cx.button_layout().unwrap_or(fallback)
}

/// Leading chrome slot (macOS traffic-light spacer or Linux left-side window buttons).
pub fn leading_controls(p: Palette, window: &Window, cx: &App) -> Option<AnyElement> {
    if cfg!(target_os = "macos") && !window.is_fullscreen() {
        return Some(
            div()
                .w(px(MACOS_TRAFFIC_LIGHT_INSET))
                .h_full()
                .flex_shrink_0()
                .into_any_element(),
        );
    }
    linux_controls(p, ControlSide::Left, window, cx)
}

/// Trailing chrome slot (Linux right-side window buttons when active on Linux CSD).
pub fn trailing_controls(p: Palette, window: &Window, cx: &App) -> Option<AnyElement> {
    linux_controls(p, ControlSide::Right, window, cx)
}

fn linux_controls(p: Palette, side: ControlSide, window: &Window, cx: &App) -> Option<AnyElement> {
    if !show_linux_controls(window) {
        return None;
    }
    let buttons = button_layout_for_side(side, linux_layout(cx), window.window_controls());
    if buttons.is_empty() {
        return None;
    }
    let active = window.is_window_active();
    let maximized = window.is_maximized();
    let icon_color = if active { p.muted } else { p.quiet() };
    let close_fg = if p.light { 0xffffff } else { 0x12131f };
    Some(
        div()
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .gap(px(2.))
            .children(buttons.into_iter().map(move |button| {
                let (id, icon, area) = match button {
                    WindowButton::Minimize => (
                        "window-control-minimize",
                        IconName::WindowMinimize,
                        WindowControlArea::Min,
                    ),
                    WindowButton::Maximize => (
                        "window-control-maximize",
                        if maximized {
                            IconName::WindowRestore
                        } else {
                            IconName::WindowMaximize
                        },
                        WindowControlArea::Max,
                    ),
                    WindowButton::Close => (
                        "window-control-close",
                        IconName::WindowClose,
                        WindowControlArea::Close,
                    ),
                };
                let is_close = button == WindowButton::Close;
                let hover_bg = if is_close { p.error } else { p.hover };
                let hover_fg = if is_close { close_fg } else { p.fg };
                let active_bg = if is_close {
                    mix(p.error, p.bg, 18)
                } else {
                    p.raised
                };
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(crate::kit::CONTROL_RADIUS))
                    .text_color(rgb(icon_color))
                    .window_control_area(area)
                    .hover(move |style| style.bg(rgb(hover_bg)).text_color(rgb(hover_fg)))
                    .active(move |style| style.bg(rgb(active_bg)).text_color(rgb(hover_fg)))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        match button {
                            WindowButton::Minimize => window.minimize_window(),
                            WindowButton::Maximize => window.zoom_window(),
                            WindowButton::Close => window.remove_window(),
                        }
                    })
                    .child(Icon::new(icon).small())
            }))
            .into_any_element(),
    )
}

struct DragState {
    should_move: bool,
}

impl Render for DragState {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Interactive titlebar drag strip: supports dragging empty space to move the window,
/// double-clicking to zoom/minimize per OS convention, and right-clicking on Linux CSD
/// to open the native compositor window menu. Interactive children that call
/// `window.prevent_default()` keep their own clicks without starting a window drag.
pub fn drag_strip(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let state = window.use_state(cx, |_, _| DragState { should_move: false });
    let is_linux_csd = cfg!(target_os = "linux")
        && matches!(window.window_decorations(), Decorations::Client { .. });
    let has_window_menu = is_linux_csd && window.window_controls().window_menu;

    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .window_control_area(WindowControlArea::Drag)
        .on_double_click(|_, window, _| {
            if !window.default_prevented() {
                if cfg!(target_os = "macos") {
                    window.titlebar_double_click();
                } else {
                    window.zoom_window();
                }
            }
        })
        .on_mouse_down_out(window.listener_for(&state, |state, _, _, _| {
            state.should_move = false;
        }))
        .on_mouse_down(
            MouseButton::Left,
            window.listener_for(&state, |state, _, window, cx| {
                state.should_move = !window.default_prevented();
                gpui_component::GlobalState::suppress_text_selection(cx);
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            window.listener_for(&state, |state, _, _, _| {
                state.should_move = false;
            }),
        )
        .on_mouse_move(
            window.listener_for(&state, |state, event: &MouseMoveEvent, window, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    state.should_move = false;
                    return;
                }
                if state.should_move {
                    state.should_move = false;
                    cx.stop_active_drag(window);
                    window.start_window_move();
                }
            }),
        )
        .when(has_window_menu, |bar| {
            bar.on_mouse_down(MouseButton::Right, |event, window, _| {
                if !window.default_prevented() {
                    window.show_window_menu(event.position);
                }
            })
        })
}

/// Crisp, unified 40 px native titlebar for secondary windows (terminals, remote pickers)
/// and fallback states.
pub fn secondary_titlebar(
    p: Palette,
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let radii = gpui_component::window_corner_radii(window, cx);
    let active = window.is_window_active();
    let title: SharedString = title.into();
    let leading = leading_controls(p, window, cx);
    let right = trailing_controls(p, window, cx);
    let border = mix(p.nav, p.line, 60);

    drag_strip(id, window, cx)
        .flex_shrink_0()
        .h(px(TITLEBAR_HEIGHT))
        .w_full()
        .bg(rgb(p.nav))
        .border_b_1()
        .border_color(rgb(border))
        .rounded_tl(radii.top_left)
        .rounded_tr(radii.top_right)
        .px(px(crate::kit::SPACE_M))
        .gap(px(crate::kit::SPACE_S))
        .children(leading)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(p.text(Step::Ui))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if active { p.fg } else { p.muted }))
                .child(title),
        )
        .children(trailing)
        .children(right)
}

/// Subtle vertical divider placed before Linux right-side window buttons when tools sit beside them.
pub fn control_separator(p: Palette) -> Div {
    div()
        .flex_shrink_0()
        .mx(px(crate::kit::SPACE_XS))
        .w(px(1.))
        .h(px(16.))
        .bg(rgb(mix(p.bg, p.line, 65)))
}

#[cfg(test)]
mod tests {
    use super::{ControlSide, button_layout_for_side, should_show_linux_controls};
    use gpui::{Decorations, Tiling, WindowButton, WindowButtonLayout, WindowControls};

    #[test]
    fn linux_controls_follow_decorations_tiling_and_fullscreen() {
        let floating = Decorations::Client {
            tiling: Tiling::default(),
        };
        let half_snapped = Decorations::Client {
            tiling: Tiling {
                top: true,
                bottom: true,
                left: true,
                right: false,
            },
        };
        let fully_tiled = Decorations::Client {
            tiling: Tiling::tiled(),
        };

        assert!(should_show_linux_controls(floating, false, false));
        assert!(should_show_linux_controls(half_snapped, false, false));
        assert!(should_show_linux_controls(fully_tiled, true, false));
        assert!(!should_show_linux_controls(fully_tiled, false, false));
        assert!(!should_show_linux_controls(floating, false, true));
        assert!(!should_show_linux_controls(
            Decorations::Server,
            false,
            false
        ));
    }

    #[test]
    fn button_layout_respects_compositor_capabilities_and_side() {
        let layout = WindowButtonLayout {
            left: [Some(WindowButton::Close), None, None],
            right: [
                Some(WindowButton::Minimize),
                Some(WindowButton::Maximize),
                None,
            ],
        };
        let restricted = WindowControls {
            fullscreen: true,
            maximize: true,
            minimize: false,
            window_menu: false,
        };
        assert_eq!(
            button_layout_for_side(ControlSide::Left, layout, restricted),
            vec![WindowButton::Close]
        );
        assert_eq!(
            button_layout_for_side(ControlSide::Right, layout, restricted),
            vec![WindowButton::Maximize]
        );
    }
}
