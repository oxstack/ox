//! One background check per application. The CLI owns package verification and activation.
use crate::{appearance::Palette, kit, platform, version::VERSION};
use gpui::{prelude::*, *};
use ox_host_service::managed_install::package_store;
use platform::versions::{self, Candidate};
use std::{path::PathBuf, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq)]
enum WaitDetail {
    Idle,
    Busy(String),
    Retrying(String),
}

#[derive(Debug, Default, PartialEq)]
enum State {
    #[default]
    Idle,
    Checking,
    Current,
    Ready(Candidate),
    WaitingForIdle(Candidate, WaitDetail),
    IdleCheckFailed(Candidate, String),
    Applying {
        version: String,
        idle: bool,
    },
    Failed(String),
    RestartFailed(Candidate, String),
}

#[derive(Default)]
pub struct Updates {
    store: Option<PathBuf>,
    finder_bundle: Option<PathBuf>,
    local_host_version: Option<String>,
    state: State,
    dismissed: Option<String>,
    manual: bool,
    /// Version the user declined to restart to automatically (Later or Cancel).
    deferred: Option<String>,
    idle_wait: Option<Task<()>>,
    relaunch_hold: Option<std::process::ChildStdin>,
}
impl Global for Updates {}

impl Updates {
    /// Later and Cancel decline a release, so the deferral is keyed by version. The
    /// digest is not stable: once the host activates the staged package itself, the
    /// next check reports the same version with the digest "current". A newer release
    /// has a different version and may restart automatically again.
    fn defer(&mut self, candidate: &Candidate) {
        self.deferred = Some(candidate.version.clone());
    }

    fn is_deferred(&self, candidate: &Candidate) -> bool {
        self.deferred.as_deref() == Some(candidate.version.as_str())
    }

    /// Returns the state the check replaces. A periodic check keeps `manual` while a
    /// package is held so a "Retry restart" error stays visible.
    fn begin_check(&mut self, manual: bool) -> State {
        if manual {
            self.dismissed = None;
            self.deferred = None;
        }
        if manual || !holds_package(&self.state) {
            self.manual = manual;
        }
        std::mem::replace(&mut self.state, State::Checking)
    }

    /// Returns whether the result may be scheduled for an automatic relaunch. Only a
    /// package the background check itself offered qualifies: it refuses a release that
    /// failed to start the host, which a manual check still offers. A held package the
    /// background check declined or rejected stays available for manual action.
    fn finish_check(
        &mut self,
        previous: State,
        manual: bool,
        result: Result<Option<Candidate>, String>,
    ) -> bool {
        let offered = matches!(result, Ok(Some(_)));
        self.state = after_check(previous, manual, result);
        !manual && offered
    }
}

fn holds_package(state: &State) -> bool {
    matches!(
        state,
        State::Ready(_) | State::RestartFailed(..) | State::IdleCheckFailed(..)
    )
}

/// A periodic check never retracts a downloaded or installed package that nothing
/// has installed and relaunched yet. "No candidate" from a background check can mean
/// it declined to look (Manual mode, a recent check), not that Desktop is current.
fn after_check(previous: State, manual: bool, result: Result<Option<Candidate>, String>) -> State {
    let held = (!manual && holds_package(&previous)).then_some(previous);
    match (result, held) {
        (Ok(Some(c)), Some(State::RestartFailed(old, e))) if old.version == c.version => {
            State::RestartFailed(c, e)
        }
        (Ok(Some(c)), _) => State::Ready(c),
        (Ok(None) | Err(_), Some(held)) => held,
        (Ok(None), None) => State::Current,
        (Err(e), None) => State::Failed(e),
    }
}

pub fn start(smoke: bool, cx: &mut App) {
    let executable = std::env::current_exe().ok();
    let store = executable.as_deref().and_then(package_store);
    let automatic = !smoke && std::env::var_os("OX_NO_BACKGROUND_UPDATE").is_none();
    let managed = store.is_some();
    cx.set_global(Updates {
        store,
        ..Default::default()
    });
    if managed && automatic {
        poll(cx);
    }
    #[cfg(target_os = "macos")]
    if !managed
        && !smoke
        && executable
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| {
                ox_host_service::managed_install::containing_bundle(&p, "ox-desktop").is_some()
            })
    {
        cx.spawn(async move |cx| {
            let Some(install) = cx
                .background_spawn(async { versions::finder_install() })
                .await
            else {
                return;
            };
            cx.update(|cx| {
                let updates = cx.global_mut::<Updates>();
                updates.store = Some(install.store);
                updates.finder_bundle = Some(install.bundle);
                if automatic {
                    poll(cx);
                }
            });
        })
        .detach();
    }
}

fn poll(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(5)).await;
        loop {
            cx.update(|cx| check(false, cx));
            cx.background_executor()
                .timer(Duration::from_secs(1800))
                .await;
        }
    })
    .detach();
}

pub fn supported(cx: &App) -> bool {
    cx.try_global::<Updates>()
        .is_some_and(|u| u.store.is_some())
}

pub fn finder_install(cx: &App) -> bool {
    cx.try_global::<Updates>()
        .is_some_and(|u| u.finder_bundle.is_some())
}

fn background_enabled(cx: &App) -> bool {
    cx.global::<crate::preferences::behavior::Active>()
        .background_updates
}

fn automatic_install_mode_on_disk(store: &std::path::Path) -> bool {
    use ox_host_web::host_updates::preferences;
    preferences::read(store)
        .ok()
        .map(|p| preferences::mode(p.as_ref()))
        == Some(ox_host_web::host_updates::Mode::Automatic)
}

async fn automatic_install_enabled_async(cx: &mut AsyncApp) -> bool {
    let store = cx.update(|cx| {
        if !background_enabled(cx) {
            return Err(false);
        }
        if finder_install(cx) {
            return Err(true);
        }
        Ok(cx.try_global::<Updates>().and_then(|u| u.store.clone()))
    });
    match store {
        Err(enabled) => enabled,
        Ok(None) => false,
        Ok(Some(store)) => {
            cx.background_spawn(async move { automatic_install_mode_on_disk(&store) })
                .await
        }
    }
}

/// Called when the local session host reports its version on connect/reconnect.
/// If the host updated in the background, detect the already-switched release
/// immediately instead of waiting for the next 30-minute poll.
pub fn observe_local_host_version(version: &str, cx: &mut App) {
    if cx.try_global::<Updates>().is_none() {
        return;
    }
    let u = cx.global_mut::<Updates>();
    let changed = u.local_host_version.as_deref() != Some(version);
    u.local_host_version = Some(version.to_owned());
    if changed && version != VERSION && u.store.is_some() {
        check(false, cx);
    }
}

pub fn can_act(cx: &App) -> bool {
    cx.try_global::<Updates>().is_some_and(|u| {
        matches!(
            u.state,
            State::Ready(_)
                | State::WaitingForIdle(..)
                | State::IdleCheckFailed(..)
                | State::RestartFailed(..)
        )
    })
}

fn restart_desktop(store: &std::path::Path, candidate: Candidate, automatic: bool, cx: &mut App) {
    if let Err(e) = crate::views::workbench::drafts::save_all(cx) {
        cx.global_mut::<Updates>().state = State::RestartFailed(
            candidate,
            format!("Could not save the draft before restarting: {e}"),
        );
        return;
    }
    #[cfg(target_os = "macos")]
    let path = cx
        .global::<Updates>()
        .finder_bundle
        .clone()
        .unwrap_or_else(|| store.join("current/OX Desktop.app"));
    #[cfg(not(target_os = "macos"))]
    let path = ox_host_service::managed_install::active_binary(store, "ox-desktop");
    if automatic && cx.active_window().is_none() {
        match versions::restart_in_background(&path, cx.global::<crate::app::ClientOnly>().0) {
            Ok(hold) => {
                cx.global_mut::<Updates>().relaunch_hold = Some(hold);
                cx.quit();
            }
            Err(e) => {
                cx.global_mut::<Updates>().state =
                    State::RestartFailed(candidate, format!("Could not relaunch Desktop: {e}"))
            }
        }
        return;
    }
    cx.set_restart_path(path);
    cx.restart();
}

fn check(manual: bool, cx: &mut App) {
    if !manual && !background_enabled(cx) {
        return;
    }
    let u = cx.global_mut::<Updates>();
    if matches!(
        u.state,
        State::Checking | State::WaitingForIdle(..) | State::Applying { .. }
    ) {
        return;
    }
    let previous = u.begin_check(manual);
    cx.spawn(async move |cx| {
        let result = cx
            .background_spawn(async move { versions::stage(!manual) })
            .await;
        cx.update(|cx| {
            let automatic = cx
                .global_mut::<Updates>()
                .finish_check(previous, manual, result);
            if automatic {
                wait_for_idle(true, cx);
            }
        });
    })
    .detach();
}

pub fn can_schedule(cx: &App) -> bool {
    cx.try_global::<Updates>()
        .is_some_and(|u| matches!(u.state, State::Ready(_) | State::IdleCheckFailed(..)))
}

pub fn schedule_idle(cx: &mut App) {
    wait_for_idle(false, cx);
}

fn wait_for_idle(automatic: bool, cx: &mut App) {
    if automatic && !background_enabled(cx) {
        return;
    }
    let candidate = match &cx.global::<Updates>().state {
        State::Ready(c) | State::IdleCheckFailed(c, _) => c.clone(),
        _ => return,
    };
    let u = cx.global_mut::<Updates>();
    if automatic && u.is_deferred(&candidate) {
        return;
    }
    let Some(store) = u.store.clone() else { return };
    if automatic && !finder_install(cx) {
        // Confirm automatic mode off the UI thread before entering WaitingForIdle.
        let check_store = store.clone();
        cx.spawn(async move |cx| {
            let enabled = cx
                .background_spawn(async move { automatic_install_mode_on_disk(&check_store) })
                .await;
            if enabled {
                cx.update(|cx| start_wait_for_idle(true, candidate, store, cx));
            }
        })
        .detach();
        return;
    }
    start_wait_for_idle(automatic, candidate, store, cx);
}

fn start_wait_for_idle(
    automatic: bool,
    candidate: Candidate,
    store: std::path::PathBuf,
    cx: &mut App,
) {
    if automatic && !background_enabled(cx) {
        return;
    }
    let u = cx.global_mut::<Updates>();
    if !matches!(
        &u.state,
        State::Ready(c) | State::IdleCheckFailed(c, _) if *c == candidate
    ) {
        return;
    }
    if automatic && u.is_deferred(&candidate) {
        return;
    }
    u.state = State::WaitingForIdle(candidate.clone(), WaitDetail::Idle);
    u.dismissed = None;
    u.manual = true;
    let task = cx.spawn(async move |cx| {
        let interval = Duration::from_secs(2);
        let mut delay = interval;
        loop {
            cx.background_executor().timer(delay).await;
            if automatic && !automatic_install_enabled_async(cx).await {
                cx.update(cancel_idle);
                break;
            }
            if let Some(reason) =
                cx.update(|cx| crate::views::workbench::drafts::block_reason(cx, automatic))
            {
                let detail = WaitDetail::Busy(reason.into());
                cx.update(|cx| {
                    let u = cx.global_mut::<Updates>();
                    if matches!(&u.state, State::WaitingForIdle(_, prev) if *prev != detail) {
                        u.state = State::WaitingForIdle(candidate.clone(), detail);
                    }
                });
                delay = interval;
                continue;
            }
            // If the package is already switched and the local host is already on
            // this version, relaunching Desktop does not restart ox-host or disrupt
            // any running agents.
            let host_already_updated = cx.update(|cx| {
                candidate.digest == "current"
                    && cx.global::<Updates>().local_host_version.as_deref()
                        == Some(candidate.version.as_str())
            });
            if host_already_updated {
                if automatic && !automatic_install_enabled_async(cx).await {
                    cx.update(cancel_idle);
                } else {
                    cx.update(|cx| restart_desktop(&store, candidate, automatic, cx));
                }
                break;
            }
            let path = store.clone();
            match cx
                .background_spawn(async move { platform::reserve_idle_update(&path) })
                .await
            {
                Ok(platform::IdleProbe::Busy(reason)) => {
                    let detail = match reason {
                        Some(detail) => WaitDetail::Busy(detail),
                        None => WaitDetail::Idle,
                    };
                    cx.update(|cx| {
                        let u = cx.global_mut::<Updates>();
                        if matches!(&u.state, State::WaitingForIdle(_, prev) if *prev != detail) {
                            u.state = State::WaitingForIdle(candidate.clone(), detail);
                        }
                    });
                    delay = interval;
                    continue;
                }
                Ok(platform::IdleProbe::Reserved(reservation)) => {
                    if automatic && !automatic_install_enabled_async(cx).await {
                        drop(reservation);
                        cx.update(cancel_idle);
                    } else {
                        cx.update(|cx| apply(candidate, Some(reservation), automatic, cx));
                    }
                }
                Err(e)
                    if !matches!(
                        e.kind(),
                        std::io::ErrorKind::Unsupported
                            | std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::InvalidData
                    ) =>
                {
                    cx.update(|cx| {
                        cx.global_mut::<Updates>().state = State::WaitingForIdle(
                            candidate.clone(),
                            WaitDetail::Retrying(e.to_string()),
                        )
                    });
                    delay = (delay * 2).min(Duration::from_secs(15));
                    continue;
                }
                Err(e) => cx.update(|cx| {
                    cx.global_mut::<Updates>().state =
                        State::IdleCheckFailed(candidate, e.to_string());
                }),
            }
            break;
        }
    });
    cx.global_mut::<Updates>().idle_wait = Some(task);
}

fn defer_idle(cx: &mut App) {
    let u = cx.global_mut::<Updates>();
    if let State::WaitingForIdle(c, _) = &u.state {
        let c = c.clone();
        u.defer(&c);
    }
    cancel_idle(cx);
}

fn cancel_idle(cx: &mut App) {
    let u = cx.global_mut::<Updates>();
    if let State::WaitingForIdle(c, _) = &u.state {
        u.state = State::Ready(c.clone());
        u.idle_wait = None;
    }
}

fn apply(
    candidate: Candidate,
    reservation: Option<platform::IdleReservation>,
    automatic: bool,
    cx: &mut App,
) {
    let u = cx.global_mut::<Updates>();
    if !matches!(
        u.state,
        State::Ready(_)
            | State::RestartFailed(_, _)
            | State::WaitingForIdle(..)
            | State::IdleCheckFailed(..)
    ) {
        return;
    }
    let Some(store) = u.store.clone() else { return };
    u.idle_wait = None;
    let host_already_updated = candidate.digest == "current"
        && u.local_host_version.as_deref() == Some(candidate.version.as_str());
    if host_already_updated {
        restart_desktop(&store, candidate, automatic, cx);
        return;
    }
    let finder = u.finder_bundle.is_some();
    u.state = State::Applying {
        version: candidate.version.clone(),
        idle: reservation.is_some(),
    };
    u.manual = true;
    cx.spawn(async move |cx| {
        let request = candidate.clone();
        let (result, finder_swapped) = cx
            .background_spawn(async move {
                let result = match reservation {
                    Some(socket) => versions::apply_if_idle(&request, socket),
                    None => versions::apply(&request).map(|_| true),
                };
                let swapped = result.is_err()
                    && finder
                    && versions::companion().is_ok_and(|v| v == request.version);
                (result, swapped)
            })
            .await;
        cx.update(|cx| match result {
            Ok(false) => {
                cx.global_mut::<Updates>().state = State::Ready(candidate);
                wait_for_idle(automatic, cx);
            }
            Ok(true) if finder_install(cx) && candidate.version == VERSION => {
                cx.global_mut::<Updates>().state = State::Current;
            }
            Ok(true)
                if automatic
                    && crate::views::workbench::drafts::block_reason(cx, true).is_some() =>
            {
                // Input may have arrived during activation. Resume the idle wait
                // for the installed package as soon as this callback returns.
                cx.global_mut::<Updates>().state = State::Ready(Candidate {
                    digest: "current".into(),
                    ..candidate
                });
                wait_for_idle(true, cx);
            }
            Ok(true) => {
                restart_desktop(&store, candidate, automatic, cx);
            }
            Err(e) => {
                let active = store.join("current").canonicalize().ok();
                let installed = finder_swapped
                    || candidate.digest == "current"
                    || active
                        .is_some_and(|p| p == store.join(format!("release-{}", candidate.digest)));
                cx.global_mut::<Updates>().state = if installed {
                    State::RestartFailed(candidate, e)
                } else {
                    State::Failed(e)
                };
            }
        });
    })
    .detach();
}

pub fn action_label(cx: &App) -> (&'static str, bool) {
    match &cx.global::<Updates>().state {
        State::Checking => ("Checking…", false),
        State::WaitingForIdle(..) => ("Cancel scheduled restart", true),
        State::Applying { .. } => ("Restarting…", false),
        State::Ready(_) | State::IdleCheckFailed(..) => ("Restart to update", true),
        State::RestartFailed(_, _) => ("Retry restart", true),
        State::Failed(_) => ("Retry check", true),
        _ => ("Check for updates", true),
    }
}

pub fn perform_action(cx: &mut App) {
    match &cx.global::<Updates>().state {
        State::Ready(c) | State::RestartFailed(c, _) | State::IdleCheckFailed(c, _) => {
            apply(c.clone(), None, false, cx)
        }
        State::WaitingForIdle(..) => defer_idle(cx),
        _ => check(true, cx),
    }
}

/// Look for a release now, unless one is already found or being installed.
pub fn check_now(cx: &mut App) {
    if matches!(
        cx.try_global::<Updates>().map(|u| &u.state),
        Some(State::Idle | State::Current | State::Failed(_))
    ) {
        check(true, cx);
    }
}

pub fn about(cx: &App) -> String {
    match &cx.global::<Updates>().state {
        State::Idle => String::new(),
        State::Checking => "Waiting for any earlier update, then checking for a release…".into(),
        State::Current => format!("No newer release is available for OX {VERSION}."),
        State::Ready(c) if c.digest == "current" => format!(
            "OX {} is installed. Reopen this window on the new version.",
            c.version
        ),
        State::Ready(c) => format!(
            "OX {} is downloaded and verified. Restart when you’re ready.",
            c.version
        ),
        State::WaitingForIdle(_, WaitDetail::Retrying(error)) => {
            format!("Restart is still scheduled. OX will retry the idle check. {error}")
        }
        State::WaitingForIdle(c, WaitDetail::Busy(detail)) => format!(
            "Waiting to restart OX to update to {} ({detail}).",
            c.version
        ),
        State::WaitingForIdle(c, WaitDetail::Idle) => format!(
            "OX will restart to update to {} when this host is idle.",
            c.version
        ),
        State::IdleCheckFailed(_, e) => e.clone(),
        State::Applying {
            version,
            idle: true,
        } => format!("Agents are idle. Restarting OX to update to {version}…"),
        State::Applying {
            version,
            idle: false,
        } => format!(
            "Updating to OX {version}. Any earlier update finishes first. Active turns have up to 10 minutes to finish before OX reopens."
        ),
        State::RestartFailed(_, e) | State::Failed(e) => e.clone(),
    }
}

pub fn banner(p: Palette, cx: &App) -> Option<AnyElement> {
    let u = cx.try_global::<Updates>()?;
    let bar = kit::row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .px_3()
        .py_1()
        .bg(rgb(p.panel))
        .text_color(rgb(p.fg));
    Some(
        match &u.state {
            State::Ready(c) | State::IdleCheckFailed(c, _) if u.dismissed.as_deref() != Some(&c.digest) => {
                let c = c.clone();
                let deferred = c.clone();
                let message = if let State::IdleCheckFailed(_, e) = &u.state {
                    e.clone()
                } else if c.digest == "current" {
                    format!("OX {} is installed. Restart to use it in this window.", c.version)
                } else {
                    format!("OX {} is ready. Restart Desktop and the session host to update. Active turns have up to 10 minutes to finish.", c.version)
                };
                bar.child(message)
                .child(kit::button(
                    p,
                    "ox-update-restart",
                    "Restart to update",
                    true,
                    true,
                    move |_, _, cx| apply(c.clone(), None, false, cx),
                ))
                .child(kit::button(p, "ox-update-when-idle", "Restart when idle", false, true, |_, _, cx| schedule_idle(cx)))
                .child(kit::button(
                    p,
                    "ox-update-later",
                    "Later",
                    false,
                    true,
                    move |_, _, cx| {
                        let u = cx.global_mut::<Updates>();
                        u.dismissed = Some(deferred.digest.clone());
                        u.defer(&deferred);
                    },
                ))
            }
            State::WaitingForIdle(c, _) => {
                let c = c.clone();
                bar.child(about(cx))
                    .child(kit::button(
                        p,
                        "ox-update-restart-now",
                        "Restart now",
                        true,
                        true,
                        move |_, _, cx| apply(c.clone(), None, false, cx),
                    ))
                    .child(kit::button(
                        p,
                        "ox-update-cancel-idle",
                        "Cancel scheduled restart",
                        false,
                        true,
                        |_, _, cx| defer_idle(cx),
                    ))
            }
            State::Applying { .. } => bar.child(about(cx)),
            State::Failed(e) | State::RestartFailed(_, e) if u.manual => bar
                .child(e.clone())
                .child(kit::button(
                    p,
                    "ox-update-retry",
                    action_label(cx).0,
                    false,
                    true,
                    |_, _, cx| perform_action(cx),
                ))
                .child(kit::button(
                    p,
                    "ox-update-dismiss",
                    "Dismiss",
                    false,
                    true,
                    |_, _, cx| cx.global_mut::<Updates>().manual = false,
                )),
            _ => return None,
        }
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::{Candidate, State, Updates};

    fn package(version: &str, digest: &str) -> Candidate {
        Candidate {
            version: version.into(),
            digest: digest.into(),
        }
    }

    fn periodic(state: State, manual: bool, result: Result<Option<Candidate>, String>) -> Updates {
        let mut u = Updates {
            state,
            manual,
            ..Default::default()
        };
        let previous = u.begin_check(false);
        u.finish_check(previous, false, result);
        u
    }

    #[test]
    fn rejected_background_check_keeps_the_package_without_scheduling_it() {
        // A manual check offered a release that failed to start the host before. The
        // background check refuses it, so it must not restart automatically.
        let staged = package("1.2.0", "abc");
        let mut u = Updates {
            state: State::Ready(staged.clone()),
            ..Default::default()
        };
        let previous = u.begin_check(false);
        let schedule = u.finish_check(
            previous,
            false,
            Err("OX 1.2.0 failed to start previously.".into()),
        );
        assert!(!schedule);
        assert_eq!(u.state, State::Ready(staged.clone()));

        let previous = u.begin_check(false);
        assert!(!u.finish_check(previous, false, Ok(None)));
        assert_eq!(u.state, State::Ready(staged.clone()));

        let previous = u.begin_check(false);
        assert!(u.finish_check(previous, false, Ok(Some(staged.clone()))));
        let previous = u.begin_check(true);
        assert!(!u.finish_check(previous, true, Ok(Some(staged))));
    }

    #[test]
    fn periodic_check_keeps_a_downloaded_package_it_did_not_replace() {
        let staged = package("1.2.0", "abc");
        // Manual update mode: the background check declines and reports no candidate.
        let u = periodic(State::Ready(staged.clone()), true, Ok(None));
        assert_eq!(u.state, State::Ready(staged.clone()));
        let u = periodic(State::Ready(staged.clone()), true, Err("offline".into()));
        assert_eq!(u.state, State::Ready(staged.clone()));
        let failed = State::IdleCheckFailed(staged.clone(), "probe".into());
        let u = periodic(failed, true, Ok(None));
        assert_eq!(
            u.state,
            State::IdleCheckFailed(staged.clone(), "probe".into())
        );

        let newer = package("1.3.0", "def");
        let u = periodic(State::Ready(staged), true, Ok(Some(newer.clone())));
        assert_eq!(u.state, State::Ready(newer));
    }

    #[test]
    fn periodic_check_keeps_the_retry_restart_error() {
        let installed = package("1.2.0", "current");
        let failed = || State::RestartFailed(installed.clone(), "relaunch".into());
        for result in [Ok(None), Err("offline".into()), Ok(Some(installed.clone()))] {
            let u = periodic(failed(), true, result);
            assert_eq!(u.state, failed());
            assert!(u.manual, "the Retry restart banner stays visible");
        }
    }

    #[test]
    fn manual_check_reports_what_it_found() {
        let mut u = Updates {
            state: State::Ready(package("1.2.0", "abc")),
            ..Default::default()
        };
        let previous = u.begin_check(true);
        u.finish_check(previous, true, Ok(None));
        assert_eq!(u.state, State::Current);
    }

    #[test]
    fn deferral_survives_the_host_installing_the_same_package() {
        let mut u = Updates::default();
        u.defer(&package("1.2.0", "abc"));
        assert!(u.is_deferred(&package("1.2.0", "current")));
        assert!(!u.is_deferred(&package("1.3.0", "def")));
        let previous = u.begin_check(true);
        u.finish_check(previous, true, Ok(None));
        assert!(!u.is_deferred(&package("1.2.0", "current")));
    }
}
