//! Codex delivers async questions as completed agent messages. There is no
//! server request to answer. Project a form while the agent keeps working and
//! deliver the answer through the same billing-checked send/steer as text.
use super::Store;
use crate::{
    asks::{Ask, Decision},
    changed::Changed,
    codex::activity::{Activity, Change},
    runtime::RequestId,
};
use std::io;

impl Store {
    pub(super) fn observe_async_questions(&mut self, activity: &mut Activity) {
        let Change::Item {
            row,
            completed: true,
        } = &mut activity.change
        else {
            if matches!(
                &activity.change,
                Change::TurnCompleted {
                    interrupted: true,
                    ..
                } | Change::TurnCompleted { error: Some(_), .. }
            ) {
                self.retire_async_questions(&activity.thread);
            }
            return;
        };
        if row.questions.is_empty()
            || !self.has_live_session(&activity.thread)
            || self.is_native_live(&activity.thread)
        {
            return;
        }
        let transcript = self
            .transcripts
            .get_mut(&activity.thread)
            .expect("live Codex session");
        if !transcript
            .async_question_items
            .insert(crate::transcript::ItemKey {
                turn: activity.turn.clone(),
                item: row.id.clone(),
            })
        {
            return;
        }
        self.asks.push(Ask {
            reply_as_message: true,
            elicit_fields: Vec::new(),
            id: RequestId::Text(format!(
                "ox-question:{}",
                serde_json::json!([activity.thread, activity.turn, row.id])
            )),
            thread: Some(activity.thread.clone()),
            turn: Some(activity.turn.clone()),
            item: Some(row.id.clone()),
            command: None,
            title: "Codex has a question".into(),
            detail: String::new(),
            questions: std::mem::take(&mut row.questions),
            decisions: vec![Decision::new("Dismiss", serde_json::Value::Null)],
            lock_screen: None,
            secret: None,
        });
        self.changed.mark(Changed::ASK);
    }

    pub(super) fn retire_async_questions(&mut self, thread: &str) {
        let count = self.asks.len();
        self.asks
            .retain(|ask| !ask.reply_as_message || ask.thread.as_deref() != Some(thread));
        if self.asks.len() != count {
            self.changed.mark(Changed::ASK);
        }
    }

    pub(super) fn reply_to_async_question(
        &mut self,
        pos: usize,
        values: &[String],
    ) -> io::Result<()> {
        let ask = &self.asks[pos];
        ask.form_answer(values)?;
        let thread = ask.thread.clone().expect("async question thread");
        if !self.can_send(Some(&thread)) {
            return Err(io::Error::other(
                "Wait for the conversation to be ready to receive your answer.",
            ));
        }
        let reply = ask
            .questions
            .iter()
            .zip(values)
            .map(|(q, answer)| {
                let quoted = q
                    .question
                    .lines()
                    .map(|line| format!("> {line}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("{quoted}\n\n{answer}")
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let ask = self.asks.remove(pos);
        self.changed.mark(Changed::ASK);
        self.send_async_answer(ask, &thread, reply)
    }
}
