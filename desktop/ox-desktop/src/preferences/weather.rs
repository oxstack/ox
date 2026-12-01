use super::Preferences;
use gpui::{Context, prelude::*};
use ox_desk_core::desktop_behavior::Behavior;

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
fn locate() -> Result<[i16; 2], String> {
    use ashpd::desktop::location::{Accuracy, CreateSessionOptions, LocationProxy};
    use futures_lite::StreamExt;
    let runtime = ox_host_web::client::runtime().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let proxy = LocationProxy::new().await.map_err(|e| e.to_string())?;
        let session = proxy
            .create_session(CreateSessionOptions::default().set_accuracy(Accuracy::City))
            .await
            .map_err(|e| e.to_string())?;
        let mut updates = proxy
            .receive_location_updated()
            .await
            .map_err(|e| e.to_string())?;
        let result = tokio::time::timeout(std::time::Duration::from_secs(35), async {
            proxy
                .start(&session, None, Default::default())
                .await
                .map_err(|e| e.to_string())?
                .response()
                .map_err(|e| e.to_string())?;
            let loc = updates
                .next()
                .await
                .ok_or("No location from the desktop location service.")?;
            coordinates(loc.latitude(), loc.longitude())
        })
        .await;
        let _ = session.close().await;
        result.map_err(|_| "Timed out waiting for the desktop location service.".to_string())?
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
        self.finish_location(before, point, cx);
    }
    pub(super) fn locate_weather(&mut self, before: Behavior, cx: &mut Context<Self>) {
        self.busy = true;
        let pending = cx.background_spawn(async { locate() });
        cx.spawn(async move |view, cx| {
            let result = pending.await;
            let _ = view.update(cx, |s, cx| {
                s.busy = false;
                s.finish_location(before, result, cx);
                cx.notify();
            });
        })
        .detach();
    }
    fn finish_location(
        &mut self,
        before: Behavior,
        point: Result<[i16; 2], String>,
        cx: &mut Context<Self>,
    ) {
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
                self.message = message;
                cx.notify();
            }
        }
    }
}
