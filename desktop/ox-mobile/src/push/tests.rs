use super::*;

fn approved(sequence: u64, status: AuthorizationStatus) -> (u64, AuthorizationOutcome) {
    (
        sequence,
        AuthorizationOutcome {
            source: AuthorizationSource::Requested,
            status,
            granted: status.is_authorized(),
            error: None,
        },
    )
}

#[test]
fn alert_refs_match_the_relay_pattern_at_both_ends() {
    assert!(AlertRef::parse("AbCdEfGhIjKlMnOpQrSt").is_some());
    assert!(AlertRef::parse("0123456789abcdef").is_some());
    assert!(AlertRef::parse(&"a".repeat(APPROVAL_REF_MAX_LEN)).is_some());
    assert!(AlertRef::parse(&"a".repeat(APPROVAL_REF_MIN_LEN - 1)).is_none());
    assert!(AlertRef::parse(&"a".repeat(APPROVAL_REF_MAX_LEN + 1)).is_none());
    assert!(AlertRef::parse("").is_none());
}

#[test]
fn alert_refs_reject_bytes_outside_the_relay_pattern() {
    for value in [
        "abcdefghijklmno ",
        "abcdefghijklmno.",
        "abcdefghijklmno/",
        "abcdefghijklmno+",
        "abcdefghijklmnö",
        "abcdefghijklmno\n",
    ] {
        assert!(AlertRef::parse(value).is_none(), "{value:?}");
    }
}

#[test]
fn inbox_stays_bounded_and_prefers_to_drop_other_events() {
    let mut inbox = Inbox::new();
    for _ in 0..MAX_PENDING_EVENTS {
        inbox.push(PushEvent::Registration(RegistrationOutcome::Failed(
            PushError { code: 1 },
        )));
    }
    let alert_ref = AlertRef::parse("AbCdEfGhIjKlMnOpQrSt").unwrap();
    inbox.push(PushEvent::Tap(legacy_tap(alert_ref.clone())));

    assert_eq!(inbox.len(), MAX_PENDING_EVENTS);
    assert_eq!(
        inbox.drain_taps(),
        vec![legacy_tap(alert_ref)],
        "the tap is not evicted by earlier registration events"
    );
    assert_eq!(
        inbox.len(),
        MAX_PENDING_EVENTS - 1,
        "draining taps leaves the other events queued"
    );
}

#[test]
fn inbox_evicts_the_oldest_tap_only_when_every_event_is_a_tap() {
    let mut inbox = Inbox::new();
    for index in 0..=MAX_PENDING_EVENTS {
        let alert_ref = AlertRef::parse(&format!("tapTapTapTapTap{index:02}")).unwrap();
        inbox.push(PushEvent::Tap(legacy_tap(alert_ref)));
    }
    let taps = inbox.drain_taps();
    assert_eq!(taps.len(), MAX_PENDING_EVENTS);
    assert_eq!(taps[0].reference.as_str(), "tapTapTapTapTap01");
    assert_eq!(
        taps[MAX_PENDING_EVENTS - 1].reference.as_str(),
        format!("tapTapTapTapTap{MAX_PENDING_EVENTS:02}")
    );
}

#[test]
fn enrollment_events_leave_cold_launch_taps_waiting_for_navigation() {
    let mut inbox = Inbox::new();
    let alert_ref = AlertRef::parse("AbCdEfGhIjKlMnOpQrSt").unwrap();
    inbox.push(PushEvent::Tap(legacy_tap(alert_ref.clone())));
    inbox.push(PushEvent::Activated);
    assert_eq!(inbox.drain_controls(), [PushEvent::Activated]);
    assert!(inbox.drain_controls().is_empty());
    assert_eq!(inbox.drain_taps(), [legacy_tap(alert_ref)]);
}

#[test]
fn inbox_discards_an_incoming_non_tap_when_it_is_full_of_taps() {
    let mut inbox = Inbox::new();
    for index in 0..MAX_PENDING_EVENTS {
        let alert_ref = AlertRef::parse(&format!("keepKeepKeepKeep{index:02}")).unwrap();
        inbox.push(PushEvent::Tap(legacy_tap(alert_ref)));
    }
    inbox.push(PushEvent::Registration(RegistrationOutcome::Failed(
        PushError { code: 9 },
    )));

    assert_eq!(inbox.len(), MAX_PENDING_EVENTS);
    let taps = inbox.drain_taps();
    assert_eq!(taps.len(), MAX_PENDING_EVENTS);
    assert_eq!(taps[0].reference.as_str(), "keepKeepKeepKeep00");
    assert_eq!(
        taps[MAX_PENDING_EVENTS - 1].reference.as_str(),
        format!("keepKeepKeepKeep{:02}", MAX_PENDING_EVENTS - 1)
    );
    assert!(inbox.drain().is_empty(), "the non-tap was discarded");
}

#[test]
fn debug_output_redacts_tokens_and_alert_refs() {
    let first = DeviceToken::from_bytes(b"first routing token").unwrap();
    let second = DeviceToken::from_bytes(b"second routing token").unwrap();
    let alert_ref = AlertRef::parse("AbCdEfGhIjKlMnOpQrSt").unwrap();
    let rotation = PushEvent::TokenRotation(TokenRotation {
        previous: first.clone(),
        current: second.clone(),
    });
    let hint = "AotRyyBJqaA9SJpj5QmKEth9c6Q0fAgK1whvlSmTBmQ";
    let tap = PushEvent::Tap(AlertTap {
        kind: AlertKind::Approval,
        intent: AlertIntent::AllowOnce,
        reference: alert_ref.clone(),
        pairing_hint: TapHint::present(Some(hint)),
    });

    for formatted in [format!("{rotation:?}"), format!("{tap:?}")] {
        assert!(!formatted.contains(first.as_str()));
        assert!(!formatted.contains(second.as_str()));
        assert!(!formatted.contains(alert_ref.as_str()));
        assert!(!formatted.contains(hint));
        assert!(formatted.contains("<redacted>"));
    }

    let mut state = State::new();
    state.record_token(first.clone());
    state.record_tap(legacy_tap(alert_ref.clone()));
    let formatted = format!("{state:?}");
    assert!(!formatted.contains(first.as_str()));
    assert!(!formatted.contains(alert_ref.as_str()));
}

#[test]
fn a_stale_denial_cannot_overwrite_a_newer_grant() {
    let mut state = State::new();
    let first = state.begin_request();
    let second = state.begin_request();
    assert_ne!(first, second);

    let (sequence, denied) = approved(first, AuthorizationStatus::Denied);
    assert!(!state.accept_authorization(sequence, denied));

    let (sequence, granted) = approved(second, AuthorizationStatus::Authorized);
    assert!(state.accept_authorization(sequence, granted));

    assert_eq!(
        state.drain(),
        vec![PushEvent::Authorization(granted)],
        "only the newest prompt result is delivered"
    );
}

#[test]
fn a_stale_status_read_cannot_override_a_newer_prompt() {
    let mut state = State::new();
    let read = state.begin_read();
    let prompt = state.begin_request();
    let (sequence, denied) = approved(read, AuthorizationStatus::Denied);
    assert!(!state.accept_authorization(sequence, denied));

    let outcome = AuthorizationOutcome {
        source: AuthorizationSource::Requested,
        status: AuthorizationStatus::Provisional,
        granted: true,
        error: None,
    };
    assert!(state.accept_authorization(prompt, outcome));
    assert_eq!(state.drain(), vec![PushEvent::Authorization(outcome)],);
}

#[test]
fn a_status_read_overlapping_the_prompt_cannot_overwrite_its_result() {
    let mut state = State::new();
    let prompt = state.begin_request();
    let read = state.begin_read();
    let stale = AuthorizationOutcome {
        source: AuthorizationSource::Read,
        status: AuthorizationStatus::NotDetermined,
        granted: false,
        error: None,
    };
    assert!(!state.accept_authorization(read, stale));

    let (sequence, outcome) = approved(prompt, AuthorizationStatus::Authorized);
    assert!(state.accept_authorization(sequence, outcome));
    assert!(!state.accept_authorization(read, stale));

    let fresh = state.begin_read();
    let status = AuthorizationOutcome {
        source: AuthorizationSource::Read,
        status: AuthorizationStatus::Denied,
        granted: false,
        error: None,
    };
    assert!(state.accept_authorization(fresh, status));
    assert_eq!(
        state.drain(),
        vec![
            PushEvent::Authorization(outcome),
            PushEvent::Authorization(status),
        ]
    );
}

#[test]
fn a_status_read_started_before_a_prompt_is_stale() {
    let mut state = State::new();
    let read = state.begin_read();
    let prompt = state.begin_request();
    let status = AuthorizationOutcome {
        source: AuthorizationSource::Read,
        status: AuthorizationStatus::NotDetermined,
        granted: false,
        error: None,
    };
    assert!(!state.accept_authorization(read, status));

    let (sequence, outcome) = approved(prompt, AuthorizationStatus::Authorized);
    assert!(state.accept_authorization(sequence, outcome));
    assert_eq!(state.drain(), vec![PushEvent::Authorization(outcome)]);
}

#[test]
fn a_repeated_callback_for_the_same_operation_is_ignored() {
    let mut state = State::new();
    let sequence = state.begin_request();
    let (sequence, granted) = approved(sequence, AuthorizationStatus::Authorized);
    assert!(state.accept_authorization(sequence, granted));

    let (sequence, denied) = approved(sequence, AuthorizationStatus::Denied);
    assert!(!state.accept_authorization(sequence, denied));
    assert_eq!(state.drain(), vec![PushEvent::Authorization(granted)]);
}

#[test]
fn authorization_status_mapping_keeps_unknown_values_typed() {
    assert_eq!(
        AuthorizationSource::from_code(0),
        Some(AuthorizationSource::Requested)
    );
    assert_eq!(
        AuthorizationSource::from_code(1),
        Some(AuthorizationSource::Read)
    );
    assert_eq!(AuthorizationSource::from_code(-1), None);
    assert_eq!(
        AuthorizationStatus::from_code(0),
        AuthorizationStatus::NotDetermined
    );
    assert_eq!(
        AuthorizationStatus::from_code(4),
        AuthorizationStatus::Ephemeral
    );
    assert_eq!(
        AuthorizationStatus::from_code(99),
        AuthorizationStatus::Unknown
    );
    assert!(!AuthorizationStatus::Unknown.is_authorized());
    assert!(AuthorizationStatus::Provisional.is_authorized());
    assert!(AuthorizationStatus::Ephemeral.is_authorized());
}

#[test]
fn device_tokens_are_lowercase_hex_and_bounded() {
    let token = DeviceToken::from_bytes(&[0x00, 0xab, 0xff, 0x01]).unwrap();
    assert_eq!(token.as_str(), "00abff01");
    assert!(DeviceToken::from_bytes(&[0x01, 0x02, 0x03]).is_none());
    assert!(DeviceToken::from_bytes(&[]).is_none());
    assert!(DeviceToken::from_bytes(&vec![0; 2049]).is_none());
}

#[test]
fn the_first_token_is_registration_and_a_changed_token_rotates() {
    let mut state = State::new();
    let first = DeviceToken::from_bytes(&[0x01, 0x02, 0x03, 0x04]).unwrap();
    state.record_token(first.clone());
    assert_eq!(
        state.drain(),
        vec![PushEvent::Registration(RegistrationOutcome::Registered(
            first.clone()
        ))]
    );

    state.record_token(first.clone());
    assert_eq!(
        state.drain(),
        vec![PushEvent::Registration(RegistrationOutcome::Registered(
            first.clone()
        ))]
    );

    let second = DeviceToken::from_bytes(&[0x05, 0x06, 0x07, 0x08]).unwrap();
    state.record_token(second.clone());
    assert_eq!(
        state.drain(),
        vec![PushEvent::TokenRotation(TokenRotation {
            previous: first,
            current: second,
        })]
    );
}

#[test]
fn registration_failure_is_a_typed_event() {
    let mut state = State::new();
    state.record_registration_failure(PushError { code: 3000 });
    assert_eq!(
        state.drain(),
        vec![PushEvent::Registration(RegistrationOutcome::Failed(
            PushError { code: 3000 }
        ))]
    );
}

#[test]
fn drain_taps_leaves_other_events_in_order() {
    let mut state = State::new();
    let alert_ref = AlertRef::parse("AbCdEfGhIjKlMnOpQrSt").unwrap();
    state.record_tap(legacy_tap(alert_ref.clone()));
    state.record_registration_failure(PushError { code: 7 });
    state.record_tap(legacy_tap(alert_ref.clone()));

    assert_eq!(
        state.drain_taps(),
        vec![legacy_tap(alert_ref.clone()), legacy_tap(alert_ref)]
    );
    assert_eq!(
        state.drain(),
        vec![PushEvent::Registration(RegistrationOutcome::Failed(
            PushError { code: 7 }
        ))]
    );
}

#[test]
fn authorization_options_are_explicit_bits() {
    let options = AuthorizationOptions::ALERT
        .union(AuthorizationOptions::SOUND)
        .union(AuthorizationOptions::BADGE);
    assert_eq!(options.bits(), 0b111);
    assert_eq!(AuthorizationOptions::NONE.bits(), 0);
}

fn legacy_tap(alert_ref: AlertRef) -> AlertTap {
    AlertTap {
        kind: AlertKind::Approval,
        intent: AlertIntent::Default,
        reference: alert_ref,
        pairing_hint: TapHint::Legacy,
    }
}

#[test]
fn a_session_tap_requires_a_canonical_reference_and_a_paired_hint() {
    let reference = "A".repeat(43);
    let hint = "AotRyyBJqaA9SJpj5QmKEth9c6Q0fAgK1whvlSmTBmQ";
    let routed = TapHint::present(Some(hint));
    let default =
        |kind, value: &str, hint| AlertTap::parse(kind, AlertIntent::Default, value, hint);
    let tap = default(AlertKind::Session, &reference, routed.clone()).unwrap();
    assert_eq!(tap.kind, AlertKind::Session);
    assert_eq!(tap.reference.as_str(), reference);
    assert!(default(AlertKind::Session, &reference, TapHint::Legacy).is_none());
    assert!(default(AlertKind::Session, &reference, TapHint::present(None)).is_none());
    assert!(default(AlertKind::Session, &"a".repeat(43), routed).is_none());
    assert!(default(AlertKind::Approval, "AbCdEfGhIjKlMnOpQrSt", TapHint::Legacy).is_some());
}

#[test]
fn alert_intent_codes_are_explicit_and_default_is_zero() {
    assert_eq!(
        AlertIntent::from_code(ALERT_INTENT_DEFAULT),
        Some(AlertIntent::Default)
    );
    assert_eq!(
        AlertIntent::from_code(ALERT_INTENT_ALLOW_ONCE),
        Some(AlertIntent::AllowOnce)
    );
    assert_eq!(
        AlertIntent::from_code(ALERT_INTENT_DENY),
        Some(AlertIntent::Deny)
    );
    assert_eq!(AlertIntent::from_code(-1), None);
    assert_eq!(AlertIntent::from_code(3), None);
}

#[test]
fn a_lock_screen_intent_needs_a_canonical_approval_reference_and_hint() {
    let reference = "A".repeat(43);
    let hint = "AotRyyBJqaA9SJpj5QmKEth9c6Q0fAgK1whvlSmTBmQ";
    for intent in [AlertIntent::AllowOnce, AlertIntent::Deny] {
        let routed = TapHint::present(Some(hint));
        let tap = AlertTap::parse(AlertKind::Approval, intent, &reference, routed.clone())
            .expect("the exact approval envelope is accepted");
        assert_eq!(tap.intent, intent);
        assert_eq!(tap.kind, AlertKind::Approval);
        assert_eq!(tap.reference.as_str(), reference);

        for (kind, value, hint) in [
            // A decision never arrives on a session alert.
            (AlertKind::Session, reference.clone(), routed.clone()),
            // The pairing hint is mandatory and must be the canonical form.
            (AlertKind::Approval, reference.clone(), TapHint::Legacy),
            (
                AlertKind::Approval,
                reference.clone(),
                TapHint::present(None),
            ),
            // A short legacy reference is not the canonical approval form.
            (
                AlertKind::Approval,
                "AbCdEfGhIjKlMnOpQrSt".to_owned(),
                routed.clone(),
            ),
            (
                AlertKind::Approval,
                format!("{}=", &reference[..42]),
                routed.clone(),
            ),
            (
                AlertKind::Approval,
                format!("{}B", &reference[..42]),
                routed.clone(),
            ),
            (AlertKind::Approval, "a".repeat(43), routed.clone()),
        ] {
            assert!(
                AlertTap::parse(kind, intent, &value, hint).is_none(),
                "{intent:?} accepted {value:?}"
            );
        }
    }
}

#[test]
fn the_default_tap_keeps_its_legacy_approval_envelope() {
    let default =
        |kind, value: &str, hint| AlertTap::parse(kind, AlertIntent::Default, value, hint);
    let tap = default(AlertKind::Approval, "AbCdEfGhIjKlMnOpQrSt", TapHint::Legacy)
        .expect("a legacy approval tap still opens the review");
    assert_eq!(tap.intent, AlertIntent::Default);
    for intent in [AlertIntent::AllowOnce, AlertIntent::Deny] {
        assert!(
            AlertTap::parse(
                AlertKind::Approval,
                intent,
                "AbCdEfGhIjKlMnOpQrSt",
                TapHint::Legacy
            )
            .is_none(),
            "a lock-screen intent cannot use a legacy tap envelope"
        );
    }
}
