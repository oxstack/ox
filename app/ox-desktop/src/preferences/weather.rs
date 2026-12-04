use super::Preferences;
use gpui::{Context, prelude::*};
use ox_desk_core::desktop_behavior::Behavior;

/// The bound on the portal request that was already in place before this change.
#[cfg(target_os = "linux")]
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(35);

fn coordinates(lat: f64, lon: f64) -> Result<[i16; 2], String> {
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return Err("Enter latitude from −90 to 90 and longitude from −180 to 180.".into());
    }
    Ok([(lat * 100.).round() as i16, (lon * 100.).round() as i16])
}

#[cfg(target_os = "macos")]
fn locate() -> Result<[i16; 2], String> {
    unsafe extern "C" {
        fn ox_weather_location(lat: *mut f64, lon: *mut f64) -> i32;
    }
    let (mut lat, mut lon) = (0., 0.);
    if unsafe { ox_weather_location(&mut lat, &mut lon) } == 0 {
        return Err("Location unavailable. Check Location Services or enter coordinates.".into());
    }
    coordinates(lat, lon)
}

#[cfg(target_os = "linux")]
const GEOCLUE: &str = "org.freedesktop.GeoClue2";

/// Why the desktop location request failed, in the terms the settings screen can explain.
#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
enum LocateFailure {
    /// The computer-wide Location Services switch is off, so the portal refused before asking.
    Disabled,
    /// The portal asked and the user, or a policy, said no.
    Denied,
    /// No XDG desktop portal frontend implements Location.
    NoPortal,
    /// The portal is present but GeoClue, which it uses to find a position, is not.
    NoGeoClue,
    /// The portal answered but could not produce a position.
    Failed,
    /// The portal or GeoClue did not answer in time.
    NoAnswer,
    /// Anything else, with the portal's own detail.
    Other(String),
}

#[cfg(target_os = "linux")]
fn failure_message(failure: &LocateFailure, geoclue: Option<bool>) -> String {
    match failure {
        LocateFailure::Disabled if geoclue == Some(false) => concat!(
            "Location needs GeoClue and Location Services. Install the geoclue package, ",
            "run gsettings set org.gnome.system.location enabled true, then try again. ",
            "Or enter coordinates."
        )
        .into(),
        LocateFailure::Disabled => concat!(
            "Location Services are off. Run gsettings set org.gnome.system.location ",
            "enabled true, then try again. Or enter coordinates."
        )
        .into(),
        LocateFailure::Denied => {
            "Location access wasn't allowed. Enter coordinates instead.".into()
        }
        LocateFailure::NoPortal => {
            "No desktop location service. Install xdg-desktop-portal, or enter coordinates.".into()
        }
        LocateFailure::NoGeoClue => {
            "Location needs GeoClue. Install the geoclue package, then try again. Or enter coordinates."
                .into()
        }
        LocateFailure::Failed => {
            "The location service could not provide a position. Enter coordinates instead.".into()
        }
        LocateFailure::NoAnswer => "No location arrived. Try again, or enter coordinates.".into(),
        LocateFailure::Other(detail) => {
            format!("Location unavailable: {detail}. Enter coordinates instead.")
        }
    }
}

#[cfg(target_os = "linux")]
fn classify(error: &ashpd::Error) -> LocateFailure {
    use ashpd::{Error, PortalError, desktop::ResponseError};
    match error {
        Error::Portal(PortalError::NotAllowed(_)) => LocateFailure::Disabled,
        Error::Portal(PortalError::Cancelled(_)) | Error::Response(ResponseError::Cancelled) => {
            LocateFailure::Denied
        }
        Error::Response(ResponseError::Other) => LocateFailure::Failed,
        Error::PortalNotFound(_) => LocateFailure::NoPortal,
        other => LocateFailure::Other(other.to_string()),
    }
}

#[cfg(target_os = "linux")]
fn classified_message(error: ashpd::Error, geoclue: Option<bool>) -> String {
    failure_message(&classify(&error), geoclue)
}

#[cfg(target_os = "linux")]
fn geoclue_present(owned: bool, activatable: &[&str]) -> bool {
    owned || activatable.contains(&GEOCLUE)
}

/// `Some(true)` or `Some(false)` when the system bus answers, `None` when it cannot be asked.
#[cfg(target_os = "linux")]
async fn geoclue_available() -> Option<bool> {
    use zbus::{fdo::DBusProxy, names::BusName};
    let bus = zbus::Connection::system().await.ok()?;
    let dbus = DBusProxy::new(&bus).await.ok()?;
    let name = BusName::try_from(GEOCLUE).ok()?;
    let owned = dbus.name_has_owner(name).await.ok()?;
    let names = dbus.list_activatable_names().await.ok()?;
    let names: Vec<&str> = names.iter().map(|name| name.as_str()).collect();
    Some(geoclue_present(owned, &names))
}

#[cfg(target_os = "linux")]
fn locate() -> Result<[i16; 2], String> {
    use ashpd::desktop::location::{Accuracy, CreateSessionOptions, LocationProxy};
    use futures_lite::StreamExt;
    let runtime = ox_host_web::client::runtime().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let geoclue = geoclue_available().await;
        let proxy = LocationProxy::new()
            .await
            .map_err(|error| classified_message(error, geoclue))?;
        // Subscribe before creating the session so a failure here leaves nothing open.
        let mut updates = proxy
            .receive_location_updated()
            .await
            .map_err(|error| classified_message(error, geoclue))?;
        let session = proxy
            .create_session(CreateSessionOptions::default().set_accuracy(Accuracy::City))
            .await
            .map_err(|error| classified_message(error, geoclue))?;
        let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
            // Starting without GeoClue can only show a dialog that then fails.
            if geoclue == Some(false) {
                return Err(failure_message(&LocateFailure::NoGeoClue, geoclue));
            }
            proxy
                .start(&session, None, Default::default())
                .await
                .map_err(|error| classified_message(error, geoclue))?
                .response()
                .map_err(|error| classified_message(error, geoclue))?;
            let loc = updates.next().await.ok_or_else(|| {
                failure_message(&LocateFailure::Other("no location update".into()), geoclue)
            })?;
            coordinates(loc.latitude(), loc.longitude())
        })
        .await;
        let _ = session.close().await;
        result.map_err(|_| failure_message(&LocateFailure::NoAnswer, geoclue))?
    })
}

impl Preferences {
    pub(super) fn manual_location(&mut self, before: Behavior, cx: &mut Context<Self>) {
        let text = self.weather_coordinates.read(cx).value();
        let point = text
            .split_once(',')
            .and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?)))
            .ok_or_else(|| "Enter latitude and longitude separated by a comma.".to_owned())
            .and_then(|(lat, lon)| coordinates(lat, lon));
        self.finish_location(
            before,
            point,
            "Desktop → Settings → Appearance & input → Weather → Use coordinates",
            cx,
        );
    }
    pub(super) fn locate_weather(&mut self, before: Behavior, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        self.saved = false;
        self.error = false;
        self.message.clear();
        self.weather_error = None;
        cx.notify();
        let pending = cx.background_spawn(async { locate() });
        cx.spawn(async move |view, cx| {
            let result = pending.await;
            let _ = view.update(cx, |s, cx| {
                s.saving = false;
                s.finish_location(
                    before,
                    result,
                    "Desktop → Settings → Appearance & input → Weather → Use my location",
                    cx,
                );
                cx.notify();
            });
        })
        .detach();
    }
    fn finish_location(
        &mut self,
        before: Behavior,
        point: Result<[i16; 2], String>,
        location: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.weather_error = None;
        match point {
            Ok(point) => self.save_behavior(
                before,
                Behavior {
                    live_weather: true,
                    weather_coordinates: Some(point),
                    ..before
                },
                cx,
            ),
            Err(message) => {
                self.error = true;
                self.saved = false;
                self.weather_error = Some((message.clone(), location));
                self.message = message;
                cx.notify();
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn coordinates_round_to_two_decimals_and_reject_off_earth_points() {
        assert_eq!(coordinates(59.916, 10.752).unwrap(), [5992, 1075]);
        assert_eq!(coordinates(0.0, 0.0).unwrap(), [0, 0]);
        assert!(coordinates(90.0, 180.0).is_ok());
        assert!(coordinates(-90.0, -180.0).is_ok());
        assert!(coordinates(90.01, 0.0).is_err());
        assert!(coordinates(0.0, -180.01).is_err());
    }

    #[test]
    fn the_portal_refusal_for_disabled_location_is_reported_as_disabled() {
        let error = ashpd::Error::Portal(ashpd::PortalError::NotAllowed(
            "Location services disabled".into(),
        ));
        assert_eq!(classify(&error), LocateFailure::Disabled);
    }

    #[test]
    fn a_cancelled_response_or_request_is_a_denial() {
        assert_eq!(
            classify(&ashpd::Error::Response(
                ashpd::desktop::ResponseError::Cancelled
            )),
            LocateFailure::Denied
        );
        assert_eq!(
            classify(&ashpd::Error::Portal(ashpd::PortalError::Cancelled(
                "cancelled".into()
            ))),
            LocateFailure::Denied
        );
    }

    #[test]
    fn the_other_response_is_a_service_failure() {
        let error = ashpd::Error::Response(ashpd::desktop::ResponseError::Other);
        assert_eq!(classify(&error), LocateFailure::Failed);
    }

    #[test]
    fn a_missing_portal_has_its_own_failure() {
        let error =
            ashpd::Error::PortalNotFound("org.freedesktop.portal.Location".try_into().unwrap());
        assert_eq!(classify(&error), LocateFailure::NoPortal);
    }

    #[test]
    fn geoclue_counts_as_present_when_owned_or_activatable() {
        assert!(!geoclue_present(false, &[]));
        assert!(geoclue_present(true, &[]));
        assert!(geoclue_present(false, &[GEOCLUE]));
    }

    #[test]
    fn every_failure_offers_manual_coordinates() {
        for failure in [
            LocateFailure::Disabled,
            LocateFailure::Denied,
            LocateFailure::NoPortal,
            LocateFailure::NoGeoClue,
            LocateFailure::Failed,
            LocateFailure::NoAnswer,
        ] {
            assert!(
                failure_message(&failure, None).contains("coordinates"),
                "{failure:?}"
            );
        }
    }

    #[test]
    fn disabled_location_mentions_geoclue_only_when_it_is_missing() {
        let both = failure_message(&LocateFailure::Disabled, Some(false));
        assert!(both.contains("GeoClue"));
        assert!(both.contains("gsettings set org.gnome.system.location enabled true"));

        for geoclue in [Some(true), None] {
            let setting_only = failure_message(&LocateFailure::Disabled, geoclue);
            assert!(!setting_only.contains("GeoClue"));
            assert!(setting_only.contains("gsettings set org.gnome.system.location enabled true"));
        }
    }
}
