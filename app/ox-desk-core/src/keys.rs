//! Shortcut reference shared by the UI and the documentation generator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Palette,
    New,
    Next,
    Previous,
    Composer,
    /// Between the conversation's running terminal and its composer.
    TerminalOrComposer,
    Find,
    Stop,
    Sidebar,
    Changes,
    Settings,
    Shortcuts,
    Answer(usize),
    SubmitAnswers,
}
impl Command {
    /// The chord bound to this command, in the notation of [`BINDINGS`].
    pub fn chord(self) -> &'static str {
        BINDINGS
            .iter()
            .find(|binding| binding.command == self)
            .map_or("", |binding| binding.chord)
    }
    /// The keys to press, as menus and tooltips show them on this platform.
    pub fn keys(self, mac: bool) -> String {
        keys(self.chord(), mac)
    }
}
/// A chord in the notation of its platform: `⇧⌘D` on macOS, `Ctrl Shift D` elsewhere.
pub fn keys(chord: &str, mac: bool) -> String {
    let (mut modifiers, mut key) = (Vec::new(), String::new());
    for part in chord.split('-') {
        match part {
            // macOS writes Option, Shift, Command, in that order.
            "mod" => modifiers.push(if mac { (2, "⌘") } else { (0, "Ctrl") }),
            "alt" => modifiers.push(if mac { (0, "⌥") } else { (1, "Alt") }),
            "shift" => modifiers.push(if mac { (1, "⇧") } else { (2, "Shift") }),
            "down" => key = "↓".into(),
            "up" => key = "↑".into(),
            "enter" => key = if mac { "↩" } else { "Enter" }.into(),
            value => key = value.to_uppercase(),
        }
    }
    modifiers.sort_unstable();
    let parts: Vec<_> = modifiers
        .into_iter()
        .map(|(_, name)| name)
        .chain([key.as_str()])
        .collect();
    parts.join(if mac { "" } else { " " })
}
pub struct Binding {
    pub chord: &'static str,
    pub command: Command,
    pub description: &'static str,
}
macro_rules! keys {
    ($(($chord:literal,$command:expr,$description:literal)),* $(,)?) => {
        pub const BINDINGS:&[Binding]=&[$(Binding{chord:$chord,command:$command,description:$description}),*];
    }
}
keys![
    (
        "mod-k",
        Command::Palette,
        "Open or close the command palette"
    ),
    (
        "mod-shift-k",
        Command::Palette,
        "Open or close the command palette, also from the conversation’s terminal"
    ),
    (
        "mod-n",
        Command::New,
        "Start a thread in the open project hub or the current conversation’s project"
    ),
    (
        "mod-alt-down",
        Command::Next,
        "Select the next thread in the project list"
    ),
    (
        "mod-alt-up",
        Command::Previous,
        "Select the previous thread in the project list"
    ),
    (
        "mod-f",
        Command::Find,
        "Find text in the current transcript"
    ),
    ("mod-l", Command::Composer, "Focus the current composer"),
    (
        "mod-shift-l",
        Command::TerminalOrComposer,
        "Switch between the conversation’s terminal and the composer"
    ),
    (
        "mod-shift-x",
        Command::Stop,
        "Stop the active turn or selected running worker"
    ),
    (
        "mod-b",
        Command::Sidebar,
        "Show or hide the project sidebar"
    ),
    (
        "mod-shift-d",
        Command::Changes,
        "Show or hide the current thread’s changes and plan"
    ),
    ("mod-,", Command::Settings, "Open or close Settings"),
    (
        "mod-/",
        Command::Shortcuts,
        "Show or hide the list of keyboard shortcuts"
    ),
    (
        "mod-alt-1",
        Command::Answer(0),
        "Choose the first response shown for the visible request"
    ),
    (
        "mod-alt-2",
        Command::Answer(1),
        "Choose the second response shown for the visible request"
    ),
    (
        "mod-alt-3",
        Command::Answer(2),
        "Choose the third response shown for the visible request"
    ),
    (
        "mod-alt-4",
        Command::Answer(3),
        "Choose the fourth response shown for the visible request"
    ),
    (
        "mod-alt-enter",
        Command::SubmitAnswers,
        "Submit the filled answers for the visible questionnaire"
    ),
];
/// Single keys that act on the selected row while the thread list has the focus.
pub const THREAD_LIST: &[(&str, &str)] = &[
    ("↑ ↓ or K J", "Select the previous or next thread"),
    ("Home End", "Select the first or last thread"),
    ("P", "Pin or unpin the thread"),
    ("U", "Mark the thread read or unread"),
    ("C", "Change the thread’s colour"),
    ("R or F2", "Rename the thread"),
    ("/", "Search the list"),
];
/// Keys that work wherever a list, sheet or page is open.
pub const EVERYWHERE: &[(&str, &str)] = &[
    ("Tab", "Move to the next control"),
    (
        "Esc",
        "Close what is open, or stop the running turn from the composer",
    ),
];
pub fn reference() -> String {
    let mut page = String::from(
        "# Desktop keyboard shortcuts\n\nUse these shortcuts in the active OX Desktop window. Request shortcuts act on the response shown in the request panel.\n\n| Linux | macOS | Action |\n| --- | --- | --- |\n",
    );
    for binding in BINDINGS {
        fn format(chord: &str, modifier: &str) -> String {
            chord
                .split('-')
                .map(|part| match part {
                    "mod" => modifier.into(),
                    "alt" => "Alt".into(),
                    "shift" => "Shift".into(),
                    "down" => "↓".into(),
                    "up" => "↑".into(),
                    "enter" => "Enter".into(),
                    value => value.to_uppercase(),
                })
                .collect::<Vec<_>>()
                .join("+")
        }
        page.push_str(&format!(
            "| {} | {} | {} |\n",
            format(binding.chord, "Ctrl"),
            format(binding.chord, "Cmd"),
            binding.description
        ));
    }
    page.push_str("\n## Thread list\n\nThese keys act on the selected thread while the sidebar’s thread list has the focus.\n\n| Key | Action |\n| --- | --- |\n");
    for (key, action) in THREAD_LIST {
        page.push_str(&format!("| {key} | {action} |\n"));
    }
    page.push_str("\n## Lists, pages and the composer\n\nEsc closes what is open on top and returns to where you were: a list or menu, the Find bar, a file preview, the changes pane, or the Hosts, Inbox, Projects and All sessions pages. With nothing open and the cursor in the composer, it stops the running turn and keeps your draft.\n");
    page.push_str("\nIn the command palette, use ↑ and ↓ to select a result, Enter to open it, and Esc to return to your previous focus.\n");
    page.push_str("\nIn the composer, type `@` for files and advisory host, model and session references, or `/` and a command. Use ↑ and ↓ to select a match, Enter or Tab to insert it, and Esc to close the list. In an empty composer, ↑ brings back your earlier prompts in the conversation and ↓ returns to the empty draft. Paste images with Ctrl+V or Cmd+V. Enter sends the draft. Shift+Enter inserts a new line. During a turn, Ctrl+Enter or Cmd+Enter switches between Steer now and Queue next for that message on a queue-capable host. Ctrl+S or Cmd+S stashes the prompt and its context. Use the same shortcut in an empty composer to restore the newest stash. Text pastes of 32 KiB or more become documents on hosts with file uploads. Ctrl+Shift+V or Cmd+Shift+V pastes inline. In Settings → Appearance & input, choose Ctrl / Cmd + Enter if you prefer plain Enter to insert a new line.\n");
    page.push_str("\nWhile a program runs in the conversation’s terminal, that terminal gets Esc and, on Linux, Ctrl with a letter. Cmd+F or Ctrl+Shift+F searches the terminal.\n");
    page
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bindings_have_a_unique_chord_and_match_the_reference() {
        let chords: std::collections::HashSet<_> = BINDINGS.iter().map(|b| b.chord).collect();
        assert_eq!(chords.len(), BINDINGS.len());
        assert_eq!(reference(), include_str!("../../../docs/desktop/keys.md"));
    }

    #[test]
    fn a_chord_reads_the_way_its_platform_writes_it() {
        assert_eq!(Command::Changes.keys(true), "⇧⌘D");
        assert_eq!(Command::Changes.keys(false), "Ctrl Shift D");
        assert_eq!(Command::Next.keys(true), "⌥⌘↓");
        assert_eq!(Command::Next.keys(false), "Ctrl Alt ↓");
        assert_eq!(Command::Settings.keys(true), "⌘,");
        // Of two chords for one command, menus and tooltips show the first.
        assert_eq!(Command::Palette.keys(false), "Ctrl K");
    }
}
