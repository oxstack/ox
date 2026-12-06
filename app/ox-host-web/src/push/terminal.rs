use super::{
    App, Event, EventRef, NATIVE_SESSION_TTL, Notification, NotificationKind, Provider,
    SessionKind, SessionNotification, SessionRef, live_phone, native_expiry, session_alert,
};

/// Send fixed lock-screen copy to phones that have attached to this shell.
/// The relay receives no title, working directory, clipboard data, or output.
pub(crate) async fn finished(app: App, devices: Vec<String>, failed: bool) {
    let Some(service) = &app.push_relay else {
        return;
    };
    let Some(relay) = service.relay().await else {
        return;
    };
    let Some(expires_at) = native_expiry(NATIVE_SESSION_TTL, relay.max_notification_lifetime())
    else {
        return;
    };
    let Some(reference) = session_alert::new_reference() else {
        return;
    };
    let (preference, kind, session_kind) = if failed {
        (
            NotificationKind::Failed,
            super::push_relay::Kind::Failed,
            SessionKind::Failed,
        )
    } else {
        (
            NotificationKind::Finished,
            super::push_relay::Kind::Finished,
            SessionKind::Finished,
        )
    };

    for device in devices {
        let Some(delivery) = service.current_delivery(&device).await else {
            continue;
        };
        if !service.still_configured_for(&relay).await || !live_phone(&app, &device) {
            continue;
        }
        let (allowed, typed) = {
            let state = app.state.lock().unwrap();
            (
                state.terminal_generation(&device).is_some()
                    && state.allows_push(&device, Event::Session(preference)),
                state.allows_fcm_session_alerts(&device),
            )
        };
        if !allowed {
            continue;
        }

        let installation = delivery.installation_id().clone();
        let version = delivery.generation();
        if relay.is_stateless() {
            // An unmarked reference is for notification deduplication.
            let Some(id) = session_alert::reference_suffix(&reference) else {
                return;
            };
            let Ok(event) = EventRef::new(id) else {
                return;
            };
            let Ok(notification) = Notification::new(installation, event, expires_at)
                .and_then(|notice| notice.with_registration_version(version))
            else {
                continue;
            };
            let notification = notification.with_route(
                delivery.provider(),
                delivery.routing_token().clone(),
                None,
                kind,
            );
            let _ = relay.queue(&notification).await;
        } else if typed && delivery.provider() == Provider::Fcm {
            let Ok(event) = SessionRef::new(&reference) else {
                return;
            };
            let Ok(notification) =
                SessionNotification::new(installation, event, expires_at, session_kind, version)
            else {
                continue;
            };
            let _ = relay.queue_session(&notification).await;
        }
    }
}
