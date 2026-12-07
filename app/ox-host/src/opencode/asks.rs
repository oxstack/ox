use super::{
    Adapter, Contract, Decision, Error, IO_TIMEOUT, Owner, PermissionRequest, Result, Session,
    check_id,
};
use ox_desk_core::asks::Choice;
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

#[derive(Debug, Deserialize)]
pub(super) struct QuestionRequest {
    id: String,
    #[serde(rename = "sessionID")]
    session_id: String,
    pub(super) questions: Vec<NativeQuestion>,
    /// The form fields behind the questions, when stock asked through a form.
    #[serde(skip)]
    pub(super) fields: Vec<FormField>,
}

#[derive(Debug)]
pub(super) struct FormField {
    pub(super) key: String,
    pub(super) multiple: bool,
}

impl QuestionRequest {
    pub(super) fn form(
        id: String,
        session_id: String,
        questions: Vec<NativeQuestion>,
        fields: Vec<FormField>,
    ) -> Self {
        Self {
            id,
            session_id,
            questions,
            fields,
        }
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn session_id(&self) -> &str {
        &self.session_id
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct NativeQuestion {
    pub(super) question: String,
    pub(super) header: String,
    pub(super) options: Vec<Choice>,
    #[serde(default)]
    pub(super) multiple: bool,
    pub(super) custom: Option<bool>,
}

pub(super) enum NativeAsk {
    Permission(PermissionRequest),
    Question(QuestionRequest),
}

pub(super) enum Answer<'a> {
    Permission(Decision),
    Question(Option<&'a [Vec<String>]>),
}

impl NativeAsk {
    pub(super) fn id(&self) -> &str {
        match self {
            Self::Permission(ask) => &ask.id,
            Self::Question(ask) => &ask.id,
        }
    }

    fn session_id(&self) -> &str {
        match self {
            Self::Permission(ask) => &ask.session_id,
            Self::Question(ask) => &ask.session_id,
        }
    }

    pub(super) fn validate_answer(&self, answer: &Answer<'_>) -> Result<()> {
        match (self, answer) {
            (Self::Permission(_), Answer::Permission(_))
            | (Self::Question(_), Answer::Question(None)) => Ok(()),
            (Self::Question(ask), Answer::Question(Some(answers))) => {
                if ask.questions.len() != answers.len()
                    || ask
                        .questions
                        .iter()
                        .zip(*answers)
                        .any(|(question, values)| {
                            (!question.multiple && values.len() > 1)
                                || values.iter().any(|value| {
                                    value.trim().is_empty()
                                        || (question.custom == Some(false)
                                            && !question
                                                .options
                                                .iter()
                                                .any(|option| option.label == *value))
                                })
                        })
                {
                    return Err(Error::InvalidInput(
                        "Invalid answers to the OpenCode questions",
                    ));
                }
                Ok(())
            }
            _ => Err(Error::UnknownPermission),
        }
    }
}

impl Adapter {
    pub(super) fn question_requests(&self) -> Result<Vec<QuestionRequest>> {
        if self.contract == Contract::Api {
            return self.api_questions();
        }
        self.json(
            "list pending questions",
            Method::GET,
            &["question"],
            &[],
            None,
        )
    }

    pub(super) fn pending_turn(
        &self,
        owner: &Owner,
        root: &Session,
        tasks: &HashSet<String>,
    ) -> Result<Vec<NativeAsk>> {
        self.pending_turn_in(self.mutable_session(owner, root)?, tasks)
    }

    pub(super) fn pending_turn_in(
        &self,
        root: &str,
        tasks: &HashSet<String>,
    ) -> Result<Vec<NativeAsk>> {
        let requests = self
            .permission_requests()?
            .into_iter()
            .map(NativeAsk::Permission)
            .chain(
                self.question_requests()?
                    .into_iter()
                    .map(NativeAsk::Question),
            );
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut verified = HashMap::from([(root.to_owned(), true)]);
        let mut owned = Vec::new();
        for mut ask in requests {
            let session = ask.session_id();
            let belongs = match verified.get(session) {
                Some(&belongs) => belongs,
                None => {
                    // OpenCode 2 runs delegated sessions in the background, so
                    // no running tool of the turn names them.
                    let belongs = if self.contract == Contract::Api {
                        self.api_owns(session, root, deadline)?
                    } else {
                        self.child_of_current_task(session, root, tasks, deadline)?
                    };
                    verified.insert(session.to_owned(), belongs);
                    belongs
                }
            };
            if belongs {
                check_id(
                    ask.id(),
                    match ask {
                        NativeAsk::Permission(_) => "per_",
                        NativeAsk::Question(_) if self.contract == Contract::Api => "frm_",
                        NativeAsk::Question(_) => "que_",
                    },
                )?;
                if self.contract == Contract::Sessions
                    && let NativeAsk::Permission(permission) = &mut ask
                {
                    self.verify_v1_shell_directory(permission);
                }
                owned.push(ask);
            }
        }
        Ok(owned)
    }

    fn child_of_current_task(
        &self,
        session: &str,
        root: &str,
        tasks: &HashSet<String>,
        deadline: Instant,
    ) -> Result<bool> {
        if tasks.is_empty() {
            return Ok(false);
        }
        let mut seen = HashSet::new();
        let mut current = session.to_owned();
        while seen.insert(current.clone()) {
            if Instant::now() >= deadline {
                return Err(Error::InvalidResponse(
                    "OpenCode task ownership could not be verified in time",
                ));
            }
            let native = match self.native_session(&current) {
                Ok(native) => native,
                Err(Error::NativeStatus {
                    status: StatusCode::NOT_FOUND,
                    ..
                }) => return Ok(false),
                Err(error) => return Err(error),
            };
            match native.parent_id {
                Some(parent) if parent == root => return Ok(tasks.contains(&current)),
                Some(parent) => current = parent,
                None => return Ok(false),
            }
        }
        Ok(false)
    }

    pub(super) fn answer_native(&self, ask: &NativeAsk, answer: Answer<'_>) -> Result<()> {
        match answer {
            Answer::Permission(decision) => self.reply(ask.session_id(), ask.id(), decision),
            Answer::Question(values) => {
                if let (Contract::Api, NativeAsk::Question(form)) = (self.contract, ask) {
                    return self.api_answer_question(form, values);
                }
                let (action, body) = match values {
                    Some(values) => ("reply", Some(json!({"answers": values}))),
                    None => ("reject", None),
                };
                let acknowledged: bool = self.json(
                    "resolve a question",
                    Method::POST,
                    &["question", ask.id(), action],
                    &[],
                    body,
                )?;
                if acknowledged {
                    Ok(())
                } else {
                    Err(Error::InvalidResponse(
                        "OpenCode did not acknowledge the question reply",
                    ))
                }
            }
        }
    }

    pub(super) fn reject_native(&self, ask: &NativeAsk) -> Result<()> {
        self.answer_native(
            ask,
            match ask {
                NativeAsk::Permission(_) => Answer::Permission(Decision::Reject),
                NativeAsk::Question(_) => Answer::Question(None),
            },
        )
    }
}
