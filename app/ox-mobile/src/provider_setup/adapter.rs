//! Fixed provider adapter controls backed by the signed settings protocol.
use ox_desk_core::settings_protocol::model::{Cell, Changes, Key, Values};
use std::collections::BTreeMap;

pub(crate) type Draft = BTreeMap<Key, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Positive,
    Date,
    Choice(&'static [(&'static str, &'static str)]),
    Toggle,
}

impl Kind {
    fn parse(self, input: &str) -> Option<Cell> {
        match self {
            Self::Positive => input
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0)
                .map(Cell::Integer),
            Self::Date => (input.len() == 10
                && input.bytes().enumerate().all(|(index, byte)| {
                    if matches!(index, 4 | 7) {
                        byte == b'-'
                    } else {
                        byte.is_ascii_digit()
                    }
                }))
            .then(|| Cell::Text(input.to_owned())),
            Self::Choice(_) => self
                .choices()?
                .iter()
                .find(|(value, _)| *value == input)
                .map(|_| Cell::Text(input.to_owned())),
            Self::Toggle => input.parse::<bool>().ok().map(Cell::Bool),
        }
    }

    fn accepts(self, cell: &Cell) -> bool {
        self.parse(&as_input(cell)).as_ref() == Some(cell)
    }

    pub(crate) fn choices(self) -> Option<&'static [(&'static str, &'static str)]> {
        match self {
            Self::Choice(options) => Some(options),
            Self::Toggle => Some(&[("true", "On"), ("false", "Off")]),
            Self::Positive | Self::Date => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Spec {
    pub key: Key,
    pub title: &'static str,
    pub kind: Kind,
    wire: Option<&'static str>,
}

const fn general(key: Key, title: &'static str, kind: Kind) -> Spec {
    Spec {
        key,
        title,
        kind,
        wire: None,
    }
}

const fn chat(key: Key, title: &'static str, kind: Kind) -> Spec {
    Spec {
        wire: Some("chat_completions"),
        ..general(key, title, kind)
    }
}

const fn anthropic(key: Key, title: &'static str, kind: Kind) -> Spec {
    Spec {
        wire: Some("anthropic_messages"),
        ..general(key, title, kind)
    }
}

const SPECS: &[Spec] = &[
    general(
        Key::MaxOutputTokens,
        "Maximum output tokens",
        Kind::Positive,
    ),
    chat(
        Key::MaxTokensField,
        "Output token field",
        Kind::Choice(&[
            ("max_tokens", "Max tokens"),
            ("max_completion_tokens", "Max completion tokens"),
        ]),
    ),
    chat(
        Key::ChatReasoningEffort,
        "Forward reasoning effort",
        Kind::Choice(&[("drop", "Drop"), ("forward", "Forward")]),
    ),
    chat(
        Key::DeveloperRole,
        "Instruction role",
        Kind::Choice(&[("system", "System"), ("developer", "Developer")]),
    ),
    chat(
        Key::IncludeStreamUsage,
        "Include stream usage",
        Kind::Toggle,
    ),
    anthropic(Key::AnthropicVersion, "Anthropic API version", Kind::Date),
    anthropic(
        Key::AnthropicThinking,
        "Thinking mode",
        Kind::Choice(&[
            ("off", "Off"),
            ("adaptive", "Adaptive"),
            ("manual", "Manual"),
        ]),
    ),
    anthropic(
        Key::AnthropicThinkingBudgetTokens,
        "Thinking token budget",
        Kind::Positive,
    ),
    anthropic(Key::OutputConfigEffort, "Send output effort", Kind::Toggle),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Setting {
    Editable(Option<Cell>),
    Private,
    Unsupported,
    OlderHost,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Field {
    pub spec: Spec,
    pub setting: Setting,
}

pub(crate) fn project(values: &Values, lossless: bool) -> Vec<Field> {
    let wire = match values.get(&Key::WireApi) {
        Some(Cell::Text(wire)) => Some(wire.as_str()),
        _ => None,
    };
    SPECS
        .iter()
        .copied()
        .filter(|spec| spec.wire.is_none() || spec.wire == wire)
        .map(|spec| {
            let setting = match values.get(&spec.key) {
                Some(Cell::Private) => Setting::Private,
                Some(cell) if spec.kind.accepts(cell) => Setting::Editable(Some(cell.clone())),
                Some(_) => Setting::Unsupported,
                None if lossless => Setting::Editable(None),
                None => Setting::OlderHost,
            };
            Field { spec, setting }
        })
        .collect()
}

pub(crate) fn as_input(cell: &Cell) -> String {
    match cell {
        Cell::Integer(value) => value.to_string(),
        Cell::Text(value) => value.clone(),
        Cell::Bool(value) => value.to_string(),
        Cell::Private | Cell::List(_) => String::new(),
    }
}

pub(crate) fn changes(fields: &[Field], draft: &Draft) -> Result<Changes, String> {
    let mut changes = Changes::new();
    for Field { spec, setting } in fields {
        let (Setting::Editable(original), Some(input)) = (setting, draft.get(&spec.key)) else {
            continue;
        };
        let input = input.trim();
        let next = if input.is_empty() {
            None
        } else {
            let message = match spec.kind {
                Kind::Positive => "Enter a positive whole number",
                Kind::Date => "Use YYYY-MM-DD",
                Kind::Choice(_) | Kind::Toggle => "Choose an available option",
            };
            Some(
                spec.kind
                    .parse(input)
                    .ok_or_else(|| format!("{message} for {}.", spec.title.to_lowercase()))?,
            )
        };
        if &next != original {
            changes.insert(spec.key, next);
        }
    }

    let effective = |key| match changes.get(&key) {
        Some(value) => value.as_ref(),
        None => fields.iter().find_map(|field| match &field.setting {
            Setting::Editable(Some(value)) if field.spec.key == key => Some(value),
            _ => None,
        }),
    };
    if (changes.contains_key(&Key::AnthropicThinking)
        || changes.contains_key(&Key::OutputConfigEffort))
        && effective(Key::OutputConfigEffort) == Some(&Cell::Bool(true))
        && matches!(effective(Key::AnthropicThinking), Some(Cell::Text(mode)) if mode == "manual" || mode == "adaptive")
    {
        return Err(
            "Turn thinking or output effort off before saving. Anthropic accepts one at a time."
                .into(),
        );
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(wire: &str, overrides: Values, lossless: bool) -> Vec<Field> {
        let mut values = Values::from([(Key::WireApi, Cell::Text(wire.into()))]);
        values.extend(overrides);
        project(&values, lossless)
    }

    #[test]
    fn typed_changes_are_scoped_to_the_stored_protocol_and_changed_keys() {
        let fields = fields(
            "chat_completions",
            Values::from([
                (Key::MaxOutputTokens, Cell::Integer(4096)),
                (Key::DeveloperRole, Cell::Text("system".into())),
                (Key::IncludeStreamUsage, Cell::Bool(false)),
            ]),
            true,
        );
        let draft = Draft::from([
            (Key::MaxOutputTokens, "4096".into()),
            (Key::MaxTokensField, "max_completion_tokens".into()),
            (Key::ChatReasoningEffort, "forward".into()),
            (Key::DeveloperRole, "".into()),
            (Key::IncludeStreamUsage, "true".into()),
            (Key::AnthropicVersion, "2023-06-01".into()),
        ]);
        assert_eq!(
            changes(&fields, &draft).unwrap(),
            Changes::from([
                (
                    Key::MaxTokensField,
                    Some(Cell::Text("max_completion_tokens".into()))
                ),
                (Key::ChatReasoningEffort, Some(Cell::Text("forward".into()))),
                (Key::DeveloperRole, None),
                (Key::IncludeStreamUsage, Some(Cell::Bool(true))),
            ])
        );
        let other = project(&Values::from([(Key::WireApi, Cell::Private)]), true);
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].spec.key, Key::MaxOutputTokens);
    }

    #[test]
    fn private_unrecognized_wrong_shapes_and_old_absence_stay_locked() {
        let fields = fields(
            "chat_completions",
            Values::from([
                (Key::IncludeStreamUsage, Cell::Private),
                (Key::DeveloperRole, Cell::Text("future".into())),
                (Key::MaxTokensField, Cell::Integer(2)),
                (Key::MaxOutputTokens, Cell::Integer(4096)),
            ]),
            false,
        );
        let draft = Draft::from([
            (Key::IncludeStreamUsage, "true".into()),
            (Key::DeveloperRole, "system".into()),
            (Key::MaxTokensField, "max_tokens".into()),
            (Key::ChatReasoningEffort, "forward".into()),
            (Key::MaxOutputTokens, "".into()),
        ]);
        assert_eq!(
            changes(&fields, &draft).unwrap(),
            Changes::from([(Key::MaxOutputTokens, None)])
        );
    }

    #[test]
    fn anthropic_fields_validate_types_and_combination_before_saving() {
        let fields = fields(
            "anthropic_messages",
            Values::from([(Key::AnthropicThinking, Cell::Text("adaptive".into()))]),
            true,
        );
        for (key, invalid) in [
            (Key::OutputConfigEffort, "true"),
            (Key::AnthropicThinkingBudgetTokens, "0"),
            (Key::AnthropicVersion, "date-canary"),
        ] {
            let error = changes(&fields, &Draft::from([(key, invalid.into())])).unwrap_err();
            assert!(!error.contains("date-canary"));
        }
        let draft = Draft::from([
            (Key::OutputConfigEffort, "true".into()),
            (Key::AnthropicThinking, "".into()),
            (Key::AnthropicThinkingBudgetTokens, "2048".into()),
            (Key::AnthropicVersion, "2023-06-01".into()),
        ]);
        let saved = changes(&fields, &draft).unwrap();
        assert_eq!(saved[&Key::AnthropicThinking], None);
        assert_eq!(saved[&Key::OutputConfigEffort], Some(Cell::Bool(true)));
        assert_eq!(
            saved[&Key::AnthropicThinkingBudgetTokens],
            Some(Cell::Integer(2048))
        );
        assert_eq!(
            saved[&Key::AnthropicVersion],
            Some(Cell::Text("2023-06-01".into()))
        );
    }
}
