//! One conversation's usage as the phone can show it.
//!
//! Everything here is read from what the paired host already published: the
//! open transcript's `TokenUsage` and the store's known account-limit
//! windows. Nothing in this module asks the host for more, writes a setting,
//! or carries a server error or an account identifier into a label.

use ox_desk_core::{
    host_protocol::Scope,
    runtime::Route,
    usage::{Limits, TokenUsage},
};
use std::collections::BTreeMap;

/// A label stays within one phone line even when the host sent something
/// long. The full values are the numbers beneath it.
pub(crate) const MAX_LABEL_CHARS: usize = 24;

/// The exact conversation a screen was opened for: the pairing, the scope
/// (which carries the route) and the thread. Any of the three changing means
/// the open view describes something else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Binding {
    pairing_id: String,
    scope: Scope,
    thread: String,
}

impl Binding {
    pub(crate) fn new(pairing_id: String, scope: Scope, thread: String) -> Self {
        Self {
            pairing_id,
            scope,
            thread,
        }
    }
    pub(crate) fn thread(&self) -> &str {
        &self.thread
    }
    pub(crate) fn matches(
        &self,
        pairing_id: &str,
        scope: Option<&Scope>,
        thread: Option<&str>,
    ) -> bool {
        self.pairing_id == pairing_id
            && scope == Some(&self.scope)
            && thread == Some(self.thread.as_str())
    }
}

impl From<Binding> for crate::conversation_options::Binding {
    fn from(binding: Binding) -> Self {
        Self::new(binding.pairing_id, binding.scope, Some(binding.thread))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Snapshot {
    pub(crate) tokens: Option<Tokens>,
    pub(crate) limits: Vec<Limit>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tokens {
    pub(crate) total: i64,
    pub(crate) input: i64,
    pub(crate) output: i64,
    pub(crate) context: Option<Context>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Context {
    pub(crate) percent: f64,
    pub(crate) used: i64,
    pub(crate) window: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Limit {
    pub(crate) label: String,
    pub(crate) used_percent: i64,
    pub(crate) resets: Option<String>,
}

impl Snapshot {
    /// The compact line the open conversation offers before this screen is
    /// opened. It carries the same bounded numbers as the detail view.
    pub(crate) fn entry_label(&self) -> String {
        let Some(tokens) = &self.tokens else {
            return "Usage".into();
        };
        match &tokens.context {
            Some(context) => format!(
                "Usage · {} tokens · {:.0}% context",
                compact(tokens.total),
                context.percent
            ),
            None => format!("Usage · {} tokens", compact(tokens.total)),
        }
    }
}

/// Project what the host already reported for the current conversation.
///
/// `now` is epoch seconds, used only to hide a window whose reset is already
/// in the past. Limits are applicable to a Codex subscription route; another
/// route's store does not carry them.
pub(crate) fn read(
    usage: Option<&TokenUsage>,
    route: &Route,
    limits: &BTreeMap<String, Limits>,
    now: i64,
) -> Snapshot {
    let tokens = usage.map(|usage| Tokens {
        total: usage.total.total_tokens.max(0),
        input: usage.total.input_tokens.max(0),
        output: usage.total.output_tokens.max(0),
        context: usage.model_context_window.zip(usage.context_percent()).map(
            |(window, percent)| Context {
                percent: percent.clamp(0., 100.),
                used: usage.last.total_tokens.max(0),
                window,
            },
        ),
    });
    let limits = if !route.is_api()
        && matches!(
            route.runtime,
            ox_desk_core::runtime::Runtime::Codex | ox_desk_core::runtime::Runtime::Claude
        ) {
        known_limits(limits, now)
    } else {
        Vec::new()
    };
    Snapshot { tokens, limits }
}

fn known_limits(limits: &BTreeMap<String, Limits>, now: i64) -> Vec<Limit> {
    let mut rows = Vec::new();
    for bucket in limits.values() {
        // The bucket key is an identifier; only the host's display name is a
        // label. With none, the screen says what the row is, not which
        // account it belongs to.
        let name = bucket
            .limit_name
            .as_deref()
            .map(|name| bounded(name, MAX_LABEL_CHARS))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Account".into());
        for window in bucket.windows() {
            if window.used_percent < 0 {
                continue;
            }
            if window.resets_at.is_some_and(|resets| resets <= now) {
                continue;
            }
            let duration = duration(window.window_duration_mins);
            let label = if duration.is_empty() {
                name.clone()
            } else {
                bounded(&format!("{name} · {duration}"), MAX_LABEL_CHARS)
            };
            rows.push(Limit {
                label,
                used_percent: window.used_percent.min(100),
                resets: window.resets_at.and_then(|resets| reset(resets, now)),
            });
        }
    }
    rows
}

fn duration(minutes: Option<i64>) -> String {
    match minutes {
        Some(minutes) if minutes > 0 && minutes % 1440 == 0 => {
            format!("{}d", minutes / 1440)
        }
        Some(minutes) if minutes > 0 && minutes % 60 == 0 => format!("{}h", minutes / 60),
        Some(minutes) if minutes > 0 => format!("{minutes}m"),
        _ => String::new(),
    }
}

fn reset(resets_at: i64, now: i64) -> Option<String> {
    let seconds = resets_at.saturating_sub(now);
    if resets_at <= now {
        return None;
    }
    if seconds < 60 {
        return Some("Resets in under a minute".into());
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return Some(format!("Resets in {minutes}m"));
    }
    let hours = minutes / 60;
    let rest = minutes % 60;
    if hours < 24 {
        return Some(if rest == 0 {
            format!("Resets in {hours}h")
        } else {
            format!("Resets in {hours}h {rest}m")
        });
    }
    let days = hours / 24;
    if days > 99 {
        return Some("Resets in more than 99 days".into());
    }
    let rest = hours % 24;
    Some(if rest == 0 {
        format!("Resets in {days}d")
    } else {
        format!("Resets in {days}d {rest}h")
    })
}

/// Format a non-negative integer count with ASCII comma thousands separators.
#[allow(dead_code)]
pub(crate) fn format_count(value: i64) -> String {
    let raw = value.max(0).to_string();
    let len = raw.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in raw.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Collapse a host label onto one line and cap it at `max` characters,
/// marking a cut with an ellipsis.
pub(crate) fn bounded(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        text
    } else {
        let mut short: String = text.chars().take(max - 1).collect();
        short.push('…');
        short
    }
}

pub(crate) fn compact(count: i64) -> String {
    let count = count.max(0);
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.)
    } else if count >= 10_000 {
        format!("{:.1}k", count as f64 / 1000.)
    } else {
        count.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        runtime::Runtime,
        usage::{LimitWindow, TokenCounts},
    };

    fn counts(total: i64, input: i64, output: i64) -> TokenCounts {
        TokenCounts {
            total_tokens: total,
            input_tokens: input,
            output_tokens: output,
            cached_input_tokens: 0,
            reasoning_output_tokens: 0,
        }
    }

    fn token_usage(
        total: i64,
        input: i64,
        output: i64,
        last: i64,
        window: Option<i64>,
    ) -> TokenUsage {
        TokenUsage {
            total: counts(total, input, output),
            last: counts(last, 0, 0),
            model_context_window: window,
        }
    }

    fn window(used: i64, resets: Option<i64>, minutes: Option<i64>) -> Limits {
        Limits {
            primary: Some(LimitWindow {
                used_percent: used,
                resets_at: resets,
                window_duration_mins: minutes,
            }),
            secondary: None,
            limit_name: None,
            limit_id: None,
            plan_type: None,
        }
    }

    fn scope() -> Scope {
        Scope {
            project: "/project".into(),
            route: Runtime::Codex.route(None),
        }
    }

    #[test]
    fn a_binding_is_the_pairing_scope_and_thread_it_opened_for() {
        let binding = Binding::new("pair-one".into(), scope(), "thread-one".into());
        assert!(binding.matches("pair-one", Some(&scope()), Some("thread-one")));
        assert!(!binding.matches("pair-two", Some(&scope()), Some("thread-one")));
        assert!(!binding.matches("pair-one", None, Some("thread-one")));
        assert!(!binding.matches("pair-one", Some(&scope()), Some("thread-two")));
        assert!(!binding.matches("pair-one", Some(&scope()), None));
        let other_project = Scope {
            project: "/other".into(),
            route: Runtime::Codex.route(None),
        };
        assert!(!binding.matches("pair-one", Some(&other_project), Some("thread-one")));
        let other_route = Scope {
            project: "/project".into(),
            route: Runtime::Claude.route(None),
        };
        assert!(!binding.matches("pair-one", Some(&other_route), Some("thread-one")));
        assert_eq!(binding.thread(), "thread-one");
    }

    #[test]
    fn transcript_tokens_become_plain_totals_and_context() {
        let usage = token_usage(12_345, 8_000, 4_345, 4_000, Some(128_000));
        let snapshot = read(
            Some(&usage),
            &Route::CODEX_SUBSCRIPTION,
            &BTreeMap::new(),
            100,
        );
        let tokens = snapshot.tokens.as_ref().expect("transcript usage is shown");
        assert_eq!(tokens.total, 12_345);
        assert_eq!(tokens.input, 8_000);
        assert_eq!(tokens.output, 4_345);
        let context = tokens.context.as_ref().expect("a positive window is shown");
        assert!((context.percent - 3.125).abs() < f64::EPSILON);
        assert_eq!(context.used, 4_000);
        assert_eq!(context.window, 128_000);
        assert_eq!(snapshot.limits, Vec::new());
        assert_eq!(snapshot.entry_label(), "Usage · 12.3k tokens · 3% context");
    }

    #[test]
    fn missing_usage_is_a_plain_entry_and_no_detail() {
        let snapshot = read(None, &Route::CODEX_SUBSCRIPTION, &BTreeMap::new(), 100);
        assert_eq!(snapshot.tokens, None);
        assert_eq!(snapshot.limits, Vec::new());
        assert_eq!(snapshot.entry_label(), "Usage");
    }

    #[test]
    fn negative_counts_and_windows_are_not_shown() {
        let usage = token_usage(-5, -1, -2, -2, Some(100));
        let snapshot = read(
            Some(&usage),
            &Route::CODEX_SUBSCRIPTION,
            &BTreeMap::new(),
            100,
        );
        let tokens = snapshot.tokens.as_ref().unwrap();
        assert_eq!((tokens.total, tokens.input, tokens.output), (0, 0, 0));
        let context = tokens.context.as_ref().unwrap();
        assert_eq!(context.percent, 0.);
        assert_eq!(context.used, 0);

        let no_window = token_usage(1, 1, 0, 1, Some(0));
        let snapshot = read(
            Some(&no_window),
            &Route::CODEX_SUBSCRIPTION,
            &BTreeMap::new(),
            100,
        );
        assert_eq!(snapshot.tokens.as_ref().unwrap().context, None);
        assert_eq!(snapshot.entry_label(), "Usage · 1 tokens");
    }

    #[test]
    fn only_known_current_codex_subscription_windows_are_shown() {
        let now = 1_000;
        let limits = BTreeMap::from([(
            "acct_secret_123".to_owned(),
            Limits {
                primary: Some(LimitWindow {
                    used_percent: 91,
                    resets_at: Some(now + 7_200),
                    window_duration_mins: Some(300),
                }),
                secondary: Some(LimitWindow {
                    used_percent: 150,
                    resets_at: Some(now + 7 * 24 * 60 * 60),
                    window_duration_mins: Some(10_080),
                }),
                limit_name: None,
                limit_id: Some("acct_secret_123".into()),
                plan_type: None,
            },
        )]);
        let snapshot = read(None, &Route::CODEX_SUBSCRIPTION, &limits, now);
        assert_eq!(snapshot.limits.len(), 2);
        assert_eq!(snapshot.limits[0].label, "Account · 5h");
        assert_eq!(snapshot.limits[0].used_percent, 91);
        assert_eq!(snapshot.limits[0].resets.as_deref(), Some("Resets in 2h"));
        assert_eq!(snapshot.limits[1].label, "Account · 7d");
        assert_eq!(snapshot.limits[1].used_percent, 100);
        assert!(
            !snapshot
                .limits
                .iter()
                .any(|limit| limit.label.contains("acct_secret_123"))
        );

        // Another route's store does not carry subscription account windows.
        let api = Runtime::Codex.route(Some("fixture".into()));
        assert_eq!(read(None, &api, &limits, now).limits, Vec::new());

        // Claude subscription windows are shown just like Codex subscription windows.
        let claude_sub = Runtime::Claude.route(None);
        assert_eq!(read(None, &claude_sub, &limits, now).limits.len(), 2);

        // A window that already reset is not current.
        let expired = BTreeMap::from([("codex".to_owned(), window(50, Some(now), Some(300)))]);
        assert_eq!(
            read(None, &Route::CODEX_SUBSCRIPTION, &expired, now).limits,
            Vec::new()
        );

        // A negative report is not a percentage.
        let negative =
            BTreeMap::from([("codex".to_owned(), window(-1, Some(now + 60), Some(300)))]);
        assert_eq!(
            read(None, &Route::CODEX_SUBSCRIPTION, &negative, now).limits,
            Vec::new()
        );
    }

    #[test]
    fn host_labels_are_single_line_and_bounded() {
        let name = "a very long account plan name\nwith a second line";
        let limits = BTreeMap::from([(
            "codex".to_owned(),
            Limits {
                primary: Some(LimitWindow {
                    used_percent: 10,
                    resets_at: None,
                    window_duration_mins: Some(60),
                }),
                secondary: None,
                limit_name: Some(name.into()),
                limit_id: Some("codex".into()),
                plan_type: None,
            },
        )]);
        let snapshot = read(None, &Route::CODEX_SUBSCRIPTION, &limits, 100);
        let label = &snapshot.limits[0].label;
        assert!(label.chars().count() <= MAX_LABEL_CHARS, "{label}");
        assert!(!label.contains('\n'));
        assert!(label.starts_with("a very long account"));
        assert!(label.ends_with('…'));
        assert_eq!(snapshot.limits[0].resets, None);
    }

    #[test]
    fn reset_timing_stays_plain_across_ranges() {
        assert_eq!(
            reset(1_030, 1_000).as_deref(),
            Some("Resets in under a minute")
        );
        assert_eq!(reset(1_300, 1_000).as_deref(), Some("Resets in 5m"));
        assert_eq!(reset(8_500, 1_000).as_deref(), Some("Resets in 2h 5m"));
        assert_eq!(reset(9_400, 1_000).as_deref(), Some("Resets in 2h 20m"));
        assert_eq!(
            reset(1_000 + 3 * 86_400 + 4 * 3_600, 1_000).as_deref(),
            Some("Resets in 3d 4h")
        );
        assert_eq!(
            reset(1_000 + 200 * 86_400, 1_000).as_deref(),
            Some("Resets in more than 99 days")
        );
        assert_eq!(reset(1_000, 1_000), None);
        assert_eq!(reset(999, 1_000), None);
    }

    #[test]
    fn compact_counts_match_the_detail_rounding() {
        assert_eq!(compact(-1), "0");
        assert_eq!(compact(999), "999");
        assert_eq!(compact(10_000), "10.0k");
        assert_eq!(compact(12_345), "12.3k");
        assert_eq!(compact(1_000_000), "1.0M");
    }

    #[test]
    fn format_count_adds_thousands_separators() {
        assert_eq!(format_count(-5), "0");
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1_000), "1,000");
        assert_eq!(format_count(1_428_910), "1,428,910");
    }
}
