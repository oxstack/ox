//! A fix for the word typed last in an agent's prompt, offered as a chip.
//!
//! The phone's own spell checker is asked about one finished word at a time.
//! Nothing changes until the user taps the chip, and the host then changes the
//! word only when it can prove which one that is.
use ox_host_web::terminal_protocol::{Input, ReplaceOutcome, TerminalKey};

#[path = "../../common/terminal_record.rs"]
mod record;
use record::{MAX_TYPED_PASTE, MAX_WORD, Record};

/// Whether fixes are offered. An unknown choice, such as one from a newer OX,
/// means no.
pub(crate) fn suggests(saved: &str) -> bool {
    saved.trim() == "suggest"
}

pub(crate) fn choice(suggest: bool) -> &'static str {
    if suggest { "suggest" } else { "off" }
}

/// Room for the words the user ignored. The oldest make way for new ones.
pub(crate) const IGNORED_CAPACITY: usize = 8 << 10;

pub(crate) fn parse_ignored(saved: &str) -> Vec<String> {
    (saved.lines().map(str::trim))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A word to put before the phone's spell checker.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Check {
    pub(crate) id: u64,
    pub(crate) word: String,
}

/// What the chip shows. Tapping it changes `word` into `instead`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Chip<'a> {
    pub(crate) word: &'a str,
    pub(crate) instead: &'a str,
    pub(crate) undo: bool,
    /// False while the host has yet to answer.
    pub(crate) ready: bool,
}

impl Chip<'_> {
    pub(crate) fn label(&self) -> String {
        let action = if self.undo { "Undo. " } else { "" };
        format!("{action}Replace {} with {}", self.word, self.instead)
    }

    /// The word as the user typed it.
    pub(crate) fn typed(&self) -> &str {
        if self.undo { self.instead } else { self.word }
    }
}

struct Offer {
    id: u64,
    /// The word in the prompt.
    word: String,
    /// `None` until the spell checker has answered.
    instead: Option<String>,
    undo: bool,
    /// Everything typed since the word began.
    tail: String,
}

/// A change the host has yet to answer.
struct Sent {
    id: u64,
    word: String,
    instead: String,
    undo: bool,
    old: String,
    new: String,
    /// What was typed since.
    after: String,
    /// Another word ended since, so there is nothing left to undo.
    over: bool,
    /// The record still leads up to this change.
    known: bool,
}

pub(crate) struct Spelling {
    /// This phone's own typing, by the host's rules. It stays on the phone,
    /// is never logged, and is kept only while fixes are offered.
    record: Record,
    /// The host refused a change, so nothing is offered until Return.
    paused: bool,
    offer: Option<Offer>,
    asked: Option<Check>,
    sent: Option<Sent>,
    ids: u64,
}

/// The characters after which a word is complete.
fn ends_word(character: char) -> bool {
    character.is_whitespace() || matches!(character, '.' | ',' | '?' | '!')
}

fn in_word(character: char) -> bool {
    character.is_alphabetic() || matches!(character, '\'' | '’')
}

/// How often `word` stands in `text` by itself, in any case.
fn count(text: &str, word: &str) -> usize {
    text.split(|character| !in_word(character))
        .filter(|found| found.to_lowercase() == word)
        .count()
}

/// Whether the host could change `fix` back, which undo asks for.
fn reversible(fix: &str) -> bool {
    let mut record = Record::new();
    record.append(fix);
    record.admits(fix).is_ok()
        && fix.starts_with(char::is_alphabetic)
        && fix.ends_with(char::is_alphabetic)
        && (fix.chars()).all(|character| in_word(character) || character == ' ')
}

impl Spelling {
    pub(crate) fn new() -> Self {
        let mut record = Record::new();
        // The prompt of a program that was not started here can hold text.
        record.forget();
        Self {
            record,
            paused: false,
            offer: None,
            asked: None,
            sent: None,
            ids: 0,
        }
    }

    /// Another connection or session: answers to earlier changes are lost.
    pub(crate) fn reset(&mut self) {
        let ids = self.ids;
        *self = Self::new();
        self.ids = ids;
    }

    /// What stands before the cursor is no longer known.
    pub(crate) fn forget(&mut self) {
        self.record.forget();
        self.offer = None;
        self.asked = None;
        if let Some(sent) = &mut self.sent {
            sent.known = false;
        }
    }

    /// Follow what this phone sent to the program, as the host does.
    pub(crate) fn follow(&mut self, input: &Input, bracketed_paste: bool) {
        match input {
            Input::Keys { text } if text == "\r" => self.submitted(),
            Input::Keys { text } if !text.contains(char::is_control) => self.typed(text),
            Input::Key { event } => self.key(event),
            Input::KeySequence { events } => events.iter().for_each(|event| self.key(event)),
            Input::Paste { text }
                if bracketed_paste
                    && text.len() <= MAX_TYPED_PASTE
                    && !text.contains(char::is_control) =>
            {
                self.typed(text);
            }
            Input::Keys { .. }
            | Input::Paste { .. }
            | Input::PasteChunk { .. }
            | Input::Mouse { .. }
            | Input::Focus { .. }
            | Input::ClipboardReply { .. } => self.forget(),
            // These move the view, or are followed by `tap` itself.
            _ => {}
        }
    }

    fn key(&mut self, key: &TerminalKey) {
        let plain = !(key.shift || key.control || key.alt);
        match (key.name.as_str(), key.text.as_deref()) {
            ("enter", _) if plain => self.submitted(),
            ("backspace", _) if plain => self.erased(1 + usize::from(key.additional_presses)),
            (_, Some(text))
                if !(key.control || key.alt || text.is_empty())
                    && !text.contains(char::is_control) =>
            {
                self.typed(text);
            }
            _ => self.forget(),
        }
    }

    fn submitted(&mut self) {
        self.forget();
        self.record = Record::new();
        self.paused = false;
    }

    fn typed(&mut self, text: &str) {
        for character in text.chars() {
            let last = self.record.text.chars().next_back();
            if ends_word(character) && last.is_some_and(|last| !ends_word(last)) {
                self.word_ended();
            }
            self.record.append(character.encode_utf8(&mut [0; 4]));
            if let Some(offer) = &mut self.offer {
                offer.tail.push(character);
            }
            if let Some(sent) = &mut self.sent {
                sent.after.push(character);
            }
        }
        self.settle();
    }

    fn erased(&mut self, presses: usize) {
        self.record.erase(presses);
        let shorten = |text: &mut String| (0..presses).all(|_| text.pop().is_some());
        // Part of the change itself is gone, or more than is known.
        if self.record.text.is_empty() && !self.record.fresh
            || (self.sent.as_mut()).is_some_and(|sent| sent.known && !shorten(&mut sent.after))
        {
            return self.forget();
        }
        self.offer = self
            .offer
            .take()
            .and_then(|mut offer| shorten(&mut offer.tail).then_some(offer));
        self.settle();
    }

    /// The chip lives until the next word ends, whether or not that word
    /// needs a fix itself.
    fn word_ended(&mut self) {
        self.offer = None;
        self.asked = None;
        if let Some(sent) = &mut self.sent {
            sent.over = true;
        }
        let word = (self.record.text.rsplit(char::is_whitespace).next()).unwrap_or_default();
        if self.paused || !self.eligible(word) {
            return;
        }
        let word = word.to_owned();
        self.ids += 1;
        self.asked = Some(Check {
            id: self.ids,
            word: word.clone(),
        });
        self.offer = Some(Offer {
            id: self.ids,
            tail: word.clone(),
            word,
            instead: None,
            undo: false,
        });
    }

    fn eligible(&self, word: &str) -> bool {
        (2..=MAX_WORD).contains(&word.chars().count())
            && self.record.admits(word).is_ok()
            && word.starts_with(char::is_alphabetic)
            && word.ends_with(char::is_alphabetic)
            && !word.chars().skip(1).any(char::is_uppercase)
    }

    /// Drop an offer whose word can no longer be replaced.
    fn settle(&mut self) {
        let record = &self.record;
        self.offer.take_if(|offer| {
            let rest = offer.tail.strip_prefix(offer.word.as_str());
            let new = offer.instead.as_ref().map_or(0, |fix| fix.chars().count())
                + rest.map_or(0, |rest| rest.chars().count());
            !(rest.is_some_and(|rest| rest.chars().next().is_none_or(ends_word))
                && record.admits(&offer.tail).is_ok()
                && offer.tail.chars().count().max(new) <= MAX_WORD)
        });
    }

    /// The next word for the spell checker, once. The ignored words are read
    /// each time, because Settings and other terminals change them too.
    pub(crate) fn take_check(&mut self, ignored: impl FnOnce() -> Vec<String>) -> Option<Check> {
        let check = self.asked.take()?;
        if ignored().contains(&check.word.to_lowercase()) {
            self.offer = None;
            return None;
        }
        Some(check)
    }

    /// The spell checker's answer. Returns whether there is a fix to offer.
    pub(crate) fn answer(&mut self, id: u64, fix: Option<String>) -> bool {
        let Some(offer) = self.offer.as_mut().filter(|offer| offer.id == id) else {
            return false;
        };
        offer.instead = fix.filter(|fix| *fix != offer.word && reversible(fix));
        if offer.instead.is_none() {
            self.offer = None;
        }
        self.settle();
        self.offer.is_some()
    }

    /// The chip to show, once the program shows the word: a menu takes keys
    /// and shows none. A word that also stands elsewhere on the screen, such as
    /// a name from the code, is probably meant.
    pub(crate) fn chip(&self, screen: impl FnOnce() -> String) -> Option<Chip<'_>> {
        if let Some(sent) = &self.sent {
            return (sent.known && !sent.over).then_some(Chip {
                word: &sent.word,
                instead: &sent.instead,
                undo: sent.undo,
                ready: false,
            });
        }
        let offer = self.offer.as_ref()?;
        let instead = offer.instead.as_deref()?;
        if !offer.undo {
            let word = offer.word.to_lowercase();
            let typed = count(&self.record.text, &word);
            if !(1..=typed).contains(&count(&screen(), &word)) {
                return None;
            }
        }
        Some(Chip {
            word: &offer.word,
            instead,
            undo: offer.undo,
            ready: true,
        })
    }

    /// The change to ask the host for when the chip is tapped.
    pub(crate) fn tap(&mut self) -> Option<Input> {
        if self.sent.is_some() {
            return None;
        }
        let offer = self.offer.take_if(|offer| offer.instead.is_some())?;
        let instead = offer.instead?;
        let new = format!("{instead}{}", &offer.tail[offer.word.len()..]);
        self.ids += 1;
        self.sent = Some(Sent {
            id: self.ids,
            word: offer.word,
            instead,
            undo: offer.undo,
            old: offer.tail.clone(),
            new: new.clone(),
            after: String::new(),
            over: false,
            known: true,
        });
        Some(Input::Replace {
            id: self.ids,
            old: offer.tail,
            new,
            suffix: String::new(),
        })
    }

    /// The host's answer. Returns whether to say that nothing was changed.
    pub(crate) fn replaced(&mut self, id: u64, outcome: &ReplaceOutcome) -> bool {
        let Some(sent) = self.sent.take_if(|sent| sent.id == id) else {
            return false;
        };
        // Return or another key already left that text behind.
        if !sent.known {
            return false;
        }
        match outcome {
            ReplaceOutcome::Applied => {
                let before = (self.record.text)
                    .strip_suffix(sent.after.as_str())
                    .and_then(|text| text.strip_suffix(sent.old.as_str()));
                let Some(before) = before else {
                    self.forget();
                    return false;
                };
                self.record.text = format!("{before}{}{}", sent.new, sent.after);
                if !(sent.over || sent.undo) {
                    self.offer = Some(Offer {
                        id,
                        word: sent.instead,
                        instead: Some(sent.word),
                        undo: true,
                        tail: sent.new + &sent.after,
                    });
                }
                self.settle();
                false
            }
            ReplaceOutcome::Unconfirmed => {
                self.record.forget();
                self.record.append(&sent.after);
                self.settle();
                false
            }
            ReplaceOutcome::Refused { .. } => {
                self.forget();
                self.paused = true;
                true
            }
        }
    }

    /// Never offer a fix for `word` again. Adds it to the saved words and
    /// returns the list to save.
    pub(crate) fn ignore(&mut self, word: &str, mut ignored: Vec<String>) -> String {
        let word = word.to_lowercase();
        self.offer = None;
        ignored.retain(|other| *other != word);
        ignored.push(word);
        let mut saved = ignored.join("\n");
        while saved.len() >= IGNORED_CAPACITY {
            ignored.remove(0);
            saved = ignored.join("\n");
        }
        saved
    }
}

/// How wide the chip's place in the key row is. It depends on the screen
/// alone, so neither a fix nor its length moves a key.
pub(crate) fn slot_width(screen: f32) -> f32 {
    (screen * 0.28).clamp(96., 168.)
}

/// Ask the phone's spell checker, in the keyboard's language, for one fix.
/// Without a checker or an opinion there is no answer.
#[cfg(target_os = "ios")]
pub(crate) async fn suggestion(check: Check) -> Option<String> {
    use std::ffi::{CString, c_char};
    unsafe extern "C" {
        fn ox_ios_spelling_suggestion(
            word: *const c_char,
            fix: *mut c_char,
            capacity: usize,
        ) -> usize;
    }
    let word = CString::new(check.word).ok()?;
    let mut fix = [0u8; 1024];
    // SAFETY: both pointers are valid for the call, which writes at most
    // `capacity` bytes. It runs on the main thread, as GPUI's own tasks do.
    let length =
        unsafe { ox_ios_spelling_suggestion(word.as_ptr(), fix.as_mut_ptr().cast(), fix.len()) };
    let fix = std::str::from_utf8(fix.get(..length)?).ok()?;
    (!fix.is_empty()).then(|| fix.to_owned())
}

#[cfg(target_os = "android")]
pub(crate) use android::{release, suggestion};

#[cfg(target_os = "android")]
mod android {
    use super::Check;
    use gpui_mobile::android::jni::{activity, find_app_class, with_env};
    use jni::{
        EnvUnowned,
        errors::ThrowRuntimeExAndDefault,
        jni_sig, jni_str,
        objects::{JClass, JString, JValue},
    };
    use std::sync::{Mutex, PoisonError};

    type Answer = flume::Sender<Option<String>>;
    static WAITING: Mutex<Option<(i32, Answer)>> = Mutex::new(None);

    /// Android answers on its UI thread, or never when the checker is gone.
    pub(crate) async fn suggestion(check: Check) -> Option<String> {
        let id = check.id as i32;
        let (answer, fix) = flume::bounded(1);
        *WAITING.lock().unwrap_or_else(PoisonError::into_inner) = Some((id, answer));
        with_env(|env| {
            let class = find_app_class(env, "dev.ox.mobile.OxSpelling")?;
            let activity = activity(env)?;
            let word = env
                .new_string(&check.word)
                .map_err(|error| error.to_string())?;
            env.call_static_method(
                &class,
                jni_str!("check"),
                jni_sig!("(Landroid/app/Activity;ILjava/lang/String;)V"),
                &[
                    JValue::Object(&activity),
                    JValue::Int(id),
                    JValue::Object(&word),
                ],
            )
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })?;
            Ok(())
        })
        .ok()?;
        fix.recv_async().await.ok().flatten()
    }

    /// Let go of the spell checker's service.
    pub(crate) fn release() {
        let released = with_env(|env| {
            let class = find_app_class(env, "dev.ox.mobile.OxSpelling")?;
            let activity = activity(env)?;
            env.call_static_method(
                &class,
                jni_str!("release"),
                jni_sig!("(Landroid/app/Activity;)V"),
                &[JValue::Object(&activity)],
            )
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })?;
            Ok(())
        });
        if let Err(error) = released {
            log::warn!("spell checker could not be released: {error}");
        }
    }

    /// `OxSpelling.nativeAnswer`: called on the UI thread.
    #[unsafe(no_mangle)]
    extern "system" fn Java_dev_ox_mobile_OxSpelling_nativeAnswer<'local>(
        mut env: EnvUnowned<'local>,
        _class: JClass<'local>,
        id: jni::sys::jint,
        fix: JString<'local>,
    ) {
        env.with_env(|env| -> jni::errors::Result<()> {
            let fix = if fix.is_null() {
                None
            } else {
                Some(fix.try_to_string(env)?)
            };
            let answer = WAITING
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take_if(|(waiting, _)| *waiting == id);
            if let Some((_, answer)) = answer {
                let _ = answer.send(fix);
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(text: &str) -> Input {
        Input::Keys { text: text.into() }
    }

    fn key(name: &str) -> Input {
        Input::Key {
            event: TerminalKey {
                name: name.into(),
                ..Default::default()
            },
        }
    }

    fn backspaces(count: u8) -> Input {
        Input::KeySequence {
            events: vec![TerminalKey {
                name: "backspace".into(),
                additional_presses: count - 1,
                ..Default::default()
            }],
        }
    }

    /// Typed letter by letter, as a keyboard does.
    fn write(spelling: &mut Spelling, text: &str) {
        for character in text.chars() {
            spelling.follow(&keys(&character.to_string()), true);
        }
    }

    /// The word the spell checker gets after `text` in a new prompt.
    fn asked(text: &str) -> Option<String> {
        let mut spelling = after_return();
        write(&mut spelling, text);
        spelling.take_check(Vec::new).map(|check| check.word)
    }

    fn after_return() -> Spelling {
        let mut spelling = Spelling::new();
        spelling.follow(&keys("\r"), true);
        spelling
    }

    /// `fix teh ` with a chip that offers `the`.
    fn offered() -> Spelling {
        let mut spelling = after_return();
        write(&mut spelling, "fix teh ");
        let check = spelling.take_check(Vec::new).unwrap();
        assert!(spelling.answer(check.id, Some("the".into())));
        spelling
    }

    fn shown(spelling: &Spelling) -> Option<(String, String, bool, bool)> {
        spelling
            .chip(|| spelling.record.text.clone())
            .map(|chip| (chip.word.into(), chip.instead.into(), chip.undo, chip.ready))
    }

    fn tapped(spelling: &mut Spelling) -> (u64, String, String) {
        match spelling.tap() {
            Some(Input::Replace {
                id,
                old,
                new,
                suffix,
            }) if suffix.is_empty() => (id, old, new),
            _ => panic!("a tap asks for a change without a suffix"),
        }
    }

    fn refused() -> ReplaceOutcome {
        ReplaceOutcome::Refused {
            reason: "record".into(),
        }
    }

    #[test]
    fn fixes_are_offered_only_when_the_user_chose_them() {
        assert!(!suggests(""));
        assert!(!suggests("correct"));
        assert!(suggests(choice(true)));
        assert!(!suggests(choice(false)));
    }

    #[test]
    fn a_finished_plain_word_is_checked() {
        for end in [" ", ".", ",", "?", "!"] {
            assert_eq!(asked(&format!("teh{end}")).as_deref(), Some("teh"));
        }
        assert_eq!(asked("fix teh "), Some("teh".into()));
        assert_eq!(asked("Teh "), Some("Teh".into()));
        assert_eq!(asked("dont't "), Some("dont't".into()));
        assert_eq!(asked("blabær "), Some("blabær".into()));
        assert_eq!(asked("teh"), None, "not finished");
        // The space after the comma ends no other word.
        assert_eq!(asked("teh, ").as_deref(), Some("teh"));
    }

    #[test]
    fn commands_files_names_and_code_are_never_checked() {
        for text in [
            "/hlep ",
            "/model teh ",
            "!gti ",
            "@teh ",
            "fix @teh ",
            "src/teh ",
            "fix teh2 ",
            "fix te_h ",
            "fix (teh ",
            "fix gitHub ",
            "fix API ",
            "fix x ",
            "fix 12 ",
            "fix 'teh' ",
            "teh.rs ",
            "a.teh ",
            "fix \t",
        ] {
            assert_eq!(asked(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_dot_inside_a_name_ends_the_offer() {
        let mut spelling = after_return();
        write(&mut spelling, "fix mian.");
        let check = spelling.take_check(Vec::new).unwrap();
        assert!(spelling.answer(check.id, Some("main".into())));
        write(&mut spelling, "r");
        assert_eq!(shown(&spelling), None);
    }

    #[test]
    fn a_word_needs_a_known_start() {
        let mut spelling = Spelling::new();
        write(&mut spelling, "teh ");
        assert!(
            spelling.take_check(Vec::new).is_none(),
            "text may stand before it"
        );
        write(&mut spelling, "teh ");
        assert!(spelling.take_check(Vec::new).is_some());
        // The same after a key that can move the cursor.
        spelling.follow(&key("left"), true);
        write(&mut spelling, "teh ");
        assert!(spelling.take_check(Vec::new).is_none());
    }

    #[test]
    fn anything_that_can_move_the_cursor_removes_the_chip() {
        let control = |name: &str| Input::Key {
            event: TerminalKey {
                name: name.into(),
                control: true,
                ..Default::default()
            },
        };
        for input in [
            key("left"),
            key("tab"),
            key("escape"),
            key("delete"),
            key("enter"),
            control("w"),
            keys("\r"),
            keys("\t"),
            Input::Focus { focused: true },
            Input::ClipboardReply { id: 1, text: None },
            Input::Paste {
                text: "a\nb".into(),
            },
            Input::Paste {
                text: "a".repeat(257),
            },
        ] {
            let mut spelling = offered();
            spelling.follow(&input, true);
            assert_eq!(shown(&spelling), None);
        }
        // The view may move.
        let mut spelling = offered();
        spelling.follow(&Input::Resize { rows: 9, cols: 40 }, true);
        spelling.follow(&Input::ScrollToBottom { scrolled_rows: 3 }, true);
        assert!(shown(&spelling).is_some());
    }

    #[test]
    fn swiped_words_count_as_typed_only_in_a_bracketed_paste() {
        let word = Input::Paste {
            text: "fix teh ".into(),
        };
        let mut spelling = after_return();
        spelling.follow(&word, true);
        assert_eq!(spelling.take_check(Vec::new).unwrap().word, "teh");
        let mut spelling = after_return();
        spelling.follow(&word, false);
        assert!(spelling.take_check(Vec::new).is_none());
        // A keyboard that puts the space before the next swiped word.
        let mut spelling = after_return();
        for text in ["fix", " teh", " now"] {
            spelling.follow(&Input::Paste { text: text.into() }, true);
        }
        assert_eq!(spelling.take_check(Vec::new).unwrap().word, "teh");
    }

    #[test]
    fn the_chip_lives_until_the_next_word_ends() {
        let mut spelling = offered();
        write(&mut spelling, "bu");
        assert_eq!(
            shown(&spelling),
            Some(("teh".into(), "the".into(), false, true))
        );
        let mut late = offered();
        write(&mut late, "bu");
        let (_, old, new) = tapped(&mut late);
        assert_eq!((old.as_str(), new.as_str()), ("teh bu", "the bu"));
        write(&mut spelling, "g ");
        assert_eq!(shown(&spelling), None);
        // An answer that comes too late is for no one.
        let check = spelling.take_check(Vec::new).unwrap();
        assert!(!spelling.answer(check.id - 1, Some("the".into())));
    }

    #[test]
    fn backspace_keeps_the_chip_while_the_word_stands() {
        let mut spelling = offered();
        write(&mut spelling, "bu");
        spelling.follow(&backspaces(3), true);
        assert!(shown(&spelling).is_some());
        let mut replaced = offered();
        replaced.follow(&backspaces(1), true);
        assert_eq!(tapped(&mut replaced).1, "teh");
        // Into the word: it is another word now, and is checked when it ends.
        spelling.follow(&backspaces(1), true);
        assert_eq!(shown(&spelling), None);
        write(&mut spelling, "n ");
        assert_eq!(spelling.take_check(Vec::new).unwrap().word, "ten");
    }

    #[test]
    fn a_word_that_is_continued_is_another_word() {
        let mut spelling = offered();
        spelling.follow(&backspaces(1), true);
        write(&mut spelling, "r");
        assert_eq!(shown(&spelling), None);
    }

    #[test]
    fn only_a_fix_that_can_be_undone_is_offered() {
        for (fix, fits) in [
            ("the", true),
            ("a lot", true),
            ("don’t", true),
            ("teh", false),
            ("", false),
            (" the", false),
            ("t-shirt", false),
            ("the2", false),
            ("the\n", false),
            ("a\u{30a}", false),
        ] {
            let mut spelling = after_return();
            write(&mut spelling, "fix teh ");
            let check = spelling.take_check(Vec::new).unwrap();
            assert_eq!(spelling.answer(check.id, Some(fix.into())), fits, "{fix:?}");
            assert_eq!(shown(&spelling).is_some(), fits, "{fix:?}");
        }
        let mut spelling = after_return();
        write(&mut spelling, "fix teh ");
        let check = spelling.take_check(Vec::new).unwrap();
        assert!(!spelling.answer(check.id, None));
    }

    #[test]
    fn a_word_seen_elsewhere_on_the_screen_is_meant() {
        let spelling = offered();
        let chip = |screen: &str| spelling.chip(|| screen.to_owned()).is_some();
        assert!(chip("❯ fix teh "));
        assert!(!chip("❯ fix "), "the screen is still behind");
        assert!(!chip("❯ 1. Yes\n  2. No"), "a menu took the keys");
        assert!(chip("tehran\n❯ fix teh "));
        assert!(!chip("let teh = 1;\n❯ fix teh "));
        assert!(!chip("Teh()\n❯ fix teh "));
        // Typed twice in this prompt, it stands there twice.
        let mut twice = after_return();
        write(&mut twice, "teh teh ");
        let check = twice.take_check(Vec::new).unwrap();
        twice.answer(check.id, Some("the".into()));
        assert!(twice.chip(|| "❯ teh teh ".into()).is_some());
    }

    #[test]
    fn an_applied_fix_can_be_undone_once() {
        let mut spelling = offered();
        let (id, old, new) = tapped(&mut spelling);
        assert_eq!((old.as_str(), new.as_str()), ("teh ", "the "));
        assert_eq!(
            shown(&spelling),
            Some(("teh".into(), "the".into(), false, false)),
            "it waits for the host"
        );
        assert!(spelling.tap().is_none(), "one change at a time");
        write(&mut spelling, "bu");
        assert!(!spelling.replaced(id, &ReplaceOutcome::Applied));
        let chip = spelling.chip(String::new).unwrap();
        assert_eq!((chip.word, chip.undo), ("the", true));
        assert_eq!(chip.label(), "Undo. Replace the with teh");
        assert_eq!(chip.typed(), "teh");
        let (id, old, new) = tapped(&mut spelling);
        assert_eq!((old.as_str(), new.as_str()), ("the bu", "teh bu"));
        assert!(!spelling.replaced(id, &ReplaceOutcome::Applied));
        assert_eq!(shown(&spelling), None);
        // The record followed both changes.
        assert_eq!(spelling.record.text, "fix teh bu");
        write(&mut spelling, "g ");
        assert_eq!(spelling.take_check(Vec::new).unwrap().word, "bug");
    }

    #[test]
    fn a_fix_of_several_words_can_be_undone() {
        let mut spelling = after_return();
        write(&mut spelling, "alot ");
        let check = spelling.take_check(Vec::new).unwrap();
        spelling.answer(check.id, Some("a lot".into()));
        let (id, ..) = tapped(&mut spelling);
        spelling.replaced(id, &ReplaceOutcome::Applied);
        let (_, old, new) = tapped(&mut spelling);
        assert_eq!((old.as_str(), new.as_str()), ("a lot ", "alot "));
    }

    #[test]
    fn a_refusal_is_said_and_nothing_is_offered_until_return() {
        let mut spelling = offered();
        let (id, ..) = tapped(&mut spelling);
        assert!(!spelling.replaced(id + 1, &refused()), "another change");
        assert!(spelling.replaced(id, &refused()));
        write(&mut spelling, " teh ");
        assert!(spelling.take_check(Vec::new).is_none());
        spelling.follow(&keys("\r"), true);
        write(&mut spelling, "teh ");
        assert!(spelling.take_check(Vec::new).is_some());
    }

    #[test]
    fn an_unconfirmed_change_claims_nothing() {
        let mut spelling = offered();
        let (id, ..) = tapped(&mut spelling);
        write(&mut spelling, "bu");
        assert!(!spelling.replaced(id, &ReplaceOutcome::Unconfirmed));
        assert_eq!(shown(&spelling), None);
        // Only what was typed after it is known.
        assert_eq!(spelling.record.text, "bu");
        write(&mut spelling, "g teh ");
        assert_eq!(spelling.take_check(Vec::new).unwrap().word, "teh");
    }

    #[test]
    fn input_during_a_change_decides_what_is_left_to_undo() {
        // Another word ended: the undo is over, and the new word has its turn.
        let mut spelling = offered();
        let (id, ..) = tapped(&mut spelling);
        write(&mut spelling, "bgu ");
        let check = spelling.take_check(Vec::new).unwrap();
        assert!(spelling.answer(check.id, Some("bug".into())));
        assert_eq!(shown(&spelling), None, "until the host has answered");
        spelling.replaced(id, &ReplaceOutcome::Applied);
        assert_eq!(shown(&spelling).unwrap().0, "bgu");
        assert_eq!(spelling.record.text, "fix the bgu ");

        // Backspace into the changed text, or Return.
        for input in [backspaces(1), keys("\r"), key("escape")] {
            let mut spelling = offered();
            let (id, ..) = tapped(&mut spelling);
            spelling.follow(&input, true);
            assert_eq!(shown(&spelling), None);
            assert!(!spelling.replaced(id, &refused()));
            assert_eq!(shown(&spelling), None);
        }

        // A new connection never sees the answer.
        let mut spelling = offered();
        let (id, ..) = tapped(&mut spelling);
        spelling.reset();
        assert!(!spelling.replaced(id, &refused()));
    }

    #[test]
    fn a_long_tail_drops_the_chip_before_the_host_would_refuse_it() {
        let mut spelling = offered();
        write(&mut spelling, &"b".repeat(60));
        assert_eq!(spelling.offer.as_ref().unwrap().tail.chars().count(), 64);
        write(&mut spelling, "b");
        assert_eq!(shown(&spelling), None);
    }

    #[test]
    fn an_ignored_word_is_left_alone() {
        let mut spelling = offered();
        let saved = spelling.ignore("Teh", Vec::new());
        assert_eq!(saved, "teh");
        assert_eq!(shown(&spelling), None);
        // This terminal and any other read the saved words.
        for mut terminal in [spelling, after_return()] {
            write(&mut terminal, "Teh ");
            assert!(terminal.take_check(|| parse_ignored(&saved)).is_none());
            assert!(terminal.offer.is_none());
        }
        let full = (0..2000).map(|n| format!("word{n}")).collect();
        let saved = offered().ignore("teh", full);
        assert!(saved.len() < IGNORED_CAPACITY);
        assert!(
            saved.ends_with("\nteh"),
            "a full list drops its oldest word"
        );
    }

    #[test]
    fn open_terminals_share_the_saved_ignored_words() {
        let (mut one, mut two) = (offered(), offered());
        let saved = one.ignore("teh", Vec::new());
        let saved = two.ignore("wich", parse_ignored(&saved));
        assert_eq!(saved, "teh\nwich");
        // Cleared in Settings, then another word is ignored in an open terminal.
        let saved = one.ignore("recieve", parse_ignored(""));
        assert_eq!(saved, "recieve");
        write(&mut two, "teh ");
        assert!(two.take_check(|| parse_ignored(&saved)).is_some());
    }

    #[test]
    fn the_slot_leaves_room_for_keys_on_a_narrow_phone() {
        assert_eq!(slot_width(320.), 96.);
        assert!(slot_width(393.) >= 44.);
        assert_eq!(slot_width(1200.), 168.);
    }
}
