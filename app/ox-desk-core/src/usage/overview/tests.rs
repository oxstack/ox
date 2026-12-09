use super::*;
use crate::usage::reported::{ClaudeLimit, Observation, ReportedLimits, Reporter, WorkerReport};
use crate::{runtime::Runtime, usage::Limits};
use serde_json::json;

/// 2026-12-09T08:14:00Z, when the fixture's answer was read.
const NOW: i64 = 1_796_804_040;

#[test]
fn rfc3339_times_become_unix_seconds() {
    assert_eq!(parse_rfc3339("2026-12-12T21:51:23Z"), Some(1_797_112_283));
    assert_eq!(
        parse_rfc3339("2026-12-09T11:02:10.250Z"),
        Some(1_796_814_130)
    );
    assert_eq!(
        parse_rfc3339("2026-12-09T12:02:10+01:00"),
        Some(1_796_814_130)
    );
    assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_rfc3339("2026-12-09"), None);
    assert_eq!(parse_rfc3339("2026-13-09T00:00:00Z"), None);
    assert_eq!(parse_rfc3339("not a time"), None);
}

#[test]
fn antigravity_groups_become_session_and_weekly_windows() {
    let buckets = antigravity_windows(include_bytes!("agy_usage.json")).unwrap();
    let windows: Vec<_> = buckets.values().flatten().collect();
    assert_eq!(windows.len(), 4);
    let gemini_session = &buckets["Gemini:5h"][0];
    assert_eq!(gemini_session.used_percent, Some(2));
    assert_eq!(gemini_session.window_mins, Some(300));
    assert_eq!(gemini_session.scope.as_deref(), Some("Gemini"));
    assert_eq!(gemini_session.resets_at, Some(1_796_814_130));
    let gemini_week = &buckets["Gemini:weekly"][0];
    assert_eq!(gemini_week.used_percent, Some(59));
    assert_eq!(gemini_week.window_mins, Some(7 * 1440));
    // A bucket Google reports as untouched names the epoch as its reset.
    let untouched = &buckets["Claude and GPT:5h"][0];
    assert_eq!(untouched.used_percent, Some(0));
    assert_eq!(untouched.resets_at, None);
}

#[test]
fn antigravity_failures_say_what_to_do() {
    let auth = br#"{"status":"ERROR","error":"Authentication required. Please sign in."}"#;
    assert!(antigravity_windows(auth).unwrap_err().contains("run `agy`"));
    let other = br#"{"status":"ERROR","error":"boom"}"#;
    assert_eq!(
        antigravity_windows(other).unwrap_err(),
        "Antigravity did not report its usage."
    );
    assert!(antigravity_windows(b"not json").is_err());
    assert!(antigravity_windows(br#"{"status":"SUCCESS"}"#).is_err());
}

#[test]
fn the_view_shows_plan_bars_and_time_to_reset_like_the_panel() {
    let mut book = ReportedLimits::default();
    book.replace(
        "agy",
        None,
        Observation::complete(
            1,
            antigravity_windows(include_bytes!("agy_usage.json")).unwrap(),
        ),
    );
    let usage = book.overview(&["agy"]);
    let agy = &view(&usage, NOW)[0];
    assert_eq!(agy.title, "Antigravity");
    assert_eq!(agy.plan, None);
    assert_eq!(agy.status, "Updated just now");
    let labels: Vec<_> = agy.windows.iter().map(|w| w.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "Session · 5h · Claude and GPT",
            "Session · 5h · Gemini",
            "Weekly · Claude and GPT",
            "Weekly · Gemini",
        ]
    );
    let session = &agy.windows[1];
    assert_eq!(session.amount, "2%");
    assert_eq!(session.fraction, Some(0.02));
    assert_eq!(session.reset, "Resets in 2h 48m");
    assert_eq!(agy.windows[3].reset, "Resets in 3d 13h");
    assert_eq!(agy.windows[0].reset, "Reset time not reported");
}

fn claude_book() -> ReportedLimits {
    let mut book = ReportedLimits::default();
    let id = Reporter::verified(Some("fixture@example.invalid"), None, None);
    let route = Runtime::Claude.route(None);
    book.record(
        &route,
        WorkerReport::select_plan(id, Some(claude_plan_name("Claude Max"))),
    );
    for (kind, used, status) in [
        ("seven_day", Some(0.65), "allowed"),
        ("seven_day_opus", None, "rejected"),
    ] {
        let info: ClaudeLimit = serde_json::from_value(json!({
            "status": status,
            "rateLimitType": kind,
            "utilization": used,
            "resetsAt": NOW + 19 * 3600 + 46 * 60,
        }))
        .unwrap();
        book.record(&route, WorkerReport::windows(id, Observation::claude(info)));
    }
    book
}

#[test]
fn claude_limits_from_session_events_keep_their_plan_and_scope() {
    let usage = claude_book().overview(&["codex", "claude"]);
    let shown = view(&usage, NOW);
    // An installed harness that reported nothing is listed, honestly.
    assert_eq!(shown[0].title, "Codex");
    assert!(shown[0].windows.is_empty());
    assert_eq!(shown[0].status, "Not reported yet · refresh to ask");
    let claude = &shown[1];
    assert_eq!(claude.title, "Claude");
    assert_eq!(claude.plan.as_deref(), Some("Max"));
    assert_eq!(claude.windows[0].label, "Weekly");
    assert_eq!(claude.windows[0].amount, "65%");
    assert_eq!(claude.windows[0].reset, "Resets in 19h 46m");
    assert!(!claude.windows[0].warn);
    assert_eq!(claude.windows[1].label, "Weekly · Opus");
    assert_eq!(claude.windows[1].amount, "Limit reached");
    assert_eq!(claude.windows[1].fraction, Some(1.));
    assert!(claude.windows[1].warn);
    assert_eq!(
        headline(&usage, NOW),
        Some(("Claude".into(), "Weekly · Opus".into(), 100))
    );
}

#[test]
fn old_and_reset_reports_are_shown_as_such() {
    let mut usage = claude_book().overview(&["claude"]);
    let observed = usage.accounts[0].observed_at.unwrap();
    let later = observed + 20 * 3600;
    let claude = &view(&usage, later)[0];
    assert_eq!(claude.status, "Updated 20 h ago");
    assert!(claude.stale);
    assert_eq!(claude.windows[0].amount, "—");
    assert_eq!(claude.windows[0].fraction, None);
    assert_eq!(claude.windows[0].reset, "Reset since the last report");
    assert_eq!(
        headline(&usage, later),
        None,
        "a reset window is not current"
    );

    usage.accounts[0].problem = Some("Claude Code could not be asked.".into());
    let claude = &view(&usage, observed)[0];
    assert_eq!(
        claude.status,
        "Claude Code could not be asked. Showing the last report."
    );
    assert!(claude.stale);
}

#[test]
fn claude_window_kinds_name_their_span_and_scope() {
    assert_eq!(claude_window("five_hour"), (Some(300), None));
    assert_eq!(claude_window("seven_day"), (Some(10080), None));
    assert_eq!(
        claude_window("seven_day_opus"),
        (Some(10080), Some("Opus".into()))
    );
    assert_eq!(
        claude_window("seven_day_oauth_apps"),
        (Some(10080), Some("Apps".into()))
    );
    assert_eq!(claude_window("overage"), (None, Some("Extra usage".into())));
}

#[test]
fn plan_names_match_the_stock_clients() {
    assert_eq!(codex_plan_name("promax"), "Pro 500");
    assert_eq!(codex_plan_name("pro"), "Pro 200");
    assert_eq!(codex_plan_name("new_plan"), "new plan");
    assert_eq!(claude_plan_name("Claude Max"), "Max");
    assert_eq!(claude_plan_name("max"), "Max");
}

#[test]
fn codex_session_reads_carry_the_plan_into_the_book() {
    let mut book = ReportedLimits::default();
    let id = Reporter::verified(Some("fixture@example.invalid"), None, None);
    let route = crate::runtime::Route::CODEX_SUBSCRIPTION;
    book.record(&route, WorkerReport::select(id));
    let limits: Limits = serde_json::from_value(json!({
        "limitId": "codex",
        "planType": "promax",
        "primary": {"usedPercent": 88, "windowDurationMins": 10080, "resetsAt": NOW + 60},
    }))
    .unwrap();
    let key = "codex".to_owned();
    book.record(
        &route,
        WorkerReport::windows(
            id,
            Observation::codex(1, false, std::iter::once((&key, &limits)), None),
        ),
    );
    let usage = book.overview(&[]);
    assert_eq!(usage.accounts[0].plan.as_deref(), Some("Pro 500"));
    // The bare windows an older client reads are unchanged.
    assert_eq!(book.current(NOW)["codex"][0].label, "codex 7d");
}

#[test]
fn an_older_host_still_gives_an_overview_of_its_windows() {
    let limits = BTreeMap::from([(
        "codex".to_owned(),
        vec![ReportedWindow {
            label: "codex 7d".into(),
            used_percent: Some(88),
            status: None,
            resets_at: Some(NOW + 3600),
            observed_at: NOW - 300,
            window_mins: None,
            scope: None,
        }],
    )]);
    let usage = from_limits(&limits);
    let codex = &view(&usage, NOW)[0];
    assert_eq!(codex.title, "Codex");
    assert_eq!(codex.windows[0].label, "Codex 7d");
    assert_eq!(codex.windows[0].amount, "88%");
    assert_eq!(codex.status, "Updated 5 min ago");
}

#[test]
fn the_wire_form_is_tolerant_in_both_directions() {
    let usage = claude_book().overview(&["claude"]);
    let value = serde_json::to_value(&usage).unwrap();
    assert_eq!(
        serde_json::from_value::<SubscriptionUsage>(value).unwrap(),
        usage
    );
    // A newer host may add fields; an older one omits the optional ones.
    let newer: SubscriptionUsage = serde_json::from_value(json!({"accounts":[{
        "harness":"grok","windows":[{"label":"weekly","used_percent":10,"status":null,
        "resets_at":null,"observed_at":1,"future":true}],"future":1}]}))
    .unwrap();
    assert_eq!(view(&newer, NOW)[0].title, "Grok");
}

#[test]
fn durations_read_like_the_panel() {
    assert_eq!(span(30), "under a minute");
    assert_eq!(span(45 * 60), "45m");
    assert_eq!(span(2 * 3600 + 48 * 60 + 10), "2h 48m");
    assert_eq!(span(5 * 3600), "5h");
    assert_eq!(span(3 * 86_400 + 13 * 3600 + 37 * 60), "3d 13h");
    assert_eq!(span(200 * 86_400), "more than 99 days");
    assert_eq!(ago(5), "just now");
    assert_eq!(ago(300), "5 min ago");
    assert_eq!(ago(2 * 86_400), "2 d ago");
}
