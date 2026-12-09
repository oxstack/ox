//! The actions on a saved host's card in the Hosts tab.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardAction {
    Home,
    Switch,
    Terminal,
    Routines,
}

impl CardAction {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Home => "Open Home",
            Self::Switch => "Switch to host",
            Self::Terminal => "Terminal",
            Self::Routines => "Routines",
        }
    }
}

/// A host card's actions, in order. `open` is the host this phone is
/// connected to; Terminal on another host switches to it first. Like
/// Settings' Host terminal, every paired host offers Terminal: the host
/// negotiates and authorizes the terminal when it opens, and the Terminal
/// screen shows its refusal. Activity stays on the host's Home.
pub(crate) fn card_actions(open: bool, routines: bool) -> Vec<CardAction> {
    let mut actions = vec![
        if open {
            CardAction::Home
        } else {
            CardAction::Switch
        },
        CardAction::Terminal,
    ];
    if routines {
        actions.push(CardAction::Routines);
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::{CardAction, card_actions};

    #[test]
    fn host_card_offers_home_or_switch_then_terminal_then_routines() {
        let labels = |open, routines| {
            card_actions(open, routines)
                .into_iter()
                .map(CardAction::label)
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(true, true), ["Open Home", "Terminal", "Routines"]);
        assert_eq!(labels(true, false), ["Open Home", "Terminal"]);
        assert_eq!(
            labels(false, true),
            ["Switch to host", "Terminal", "Routines"]
        );
        assert_eq!(labels(false, false), ["Switch to host", "Terminal"]);
    }
}
