use super::*;
use crate::{Screen, ghostty};
use std::sync::{Arc, Mutex};

const PASTE: &str = "\x1b[200~";
const END: &str = "\x1b[201~";
const TICK: Duration = Duration::from_millis(1);

/// The corrector with a screen it is fed by hand and a clock it is told.
struct Bench {
    corrector: Corrector,
    screen: Mutex<Screen>,
    now: Instant,
    line_mode: bool,
    outcomes: Arc<Mutex<Vec<ReplaceOutcome>>>,
}

impl Bench {
    fn sized(agent: Agent, size: (u16, u16)) -> Self {
        let bench = Self {
            corrector: Corrector::new(Some(agent)),
            screen: Mutex::new(Screen::with_engine(ghostty::Engine::new(size).unwrap())),
            now: Instant::now(),
            line_mode: false,
            outcomes: Arc::default(),
        };
        bench.show("\x1b[?2004h");
        bench
    }

    fn new() -> Self {
        Self::sized(Agent::Claude, (10, 40))
    }

    fn show(&self, output: &str) {
        self.screen.lock().unwrap().process(output.as_bytes());
    }

    /// Draw a prompt whose text ends at the cursor.
    fn prompt(&self, text: &str) {
        self.show(&format!("\x1b[H\x1b[2J❯\u{a0}{text}"));
    }

    fn queue(&mut self, input: PtyInput) {
        self.corrector.queue.push_back(input);
    }

    /// Everything written until the corrector waits.
    fn written(&mut self) -> String {
        let mut written = Vec::new();
        loop {
            let line_mode = self.line_mode;
            match (self.corrector).advance(self.now, &self.screen, true, || line_mode) {
                Step::Write(bytes) | Step::Correct(bytes) => written.extend(bytes),
                Step::Again => {}
                Step::Rest => return String::from_utf8(written).unwrap(),
            }
        }
    }

    fn keys(&mut self, keys: &str) -> String {
        self.queue(PtyInput::typed(keys.into()));
        self.written()
    }

    /// Type one key at a time, and show the prompt that results.
    fn type_text(&mut self, text: &str) {
        for key in text.chars() {
            assert_eq!(self.keys(&key.to_string()), key.to_string());
        }
        self.prompt(text);
    }

    fn paste(&mut self, text: &str) -> String {
        let modes = self.screen.lock().unwrap().input_modes();
        self.queue(PtyInput::paste(text, modes));
        self.written()
    }

    fn ask(&mut self, old: &str, new: &str, suffix: &str) {
        let outcomes = self.outcomes.clone();
        self.queue(PtyInput::replace(
            old.into(),
            new.into(),
            suffix.into(),
            Box::new(move |outcome| outcomes.lock().unwrap().push(outcome)),
        ));
    }

    fn replace(&mut self, old: &str, new: &str, suffix: &str) -> String {
        self.ask(old, new, suffix);
        self.written()
    }

    fn wait(&mut self, time: Duration) -> String {
        self.now += time;
        self.written()
    }

    fn outcome(&self) -> Option<ReplaceOutcome> {
        self.outcomes.lock().unwrap().pop()
    }

    #[track_caller]
    fn refused(&mut self, old: &str, reason: RefuseReason) {
        assert_eq!(self.replace(old, "the", " "), " ", "{old:?}");
        assert_eq!(self.outcome(), Some(ReplaceOutcome::Refused(reason)));
    }

    /// The screen never agrees, so the wait ends and only the suffix is typed.
    #[track_caller]
    fn times_out(&mut self, old: &str) {
        assert_eq!(self.replace(old, "the", " "), "", "{old:?}");
        assert_eq!(self.wait(SETTLE - TICK), "");
        assert_eq!(self.outcome(), None);
        assert_eq!(self.wait(TICK), " ");
        assert_eq!(
            self.outcome(),
            Some(ReplaceOutcome::Refused(RefuseReason::Timeout))
        );
    }

    #[track_caller]
    fn corrects(&mut self, old: &str, new: &str, suffix: &str) {
        let erased = "\x7f".repeat(old.chars().count());
        let expected = match self.corrector.agent {
            Some(Agent::OpenCode) => erased + new + suffix,
            _ => erased + PASTE + new + suffix + END,
        };
        assert_eq!(self.replace(old, new, suffix), expected);
    }
}

fn record(steps: &[&str]) -> (String, bool, bool) {
    let mut bench = Bench::new();
    for step in steps {
        bench.keys(step);
    }
    let Record {
        text,
        fresh,
        command,
    } = bench.corrector.record;
    (text, fresh, command)
}

#[test]
fn a_word_is_replaced_and_the_change_can_be_undone() {
    let mut bench = Bench::new();
    bench.type_text("please fix teh");
    bench.corrects("teh", "the", " ");
    assert_eq!(bench.outcome(), None, "the prompt has not shown it");
    bench.prompt("please fix the ");
    assert_eq!(bench.written(), "");
    assert_eq!(bench.outcome(), Some(ReplaceOutcome::Applied));
    bench.corrects("the ", "teh ", "");
    bench.prompt("please fix teh ");
    bench.written();
    assert_eq!(bench.outcome(), Some(ReplaceOutcome::Applied));
    // One word late, with the start of the next word.
    bench.keys("bu");
    bench.prompt("please fix teh bu");
    bench.corrects("teh bu", "the bu", "");
    assert_eq!(bench.corrector.record.text, "please fix the bu");
}

#[test]
fn the_record_follows_only_input_whose_effect_is_known() {
    let known = |text: &str, fresh| (text.to_owned(), fresh, false);
    assert_eq!(record(&["a", "b c", "ø"]), known("ab cø", true));
    assert_eq!(record(&["blåx", "\x7f"]), known("blå", true));
    assert_eq!(record(&["abcd", "\x7f\x7f\x7f"]), known("a", true));
    assert_eq!(record(&["日木", "\x7f"]), known("日", true));
    assert_eq!(record(&["abc", "\r"]), known("", true));
    assert_eq!(record(&["abc", "\x1b", "\r", "de"]), known("de", true));
    // Backspace past the record, or over a cluster of several characters.
    assert_eq!(record(&["ab", "\x7f\x7f\x7f"]), known("", false));
    assert_eq!(record(&["a\u{30a}", "\x7f"]), known("", false));
    assert_eq!(record(&["👨‍👩‍👧", "\x7f"]), known("", false));
    for key in [
        "\t",
        "\x1b",
        "\x1b[D",
        "\x1b[A",
        "\x1bOC",
        "\x1b[3~",
        "\x17",
        "\x01",
        "\x03",
        "\x08",
        "\x1bb",
        "\x1b[13;2u",
        "\x1b[I",
        "\x1b[<0;1;1M",
        "\x1b]52;c;\x1b\\",
        "\u{85}",
        "ls\r",
        "\x7fa",
    ] {
        assert_eq!(record(&["abc ", key]), known("", false), "{key:?}");
        assert_eq!(record(&["abc ", key, "de"]), known("de", false), "{key:?}");
    }
    // Bytes the caller cannot explain.
    let mut bench = Bench::new();
    bench.keys("abc");
    bench.queue(PtyInput::other(b"d".to_vec()));
    bench.written();
    assert_eq!(bench.corrector.record.text, "");
    assert!(!bench.corrector.record.fresh);
}

#[test]
fn a_short_single_line_paste_is_typing_only_with_bracketed_paste() {
    let mut bench = Bench::new();
    bench.type_text("say ");
    assert_eq!(bench.paste("hello "), format!("{PASTE}hello {END}"));
    assert_eq!(bench.corrector.record.text, "say hello ");
    for text in ["two\nlines", "tab\there", &"x".repeat(257)] {
        let mut bench = Bench::new();
        bench.keys("a");
        bench.paste(text);
        assert_eq!(bench.corrector.record.text, "", "{text:?}");
        assert!(matches!(bench.corrector.turn, Turn::Idle));
    }
    let mut bench = Bench::new();
    bench.keys("a");
    bench.show("\x1b[?2004l");
    assert_eq!(bench.paste("hello"), "hello");
    assert_eq!(bench.corrector.record.text, "");
}

#[test]
fn the_record_keeps_the_last_characters_and_forgets_where_it_began() {
    let mut bench = Bench::new();
    bench.keys(&"å".repeat(record::MAX_RECORD));
    assert!(bench.corrector.record.fresh);
    bench.keys("bc");
    let Record { text, fresh, .. } = &bench.corrector.record;
    assert_eq!(text.chars().count(), record::MAX_RECORD);
    assert!(text.ends_with("åbc") && !fresh);
}

#[test]
fn each_rule_refuses_alone() {
    // 1. Not an agent.
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.corrector.agent = None;
    bench.refused("teh", RefuseReason::Unsupported);
    // 2. No bracketed paste, or a program that reads whole lines.
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.show("\x1b[?2004l");
    bench.refused("teh", RefuseReason::Mode);
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.line_mode = true;
    bench.refused("teh", RefuseReason::Mode);
    // 4. Not what was typed last, or not a whole word in the record.
    for (typed, old) in [
        ("fix teh", "hte"),
        ("fix teh ", "teh"),
        ("src.teh", "teh"),
        ("look @teh", "teh"),
        ("ateh", "teh"),
    ] {
        let mut bench = Bench::new();
        bench.type_text(typed);
        bench.refused(old, RefuseReason::Record);
    }
    // A cursor key leaves no boundary in the record, whatever the screen shows.
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.keys("\x1b[D");
    bench.keys("teh");
    bench.prompt("fix teh");
    bench.refused("teh", RefuseReason::Record);
    // 5. Not a plain word.
    for old in [
        "t3h",
        "teh.rs",
        "a/b",
        "@teh",
        "--teh",
        " teh",
        "a\u{30a}r",
        "'",
        "teh a\u{30a}",
    ] {
        let mut bench = Bench::new();
        bench.type_text(&format!("fix {old}"));
        bench.refused(old, RefuseReason::Word);
    }
    // 6. A slash or shell command, also when only its start was forgotten.
    for typed in ["/hlep teh", "!gti teh"] {
        let mut bench = Bench::new();
        bench.type_text(typed);
        bench.refused("teh", RefuseReason::Command);
        bench.keys("\x15");
        bench.type_text("fix teh");
        bench.refused("teh", RefuseReason::Command);
        bench.keys("\r");
        bench.type_text("fix teh");
        bench.corrects("teh", "the", " ");
    }
    let mut bench = Bench::new();
    bench.keys("\x1b[A");
    bench.keys(" fix teh");
    bench.prompt("/model fix teh");
    bench.refused("teh", RefuseReason::Command);
}

#[test]
fn a_command_character_that_was_erased_does_not_count() {
    let mut bench = Bench::new();
    bench.keys("/");
    bench.keys("\x7f");
    bench.type_text("fix teh");
    bench.corrects("teh", "the", " ");
}

#[test]
fn sizes_and_control_characters_are_checked_before_anything_is_written() {
    let long = "x".repeat(65);
    for (old, new, suffix, typed) in [
        ("", "the", " ", " "),
        (long.as_str(), "the", " ", " "),
        ("teh", "", " ", " "),
        ("teh", long.as_str(), " ", " "),
        ("teh", "th\re", " ", " "),
        ("teh", "\x1b[201~", "", ""),
        ("teh", "the", "  ", ""),
        ("teh", "the", "\r", ""),
        ("teh", "the", "\x1b", ""),
    ] {
        let mut bench = Bench::new();
        bench.type_text("fix teh");
        assert_eq!(bench.replace(old, new, suffix), typed);
        assert_eq!(
            bench.outcome(),
            Some(ReplaceOutcome::Refused(RefuseReason::Bounds))
        );
    }
    let mut bench = Bench::sized(Agent::Claude, (10, 80));
    let word = "å".repeat(64);
    bench.type_text(&word);
    bench.corrects(&word, &"ø".repeat(64), "");
}

#[test]
fn the_screen_has_to_agree_with_the_record() {
    // 7. A redraw is not finished.
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.show("\x1b[?2026h");
    assert_eq!(bench.replace("teh", "the", " "), "");
    bench.show("\x1b[?2026l");
    assert_eq!(bench.written(), format!("\x7f\x7f\x7f{PASTE}the {END}"));
    // 8. The view is scrolled away from the cursor.
    let mut bench = Bench::new();
    bench.show(&"line\r\n".repeat(30));
    for key in ["fix ", "teh"] {
        bench.keys(key);
    }
    bench.show("❯ fix teh");
    let _ = bench.screen.lock().unwrap().scroll_viewport(-20);
    bench.times_out("teh");
    // 9. A letter under the cursor.
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.show("ory\x1b[3D");
    bench.times_out("teh");
    // 10. The program does not show what was typed.
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.prompt("fax teh");
    bench.times_out("teh");
    // 11. No prompt marker, or one that belongs to a menu.
    for screen in ["> fix teh", " ❯ fix teh", "search: fix teh", "▌ fix teh"] {
        let mut bench = Bench::new();
        bench.type_text("fix teh");
        bench.show(&format!("\x1b[H\x1b[2J{screen}"));
        bench.times_out("teh");
    }
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.show("\x1b[H\x1b[2J❯ /resume\r\n│ fix teh");
    bench.times_out("teh");
    // The first word needs a blank or the marker before it on the screen.
    let mut bench = Bench::new();
    bench.type_text("teh");
    bench.prompt("xteh");
    bench.times_out("teh");
}

/// Types `typed` while the program shows only `shown`.
fn dropped(agent: Agent, typed: &str, shown: &str) -> Bench {
    let mut bench = Bench::sized(agent, (10, 60));
    for key in typed.chars() {
        bench.keys(&key.to_string());
    }
    bench.show(&match agent {
        Agent::Claude => format!("\x1b[H\x1b[2J❯\u{a0}{shown}"),
        Agent::Codex => format!("\x1b[H\x1b[2J› {shown}"),
        Agent::OpenCode => format!("\x1b[H\x1b[2J  ┃\r\n  ┃  {shown}"),
    });
    bench
}

#[test]
fn a_dropped_key_leaves_the_text_as_it_is() {
    for agent in [Agent::Claude, Agent::Codex, Agent::OpenCode] {
        for (typed, shown, old) in [
            // A blank inside the word's tail, before the word and behind it.
            ("fix teh bu", "fix tehbu", "teh bu"),
            ("fix teh", "fixteh", "teh"),
            ("fix teh ", "fix teh", "teh "),
            // One of two blanks.
            ("fix teh  bu", "fix teh bu", "teh  bu"),
            ("fix teh  ", "fix teh ", "teh  "),
            // A key a menu took, further back than the least that is compared.
            (
                "fix teh 1internationalization",
                "fix teh internationalization",
                "teh 1internationalization",
            ),
            (
                "fix teh internationalization",
                "fix tehinternationalization",
                "teh internationalization",
            ),
            // More on the screen than was typed.
            ("fix teh bu", "fix teh  bu", "teh bu"),
            ("fix teh bu", "fix te h bu", "teh bu"),
        ] {
            dropped(agent, typed, shown).times_out(old);
        }
        // What was typed before the word is not erased.
        dropped(
            agent,
            "1 fix a long sentence with teh",
            "fix a long sentence with teh",
        )
        .corrects("teh", "the", " ");
        // Blanks that all show are counted.
        dropped(agent, "fix teh  bu", "fix teh  bu").corrects("teh  bu", "the  bu", "");
        dropped(agent, "fix  teh", "fix  teh").corrects("teh", "the", " ");
    }
}

#[test]
fn undo_checks_the_whole_text_too() {
    let mut bench = Bench::new();
    bench.type_text("fix teh ");
    bench.corrects("teh ", "the ", "");
    bench.prompt("fix the ");
    bench.written();
    assert_eq!(bench.outcome(), Some(ReplaceOutcome::Applied));
    // A menu takes the first key of the next word, and its blank is lost.
    for key in "1internationalization".chars() {
        bench.keys(&key.to_string());
    }
    bench.prompt("fix the internationalization");
    bench.times_out("the 1internationalization");
    assert_eq!(
        bench.corrector.record.text,
        "fix the 1internationalization "
    );
}

#[test]
fn a_new_row_hides_at_most_one_blank() {
    let rows = "\x1b[H\x1b[2J❯ fix teh\r\n  bu";
    let mut bench = Bench::new();
    bench.type_text("fix teh bu");
    bench.show(rows);
    bench.corrects("teh bu", "the bu", "");
    let mut bench = Bench::new();
    bench.type_text("fix teh  bu");
    bench.show(rows);
    bench.times_out("teh  bu");
    // The cursor alone on the next row.
    for (typed, fits) in [("fix teh", true), ("fix teh ", true), ("fix teh  ", false)] {
        let mut bench = Bench::new();
        bench.type_text(typed);
        bench.show("\x1b[H\x1b[2J❯ fix teh\r\n  ");
        let old = &typed[4..];
        if fits {
            bench.corrects(old, "the", "");
        } else {
            bench.times_out(old);
        }
    }
}

#[test]
fn a_change_is_confirmed_only_when_all_of_it_shows() {
    let mut bench = Bench::new();
    bench.type_text("fix teh bu");
    bench.corrects("teh bu", "the bu", "");
    bench.prompt("fix thebu");
    bench.wait(SETTLE - TICK);
    assert_eq!(bench.outcome(), None);
    bench.wait(TICK);
    assert_eq!(bench.outcome(), Some(ReplaceOutcome::Unconfirmed));
}

#[test]
fn a_blank_at_the_edge_of_opencodes_box_is_confirmed_but_not_erased() {
    let mut bench = Bench::sized(Agent::OpenCode, (10, 40));
    for key in "teh".chars() {
        bench.keys(&key.to_string());
    }
    bench.show("\x1b[H\x1b[2J ┃  teh");
    bench.corrects("teh", "the", " ");
    // The cursor cannot move past the edge, so the blank does not show.
    bench.show("\x1b[H\x1b[2J ┃  the");
    bench.written();
    assert_eq!(bench.outcome(), Some(ReplaceOutcome::Applied));
    bench.times_out("the ");
}

#[test]
fn a_first_word_and_a_hidden_cursor_are_fine() {
    let mut bench = Bench::new();
    bench.type_text("teh");
    bench.show("\x1b[?25l");
    bench.corrects("teh", "the", " ");
    let mut bench = Bench::new();
    bench.type_text("teh");
    bench.show("\x1b[H\x1b[2J❯teh");
    bench.corrects("teh", "the", "");
}

#[test]
fn a_timeout_pauses_corrections_until_return() {
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.prompt("something else");
    bench.times_out("teh");
    bench.type_text("fix teh ");
    bench.keys("teh");
    bench.refused("teh", RefuseReason::Paused);
    bench.keys("\r");
    bench.type_text("fix teh");
    bench.corrects("teh", "the", " ");
}

#[test]
fn wrapping_and_wide_characters_do_not_hide_the_word() {
    for agent in [Agent::Claude, Agent::Codex, Agent::OpenCode] {
        let (first, next) = match agent {
            Agent::Claude => ("❯\u{a0}", "  "),
            Agent::Codex => ("› ", "  "),
            Agent::OpenCode => ("  ┃  ", "  ┃  "),
        };
        for before in 0..60 {
            // The program breaks its text at a width of its own, inside words too.
            let typed: String = "abc ".chars().cycle().take(before).collect();
            let typed = format!("{} teh", typed.trim_end());
            let typed = typed.trim_start();
            let mut bench = Bench::sized(agent, (12, 30));
            for key in typed.chars() {
                bench.keys(&key.to_string());
            }
            let text: Vec<_> = typed.chars().collect();
            let rows: Vec<String> = text.chunks(24).map(|row| row.iter().collect()).collect();
            let mut screen = String::from("\x1b[H\x1b[2J");
            if agent == Agent::OpenCode {
                screen += "  ┃\r\n";
            }
            for (index, row) in rows.iter().enumerate() {
                let lead = if index == 0 { first } else { next };
                let end = if index + 1 == rows.len() { "" } else { "\r\n" };
                screen += &format!("{lead}{row}{end}");
            }
            bench.show(&screen);
            bench.corrects("teh", "the", " ");
        }
    }
    for typed in ["日本 teh", "ok 👍 teh", "👨‍👩‍👧 teh", "en stor blabær"] {
        let mut bench = Bench::new();
        bench.type_text(typed);
        let word = typed.rsplit(' ').next().unwrap();
        bench.corrects(word, "ord", "");
    }
}

#[test]
fn a_prompt_longer_than_the_rows_read_is_left_alone() {
    let mut bench = Bench::sized(Agent::Claude, (12, 30));
    for key in "x fix teh".chars() {
        bench.keys(&key.to_string());
    }
    bench.show("\x1b[H\x1b[2J❯ x\r\n  x\r\n  x\r\n  x\r\n  x\r\n  x\r\n  x fix teh");
    bench.times_out("teh");
}

#[test]
fn opencode_names_the_shell_mode_that_hides_its_mark() {
    let screen =
        |label: &str| format!("\x1b[H\x1b[2J ┃\r\n ┃  git teh\r\n ┃\r\n ┃  {label}\x1b[2;12H");
    for (label, allowed) in [("Build · Demo", true), ("Shell", false)] {
        let mut bench = Bench::sized(Agent::OpenCode, (10, 40));
        // The start of the prompt was forgotten.
        bench.keys("\x1b[C");
        for key in " teh".chars() {
            bench.keys(&key.to_string());
        }
        bench.show(&screen(label));
        if allowed {
            bench.corrects("teh", "the", " ");
        } else {
            bench.refused("teh", RefuseReason::Command);
        }
    }
}

#[test]
fn typed_input_waits_behind_a_correction_in_order() {
    let mut bench = Bench::new();
    bench.keys("fix ");
    bench.keys("teh");
    bench.ask("teh", "the", " ");
    bench.queue(PtyInput::typed("n".into()));
    bench.queue(PtyInput::typed("\r".into()));
    assert_eq!(bench.written(), "", "the word is not on the screen");
    bench.prompt("fix teh");
    assert_eq!(bench.written(), format!("\x7f\x7f\x7f{PASTE}the {END}"));
    assert_eq!(
        bench.wait(SETTLE - TICK),
        "",
        "the new word is not on the screen"
    );
    bench.prompt("fix the ");
    assert_eq!(bench.written(), "n\r");
    assert_eq!(bench.outcome(), Some(ReplaceOutcome::Applied));
}

#[test]
fn opencode_gets_keys_because_it_puts_later_keys_before_a_paste() {
    let mut bench = Bench::sized(Agent::OpenCode, (10, 40));
    for key in "teh".chars() {
        bench.keys(&key.to_string());
    }
    bench.show("\x1b[H\x1b[2J ┃  teh");
    assert_eq!(bench.replace("teh", "the", " "), "\x7f\x7f\x7fthe ");
}

#[test]
fn an_unseen_correction_is_unconfirmed_and_clears_the_record() {
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.corrects("teh", "the", " ");
    bench.queue(PtyInput::typed("n".into()));
    assert_eq!(bench.wait(TICK), "");
    assert_eq!(bench.wait(SETTLE), "n");
    assert_eq!(bench.outcome(), Some(ReplaceOutcome::Unconfirmed));
    assert_eq!(bench.corrector.record.text, "n");
    assert!(!bench.corrector.record.fresh);
}

#[test]
fn a_change_of_blanks_alone_waits_for_the_screen_too() {
    let mut bench = Bench::new();
    bench.type_text("alot");
    bench.corrects("alot", "a lot", "");
    assert_eq!(bench.written(), "");
    assert_eq!(bench.outcome(), None);
    bench.prompt("a lot");
    bench.written();
    assert_eq!(bench.outcome(), Some(ReplaceOutcome::Applied));
}

#[test]
fn an_esc_or_ctrl_key_ends_a_wait_and_keeps_its_place() {
    for key in ["\x1b", "\x03", "\x1b[27u", "\x1b[99;5u"] {
        let mut bench = Bench::new();
        for typed in ["fix ", "teh"] {
            bench.keys(typed);
        }
        bench.ask("teh", "the", " ");
        assert_eq!(bench.written(), "");
        bench.queue(PtyInput::typed("n".into()));
        assert_eq!(bench.written(), "");
        assert_eq!(bench.keys(key), format!(" n{key}"));
        assert_eq!(
            bench.outcome(),
            Some(ReplaceOutcome::Refused(RefuseReason::Interrupted))
        );

        let mut bench = Bench::new();
        bench.type_text("fix teh");
        bench.corrects("teh", "the", " ");
        assert_eq!(bench.keys(key), key);
        assert_eq!(bench.outcome(), Some(ReplaceOutcome::Unconfirmed));
    }
    // Arrows, Tab and Return wait their turn.
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.corrects("teh", "the", " ");
    for key in ["\x1b[D", "\t", "\r"] {
        assert_eq!(bench.keys(key), "");
    }
}

#[test]
fn a_typed_paste_holds_later_keys_until_it_shows() {
    let mut bench = Bench::new();
    bench.prompt("");
    assert_eq!(bench.paste("hello "), format!("{PASTE}hello {END}"));
    assert_eq!(bench.keys("x"), "");
    bench.prompt("hello ");
    assert_eq!(bench.written(), "x");
    // A menu that ignores it only delays the next key.
    bench.show("\x1b[H\x1b[2J ❯ 1. Yes");
    bench.paste("yes ");
    assert_eq!(bench.keys("1"), "");
    assert_eq!(bench.wait(SETTLE), "1");
    // The menu took those keys. Pastes after it are held only until they show.
    bench.prompt("hello x");
    bench.paste(" and");
    assert_eq!(bench.keys("y"), "");
    assert_eq!(
        bench.wait(SETTLE),
        "y",
        "the record still has the menu's key"
    );
    bench.prompt("hello x andy");
    for (word, screen) in [
        (" more ", "hello x andy more "),
        ("words", "hello x andy more words"),
    ] {
        bench.paste(word);
        assert_eq!(bench.keys("z"), "");
        bench.keys("\x7f");
        bench.prompt(screen);
        assert_eq!(bench.written(), "z\x7f", "{word:?} shows");
    }
    // Programs that are not agents are not held.
    let mut bench = Bench::new();
    bench.corrector.agent = None;
    bench.paste("hello ");
    assert_eq!(bench.keys("x"), "x");
    assert_eq!(bench.corrector.record.text, "", "nothing is recorded");
}

#[test]
fn a_key_from_another_client_is_part_of_the_same_record() {
    let mut bench = Bench::new();
    bench.type_text("fix teh");
    // The other client's key is queued before the request and not shown yet.
    bench.queue(PtyInput::typed("x".into()));
    bench.ask("teh", "the", " ");
    assert_eq!(bench.written(), "x ");
    assert_eq!(
        bench.outcome(),
        Some(ReplaceOutcome::Refused(RefuseReason::Record))
    );
}

#[test]
fn a_terminal_that_ends_answers_what_was_asked() {
    let mut bench = Bench::new();
    bench.keys("fix ");
    bench.keys("teh");
    bench.replace("teh", "the", " ");
    bench.ask("teh", "the", " ");
    bench.corrector.clear();
    let ended = ReplaceOutcome::Refused(RefuseReason::Ended);
    assert_eq!(*bench.outcomes.lock().unwrap(), [ended, ended]);

    let mut bench = Bench::new();
    bench.type_text("fix teh");
    bench.corrects("teh", "the", " ");
    bench.corrector.clear();
    assert_eq!(bench.outcome(), Some(ReplaceOutcome::Unconfirmed));
}
