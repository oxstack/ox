use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;

const HOST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HOST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const PHONE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// 32 bytes of 0x01, as the gate encodes a challenge.
const CHALLENGE: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";
const NOW: u64 = 1_800_000_000;

fn hex(n: usize) -> String {
    format!("{n:064x}")
}

#[test]
fn a_host_endpoint_id_is_the_key_of_its_iroh_address() {
    assert_eq!(
        endpoint_id(&format!("iroh://{HOST_A}")).as_deref(),
        Some(HOST_A)
    );
    assert_eq!(
        endpoint_id(&format!("iroh://{HOST_A}/")).as_deref(),
        Some(HOST_A)
    );
    for origin in [
        "https://host.tailnet.ts.net".to_owned(),
        format!("iroh://{}", HOST_A.to_uppercase()),
        format!("iroh://{}", &HOST_A[1..]),
        format!("iroh://{HOST_A}/path"),
        format!("http://{HOST_A}"),
    ] {
        assert_eq!(endpoint_id(&origin), None, "{origin}");
    }
}

#[test]
fn the_phone_vouches_for_itself_and_each_host_once_and_only_with_a_host() {
    let a = format!("iroh://{HOST_A}");
    let b = format!("iroh://{HOST_B}");
    let ids = vouch_ids(
        PHONE,
        [b.as_str(), a.as_str(), "https://legacy.example", a.as_str()],
    );
    assert_eq!(ids, [PHONE, HOST_A, HOST_B]);
    assert!(vouch_ids(PHONE, ["https://legacy.example"]).is_empty());
    assert!(vouch_ids(PHONE, []).is_empty());
    // A malformed own id is left out rather than sent.
    assert_eq!(vouch_ids("not-an-id", [a.as_str()]), [HOST_A]);
}

#[test]
fn the_own_endpoint_id_is_the_public_key_in_lowercase_hex() {
    let id = own_endpoint_id(&[7; 32]);
    assert!(is_endpoint_id(&id), "{id}");
    assert_eq!(id, own_endpoint_id(&[7; 32]));
    assert_ne!(id, own_endpoint_id(&[8; 32]));
}

#[test]
fn ids_are_vouched_for_at_most_eight_at_a_time() {
    let ids: Vec<String> = (0..17).map(hex).collect();
    let sizes: Vec<usize> = chunks(&ids).map(<[String]>::len).collect();
    assert_eq!(sizes, [8, 8, 1]);
    assert_eq!(chunks(&ids).flatten().cloned().collect::<Vec<_>>(), ids);
    assert_eq!(chunks(&[]).count(), 0);
}

#[test]
fn the_registration_hash_is_sha256_of_the_challenge_bytes() {
    let expected: [u8; 32] = Sha256::digest([1u8; 32]).into();
    assert_eq!(register_hash(CHALLENGE), Some(expected));
    assert_eq!(register_hash(&format!("{CHALLENGE}=")), Some(expected));
    // Not 32 bytes, or not base64url.
    assert_eq!(register_hash("AQEB"), None);
    assert_eq!(register_hash("+/+/"), None);
}

#[test]
fn the_vouch_hash_covers_the_challenge_and_the_ids_in_order() {
    let ids = vec![HOST_A.to_owned(), HOST_B.to_owned()];
    let message = format!("ox-relay-gate/vouch/1\n{CHALLENGE}\n{HOST_A},{HOST_B}");
    let expected: [u8; 32] = Sha256::digest(message.as_bytes()).into();
    assert_eq!(vouch_hash(CHALLENGE, &ids), expected);
    let swapped = vec![HOST_B.to_owned(), HOST_A.to_owned()];
    assert_ne!(vouch_hash(CHALLENGE, &swapped), expected);
}

#[test]
fn requests_have_exactly_the_fields_the_gate_reads() {
    let register = serde_json::to_value(Register::new("a2V5", &[1, 2, 3], CHALLENGE)).unwrap();
    assert_eq!(
        register,
        serde_json::json!({
            "platform": "ios",
            "keyId": "a2V5",
            "attestation": "AQID",
            "challenge": CHALLENGE,
        })
    );
    let ids = vec![HOST_A.to_owned()];
    let vouch = serde_json::to_value(Vouch::new("a2V5", &[0xfb, 0xff], CHALLENGE, &ids)).unwrap();
    assert_eq!(
        vouch,
        serde_json::json!({
            "platform": "ios",
            "keyId": "a2V5",
            // Padded standard base64, as Apple's API returns it.
            "assertion": "+/8=",
            "challenge": CHALLENGE,
            "endpointIds": [HOST_A],
        })
    );
}

#[test]
fn gate_refusals_map_to_what_the_phone_does_next() {
    let answer = |status: &str, reason: Option<&str>| Answer {
        status: status.into(),
        reason: reason.map(Into::into),
    };
    assert_eq!(refusal(409, &answer("unknown_key", None)), Refusal::NewKey);
    assert_eq!(
        refusal(403, &answer("attestation_rejected", Some("app_id"))),
        Refusal::Rejected
    );
    assert_eq!(
        refusal(403, &answer("assertion_rejected", Some("signature"))),
        Refusal::NewKey
    );
    // A counter that did not advance is a race between vouches, not a bad key.
    assert_eq!(
        refusal(403, &answer("assertion_rejected", Some("counter"))),
        Refusal::Later
    );
    for (status, word) in [
        (422, "expired"),
        (429, "rate_limited"),
        (503, "unavailable"),
        (400, "invalid_request"),
        (500, ""),
    ] {
        assert_eq!(
            refusal(status, &answer(word, None)),
            Refusal::Later,
            "{status}"
        );
    }
    let parsed: Answer = serde_json::from_value(
        serde_json::json!({"status": "assertion_rejected", "reason": "counter"}),
    )
    .unwrap();
    assert_eq!(refusal(403, &parsed), Refusal::Later);
}

#[test]
fn app_attest_error_codes_follow_dc_error() {
    assert_eq!(AttestError::from_code(1), AttestError::Unsupported);
    assert_eq!(AttestError::from_code(3), AttestError::InvalidKey);
    assert_eq!(AttestError::from_code(4), AttestError::ServerUnavailable);
    for code in [-1, 0, 2, 99] {
        assert_eq!(AttestError::from_code(code), AttestError::Other);
    }
}

#[test]
fn retries_back_off_from_five_minutes_to_six_hours() {
    assert_eq!(backoff(1), 5 * 60);
    assert_eq!(backoff(2), 10 * 60);
    assert_eq!(backoff(3), 20 * 60);
    assert_eq!(backoff(7), 320 * 60);
    assert_eq!(backoff(8), 6 * 60 * 60);
    assert_eq!(backoff(u32::MAX), 6 * 60 * 60);
}

#[test]
fn a_vouch_is_due_for_a_new_id_or_after_a_day() {
    let ids = vec![HOST_A.to_owned(), PHONE.to_owned()];
    let state = State {
        vouched: ids.clone(),
        vouched_at: NOW,
        ..State::default()
    };
    assert!(!state.due(&ids, NOW + VOUCH_EVERY - 1));
    assert!(state.due(&ids, NOW + VOUCH_EVERY));
    assert!(!state.due(&ids[..1], NOW + 60));
    assert!(state.due(&[HOST_B.to_owned()], NOW + 60));
    // A clock set back by more than a day.
    assert!(state.due(&ids, NOW - VOUCH_EVERY - 1));
    assert!(State::default().due(&ids, NOW));
}

/// A stand-in for App Attest: keys are numbered, and each answer can be
/// replaced by an error.
#[derive(Default)]
struct FakeAttest {
    unsupported: bool,
    keys: RefCell<u32>,
    attest_errors: RefCell<VecDeque<AttestError>>,
    assertion_errors: RefCell<VecDeque<AttestError>>,
    attested: RefCell<Vec<(String, [u8; 32])>>,
    asserted: RefCell<Vec<(String, [u8; 32])>>,
}

impl AppAttest for FakeAttest {
    fn supported(&self) -> bool {
        !self.unsupported
    }
    fn generate_key(&self) -> Result<String, AttestError> {
        *self.keys.borrow_mut() += 1;
        Ok(format!("key{}", self.keys.borrow()))
    }
    fn attest_key(&self, key_id: &str, hash: &[u8; 32]) -> Result<Vec<u8>, AttestError> {
        if let Some(e) = self.attest_errors.borrow_mut().pop_front() {
            return Err(e);
        }
        self.attested.borrow_mut().push((key_id.into(), *hash));
        Ok(b"attestation".to_vec())
    }
    fn assertion(&self, key_id: &str, hash: &[u8; 32]) -> Result<Vec<u8>, AttestError> {
        if let Some(e) = self.assertion_errors.borrow_mut().pop_front() {
            return Err(e);
        }
        self.asserted.borrow_mut().push((key_id.into(), *hash));
        Ok(b"assertion".to_vec())
    }
}

/// A stand-in for the gate: a challenge for every request for one, and the
/// queued answers, or success, for the rest.
#[derive(Default)]
struct FakeGate {
    answers: RefCell<VecDeque<(u16, serde_json::Value)>>,
    unreachable: bool,
    sent: RefCell<Vec<(String, Option<serde_json::Value>)>>,
}

impl FakeGate {
    fn answering(answers: impl IntoIterator<Item = (u16, &'static str)>) -> Self {
        Self {
            answers: RefCell::new(
                answers
                    .into_iter()
                    .map(|(status, word)| (status, serde_json::json!({"status": word})))
                    .collect(),
            ),
            ..Self::default()
        }
    }
    fn paths(&self) -> Vec<String> {
        self.sent
            .borrow()
            .iter()
            .map(|(path, _)| path.clone())
            .collect()
    }
    fn vouched(&self) -> Vec<serde_json::Value> {
        self.sent
            .borrow()
            .iter()
            .filter(|(path, _)| path == "/v1/vouch")
            .map(|(_, body)| body.clone().unwrap())
            .collect()
    }
}

impl Gate for FakeGate {
    fn post(
        &self,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(u16, serde_json::Value), String> {
        if self.unreachable {
            return Err("could not reach the gate".into());
        }
        self.sent.borrow_mut().push((path.into(), body));
        if path == "/v1/attest/challenge" {
            return Ok((200, serde_json::json!({ "challenge": CHALLENGE })));
        }
        if let Some(answer) = self.answers.borrow_mut().pop_front() {
            return Ok(answer);
        }
        let word = if path == "/v1/attest/register" {
            "registered"
        } else {
            "admitted"
        };
        Ok((
            200,
            serde_json::json!({ "status": word, "admittedUntil": 1 }),
        ))
    }
}

fn ids(n: usize) -> Vec<String> {
    (0..n).map(hex).collect()
}

#[test]
fn a_first_run_registers_a_key_and_vouches_in_chunks() {
    let mut state = State::default();
    let attest = FakeAttest::default();
    let gate = FakeGate::default();
    let ids = ids(10);
    assert_eq!(
        run(&mut state, &ids, NOW, false, &attest, &gate),
        Outcome::Vouched
    );
    assert_eq!(
        gate.paths(),
        [
            "/v1/attest/challenge",
            "/v1/attest/register",
            "/v1/attest/challenge",
            "/v1/vouch",
            "/v1/attest/challenge",
            "/v1/vouch",
        ]
    );
    assert_eq!(
        attest.attested.borrow()[0].1,
        register_hash(CHALLENGE).unwrap()
    );
    let vouched = gate.vouched();
    assert_eq!(vouched[0]["endpointIds"], serde_json::json!(ids[..8]));
    assert_eq!(vouched[1]["endpointIds"], serde_json::json!(ids[8..]));
    assert_eq!(
        attest.asserted.borrow()[1].1,
        vouch_hash(CHALLENGE, &ids[8..])
    );
    assert_eq!(
        state,
        State {
            key_id: Some("key1".into()),
            registered: true,
            vouched: ids.clone(),
            vouched_at: NOW,
            ..State::default()
        }
    );

    // Not due again within the day; then only a vouch, with the same key.
    let quiet = FakeGate::default();
    assert_eq!(
        run(&mut state, &ids, NOW + 60, false, &attest, &quiet),
        Outcome::Idle
    );
    assert!(quiet.paths().is_empty());
    let next = FakeGate::default();
    let later = NOW + VOUCH_EVERY;
    assert_eq!(
        run(&mut state, &ids[..3], later, false, &attest, &next),
        Outcome::Vouched
    );
    assert_eq!(next.paths(), ["/v1/attest/challenge", "/v1/vouch"]);
    assert_eq!(*attest.keys.borrow(), 1);
}

#[test]
fn nothing_happens_without_a_host_or_without_app_attest() {
    let mut state = State::default();
    let gate = FakeGate::default();
    let attest = FakeAttest::default();
    assert_eq!(
        run(&mut state, &[], NOW, true, &attest, &gate),
        Outcome::Idle
    );
    let unsupported = FakeAttest {
        unsupported: true,
        ..FakeAttest::default()
    };
    assert_eq!(
        run(&mut state, &ids(2), NOW, true, &unsupported, &gate),
        Outcome::Unsupported
    );
    assert!(gate.paths().is_empty());
    assert_eq!(state, State::default());
}

#[test]
fn an_unknown_key_is_replaced_and_registered_again() {
    let mut state = State {
        key_id: Some("old".into()),
        registered: true,
        ..State::default()
    };
    let attest = FakeAttest::default();
    let gate = FakeGate::answering([(409, "unknown_key")]);
    assert_eq!(
        run(&mut state, &ids(2), NOW, false, &attest, &gate),
        Outcome::Vouched
    );
    assert_eq!(
        gate.paths(),
        [
            "/v1/attest/challenge",
            "/v1/vouch",
            "/v1/attest/challenge",
            "/v1/attest/register",
            "/v1/attest/challenge",
            "/v1/vouch",
        ]
    );
    assert_eq!(state.key_id.as_deref(), Some("key1"));
    assert!(state.registered);
}

#[test]
fn a_key_app_attest_lost_is_replaced() {
    let mut state = State {
        key_id: Some("old".into()),
        registered: true,
        ..State::default()
    };
    let attest = FakeAttest::default();
    attest
        .assertion_errors
        .borrow_mut()
        .push_back(AttestError::InvalidKey);
    let gate = FakeGate::default();
    assert_eq!(
        run(&mut state, &ids(1), NOW, false, &attest, &gate),
        Outcome::Vouched
    );
    assert_eq!(state.key_id.as_deref(), Some("key1"));
}

#[test]
fn a_rejected_attestation_waits_a_week_even_after_a_pairing() {
    let mut state = State::default();
    let attest = FakeAttest::default();
    let gate = FakeGate::answering([(403, "attestation_rejected")]);
    let ids = ids(2);
    assert!(matches!(
        run(&mut state, &ids, NOW, false, &attest, &gate),
        Outcome::Failed(_)
    ));
    assert!(state.rejected);
    assert_eq!(state.key_id, None);
    assert_eq!(state.retry_at, NOW + REJECTED_RETRY);

    let quiet = FakeGate::default();
    assert_eq!(
        run(&mut state, &ids, NOW + 60, true, &attest, &quiet),
        Outcome::Idle
    );
    assert!(quiet.paths().is_empty());

    let later = FakeGate::default();
    let then = NOW + REJECTED_RETRY;
    assert_eq!(
        run(&mut state, &ids, then, false, &attest, &later),
        Outcome::Vouched
    );
    assert!(!state.rejected);
    assert_eq!(state.key_id.as_deref(), Some("key2"));
}

#[test]
fn failures_back_off_but_a_new_pairing_tries_at_once() {
    let mut state = State::default();
    let attest = FakeAttest::default();
    let down = FakeGate {
        unreachable: true,
        ..FakeGate::default()
    };
    let ids = ids(2);
    assert!(matches!(
        run(&mut state, &ids, NOW, false, &attest, &down),
        Outcome::Failed(_)
    ));
    assert_eq!((state.failures, state.retry_at), (1, NOW + 5 * 60));
    // App Attest made a key before the gate failed; it is kept for next time.
    assert_eq!(state.key_id.as_deref(), Some("key1"));
    assert!(!state.registered);
    assert!(matches!(
        run(&mut state, &ids, NOW + 5 * 60, false, &attest, &down),
        Outcome::Failed(_)
    ));
    assert_eq!(
        (state.failures, state.retry_at),
        (2, NOW + 5 * 60 + 10 * 60)
    );

    let gate = FakeGate::default();
    assert_eq!(
        run(&mut state, &ids, NOW + 6 * 60, false, &attest, &gate),
        Outcome::Idle
    );
    assert!(gate.paths().is_empty());
    assert_eq!(
        run(&mut state, &ids, NOW + 6 * 60, true, &attest, &gate),
        Outcome::Vouched
    );
    assert_eq!((state.failures, state.retry_at), (0, 0));
    assert_eq!(*attest.keys.borrow(), 1);
}

#[test]
fn apple_being_unavailable_keeps_the_key_and_other_errors_replace_it() {
    let attest = FakeAttest::default();
    attest
        .attest_errors
        .borrow_mut()
        .extend([AttestError::ServerUnavailable, AttestError::Other]);
    let gate = FakeGate::default();
    let mut state = State::default();
    assert!(matches!(
        run(&mut state, &ids(1), NOW, false, &attest, &gate),
        Outcome::Failed(_)
    ));
    assert_eq!(state.key_id.as_deref(), Some("key1"));
    assert!(matches!(
        {
            let at = state.retry_at;
            run(&mut state, &ids(1), at, false, &attest, &gate)
        },
        Outcome::Failed(_)
    ));
    assert_eq!(state.key_id, None);
    assert!(matches!(
        {
            let at = state.retry_at;
            run(&mut state, &ids(1), at, false, &attest, &gate)
        },
        Outcome::Vouched
    ));
    assert_eq!(state.key_id.as_deref(), Some("key2"));
}

#[test]
fn a_failed_vouch_after_registering_keeps_the_registration() {
    let attest = FakeAttest::default();
    let gate = FakeGate::answering([(200, "registered"), (429, "rate_limited")]);
    let mut state = State::default();
    assert!(matches!(
        run(&mut state, &ids(1), NOW, false, &attest, &gate),
        Outcome::Failed(_)
    ));
    assert!(state.registered);
    assert!(state.vouched.is_empty());
    let next = FakeGate::default();
    assert_eq!(
        {
            let at = state.retry_at;
            run(&mut state, &ids(1), at, false, &attest, &next)
        },
        Outcome::Vouched
    );
    assert_eq!(next.paths(), ["/v1/attest/challenge", "/v1/vouch"]);
}

#[test]
fn the_state_survives_a_save_and_an_unreadable_file_starts_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(STATE_FILE);
    assert_eq!(load(&path), State::default());
    let state = State {
        key_id: Some("a2V5".into()),
        registered: true,
        vouched: vec![HOST_A.into()],
        vouched_at: NOW,
        failures: 2,
        retry_at: NOW + 1,
        rejected: false,
    };
    save(&path, &state).unwrap();
    assert_eq!(load(&path), state);
    std::fs::write(&path, b"{").unwrap();
    assert_eq!(load(&path), State::default());
}

#[test]
fn the_gate_is_reached_only_over_https() {
    let gate = HttpGate::new("http://127.0.0.1:9").unwrap();
    let error = gate.post("/v1/attest/challenge", None).unwrap_err();
    assert!(error.starts_with("could not reach the gate"), "{error}");
}

#[test]
fn the_driver_wakes_for_a_pending_retry_not_only_hourly() {
    let hour = 60 * 60;
    let mut state = State::default();
    assert_eq!(sleep_for(&state, 1_000, hour), hour, "no retry pending");
    state.failed(1_000, backoff(1));
    assert_eq!(sleep_for(&state, 1_000, hour), FIRST_RETRY);
    assert_eq!(sleep_for(&state, 1_000 + FIRST_RETRY - 1, hour), 1);
    assert_eq!(
        sleep_for(&state, 1_000 + FIRST_RETRY, hour),
        hour,
        "due now: the run retried"
    );
    state.failed(1_000, REJECTED_RETRY);
    assert_eq!(
        sleep_for(&state, 1_000, hour),
        hour,
        "a week's wait still checks hourly"
    );
}
