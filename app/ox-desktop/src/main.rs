mod activity;
mod app;
mod appearance;
mod chrome;
mod defined;
#[cfg(all(test, target_os = "linux"))]
#[path = "../../../tests/common/executable.rs"]
mod executable;
mod keymap;
mod kit;
mod platform;
mod preferences;
#[path = "../../common/protocol_update.rs"]
mod protocol_update;
#[path = "../../common/protocol_update_task.rs"]
mod protocol_update_task;
mod session_forest;
mod settings;
mod sidebar_state;
mod sky;
mod terminal;
mod updates;
#[path = "../../../src/version.rs"]
mod version;
mod views;
mod workspace_state;

use gpui::*;
use gpui_component::Root;
use kit::{col, row, small};
use std::path::PathBuf;
use workspace_state::LastWorkspace;

fn main() {
    // Consume the launcher hint before GPUI or any worker threads start. Shells
    // and tools started by Desktop should launch their own UI normally.
    let background = std::env::var_os("OX_DESKTOP_RELAUNCH_BACKGROUND").is_some();
    if background {
        unsafe { std::env::remove_var("OX_DESKTOP_RELAUNCH_BACKGROUND") };
    }
    run(std::env::args_os().skip(1), background);
}

fn run(args: impl Iterator<Item = std::ffi::OsString>, background: bool) {
    platform::restore_probe::init();
    platform::init_companion();
    let _package = ox_host_service::managed_install::hold_generation();
    ox_host_service::configure_allocator();
    app::install_panic_hook();
    // Keep this desktop's iroh endpoint key with its device keys, so a relay
    // that admits only known keys keeps knowing it.
    ox_host_web::iroh_link::set_key_source(|| {
        use std::os::unix::fs::DirBuilderExt as _;
        let dir = ox_desk_core::desktop_behavior::directory()
            .ok_or_else(|| std::io::Error::other("Desktop state directory unavailable"))?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        ox_host_web::iroh_link::load_or_create_key(&dir.join("iroh-endpoint-key.json"))
    });
    // Where its hosts were last reached, so the next start dials them there.
    if let Some(dir) = ox_desk_core::desktop_behavior::directory() {
        ox_host_web::iroh_link::set_address_cache(dir.join("iroh-addresses.json"));
    }
    let started = std::time::Instant::now();
    let mut args = args.peekable();
    let mut client_only = false;
    let mut smoke = false;
    let mut stats = false;
    while let Some(arg) = args.peek() {
        if arg == "--desk-smoke" || arg == "--desk-exit-after-first-frame" {
            smoke = true;
        } else if arg == "--client-only" {
            client_only = true;
        } else if arg == "--desk-stats" {
            stats = true;
        } else if arg == "--version" || arg == "-V" {
            println!("ox-desktop {}", version::VERSION);
            return;
        } else if arg == "--desk-next" {
            // Accepted for scripts written while the workbench was opt-in.
        } else {
            break;
        }
        args.next();
    }
    let explicit = args.next().map(PathBuf::from);
    let restore_host = explicit.is_none() && !smoke && !stats;
    let project = match if client_only {
        Ok(PathBuf::new())
    } else {
        startup_project(explicit)
    } {
        Ok(project) => project,
        Err(message) => {
            eprintln!("ox-desktop: {message}");
            std::process::exit(2);
        }
    };
    let application = gpui_platform::application().with_assets(gpui_kit_assets::Assets);
    // The Dock icon was clicked while the main window is closed and another window keeps
    // OX running. With the main window open, macOS brings it forward by itself.
    application.on_reopen(move |cx| {
        if app::in_main_window(cx, |_, _, _| ()) {
            return;
        }
        let project = if client_only {
            Ok(PathBuf::new())
        } else {
            startup_project(None)
        };
        let opened = project.and_then(|project| {
            MainWindow {
                project,
                client_only,
                restore_host: true,
                started: None,
                stats: false,
                focus: true,
            }
            .open(cx)
            .map_err(|error| error.to_string())
        });
        if let Err(message) = opened {
            eprintln!("ox-desktop: {message}");
        }
    });
    application.run(move |cx| {
        #[cfg(target_os = "macos")]
        platform::set_application_icon();
        cx.set_app_identity("dev.ox.desktop", "OX Desktop");
        app::notifications::init(cx);
        app::overview::init(cx);
        app::ide::init(cx);
        gpui_component::init(cx);
        chrome::install_app_menus(cx);
        appearance::init(cx);
        sky::start(cx);
        cx.set_global(app::ClientOnly(client_only));
        cx.set_global(preferences::HostDirectory::new(
            platform::hosts::list().unwrap_or_default(),
        ));
        updates::start(smoke, cx);
        workspace_state::finish_writes(cx);
        let window = MainWindow {
            project,
            client_only,
            restore_host,
            started: smoke.then_some(started),
            stats,
            focus: !background,
        };
        // Let AppKit finish its launch notification before creating the first NSWindow.
        cx.spawn(async move |cx| -> gpui::Result<()> {
            cx.update(|cx| window.open(cx))?;
            if !background {
                cx.update(|cx| cx.activate(true));
            }
            Ok(())
        })
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, window| {
            platform::layout_probe::forget(window);
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
    });
}

/// The window with the workbench, as it opens at start and again from the Dock.
struct MainWindow {
    project: PathBuf,
    client_only: bool,
    restore_host: bool,
    /// When the process started, for the smoke run that measures the first frame.
    started: Option<std::time::Instant>,
    stats: bool,
    focus: bool,
}
impl MainWindow {
    fn open(self, cx: &mut App) -> gpui::Result<()> {
        let layouts = views::host::layout::SavedLayouts::load();
        let bounds = Bounds::centered(None, layouts.for_project(&self.project).window_size(), cx);
        cx.open_window(
            WindowOptions {
                focus: self.focus,
                ..chrome::window_options(
                    "OX Desktop",
                    bounds,
                    Some(size(px(360.), px(480.))),
                    Some("dev.ox.desktop"),
                )
            },
            |window, cx| {
                appearance::observe_window(window);
                chrome::observe_window(window);
                let view = (!self.client_only).then(|| {
                    cx.new(|cx| {
                        views::host::Host::new(
                            platform::HostLink::Local,
                            None,
                            self.project,
                            layouts,
                            self.started,
                            self.stats,
                            window,
                            cx,
                        )
                    })
                });
                let workspace =
                    cx.new(|cx| app::Workspace::new(view, self.restore_host, window, cx));
                cx.new(|cx| Root::new(workspace, window, cx))
            },
        )?;
        Ok(())
    }
}

fn startup_project(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return path
            .canonicalize()
            .map_err(|err| format!("Cannot open project {}: {err}", path.display()))
            .and_then(|project| {
                project
                    .is_dir()
                    .then_some(project)
                    .ok_or_else(|| format!("Project {} is not a directory", path.display()))
            });
    }
    let saved = LastWorkspace::load().project;
    [
        Some(saved),
        std::env::current_dir()
            .ok()
            .filter(|path| path.parent().is_some()),
        std::env::var_os("HOME").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    .find_map(|path| path.canonicalize().ok().filter(|p| p.is_dir()))
    .ok_or_else(|| "No project directory is available. Pass an existing directory.".into())
}

#[cfg(test)]
mod startup_tests {
    use super::startup_project;

    #[test]
    fn explicit_project_must_be_an_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            startup_project(Some(dir.path().join("."))).unwrap(),
            dir.path().canonicalize().unwrap()
        );
        let missing = dir.path().join("missing");
        assert!(
            startup_project(Some(missing.clone()))
                .unwrap_err()
                .contains(&missing.display().to_string())
        );
        let file = dir.path().join("regular-file");
        std::fs::write(&file, "").unwrap();
        assert!(
            startup_project(Some(file))
                .unwrap_err()
                .contains("directory")
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
#[::core::prelude::v1::test]
#[ignore = "run by keyboard_window.py --fleet-harness with two disposable hosts"]
fn paired_fleet_window() {
    let root = PathBuf::from(std::env::var_os("OX_TEST_NATIVE_DIR").unwrap());
    ox_host_web::client::enable_fixture_transport();
    let mut args = vec!["--desk-stats".into()];
    if std::env::var_os("OX_TEST_CLIENT_ONLY").is_some() {
        args.push("--client-only".into());
    } else if std::env::var_os("OX_TEST_SAVED_PAIRING").is_none() {
        platform::hosts::pair_invitation(
            &std::env::var("OX_TEST_ORIGIN").unwrap(),
            &std::fs::read_to_string(root.join("code")).unwrap(),
            "Fleet window fixture",
        )
        .unwrap();
    }
    args.push(std::env::var_os("OX_TEST_PROJECT").unwrap());
    run(args.into_iter(), false);
}
