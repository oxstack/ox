use super::*;
use crate::appearance::Step;
use crate::settings::protocol::Document;
use gpui_component::input::{Textarea, TextareaState};

pub(super) struct Advanced {
    documents: Vec<(Document, Entity<TextareaState>)>,
    selected: usize,
    conflict_revision: Option<String>,
}
impl Advanced {
    pub(super) fn unsaved(&self, cx: &App) -> bool {
        self.documents
            .iter()
            .any(|(doc, field)| field.read(cx).value().as_ref() != doc.text.as_str())
    }
}
impl Preferences {
    pub(super) fn open_advanced(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.goto(Page::Advanced, cx);
        self.begin(Activity::Reading, Page::Advanced, cx);
        let link = self.link.clone();
        cx.spawn_in(w, async move |view, cx| {
            let docs = cx
                .background_executor()
                .spawn(async move { link.request::<Vec<Document>>(Request::ReadAdvanced) })
                .await;
            let _ = view.update_in(cx, |s, w, cx| {
                s.saving = false;
                match docs {
                    Ok(docs) => {
                        s.install_documents(docs, None, w, cx);
                        cx.notify();
                    }
                    Err(e) => s.report(Page::Advanced, Err(e), "", cx),
                }
            });
        })
        .detach();
    }
    fn install_documents(
        &mut self,
        docs: Vec<Document>,
        saved: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut previous = self.advanced.take();
        let selected = previous
            .as_ref()
            .and_then(|a| a.documents.get(a.selected))
            .map(|(d, _)| d.id.clone());
        let mut documents = Vec::with_capacity(docs.len());
        for doc in docs {
            if let Some(previous) = previous.as_mut()
                && let Some(index) = previous
                    .documents
                    .iter()
                    .position(|(old, _)| old.id == doc.id)
            {
                let (old, field) = previous.documents.remove(index);
                if saved != Some(&doc.id) && field.read(cx).value().as_ref() != old.text.as_str() {
                    documents.push((old, field));
                    continue;
                }
                field.update(cx, |f, cx| f.set_value(doc.text.clone(), window, cx));
                documents.push((doc, field));
            } else {
                let field =
                    cx.new(|cx| TextareaState::new(window, cx).default_value(doc.text.clone()));
                documents.push((doc, field));
            }
        }
        let selected = documents
            .iter()
            .position(|(d, _)| Some(&d.id) == selected.as_ref())
            .unwrap_or(0);
        self.advanced = Some(Advanced {
            documents,
            selected,
            conflict_revision: None,
        });
    }
    fn save_advanced(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(a) = &self.advanced else { return };
        let Some((d, field)) = a.documents.get(a.selected) else {
            return;
        };
        let req = Request::SaveAdvanced {
            id: d.id.clone(),
            revision: a
                .conflict_revision
                .clone()
                .unwrap_or_else(|| d.revision.clone()),
            original: d.text.clone(),
            text: field.read(cx).value().to_string(),
        };
        let id = d.id.clone();
        self.begin(Activity::Saving, Page::Advanced, cx);
        let link = self.link.clone();
        cx.spawn_in(w, async move |view, cx| {
            let result = cx.background_executor().spawn(async move {
                match link.request::<model::Outcome>(req)? {
                    model::Outcome::ChangedOnDisk { revision } => Ok(Err(revision)),
                    model::Outcome::Applied => {
                        let docs = link.request::<Vec<Document>>(Request::ReadAdvanced)?;
                        Ok(Ok((docs, link.settings()?)))
                    }
                }
            }).await;
            let _ = view.update_in(cx, |s, window, cx| {
                s.saving = false;
                match result {
                    Ok(Ok((docs, rows))) => {
                        s.install_documents(docs, Some(&id), window, cx);
                        s.install(rows, Refresh::Page(Page::Advanced), window, cx);
                        if s.notices.unreadable.is_none() {
                            s.report(Page::Advanced, Ok(()), "Document saved.", cx);
                            s.saved = true;
                        }
                    }
                    Ok(Err(revision)) => {
                        if let Some(a) = &mut s.advanced {
                            a.conflict_revision = Some(revision);
                        }
                        s.report(Page::Advanced, Err("Changed on disk. Your text is still here. Save again to reapply your edits to the new revision, or discard the text and reload.".into()), "", cx);
                    }
                    Err(e) => s.report(Page::Advanced, Err(e), "", cx),
                }
            });
        }).detach();
    }
    pub(super) fn advanced_page(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let Some(a) = &self.advanced else {
            if self.saving {
                return div().child("Loading settings documents…");
            }
            return crate::kit::col()
                .gap_3()
                .items_start()
                .child("Settings documents unavailable.")
                .child(crate::kit::button(
                    p,
                    "retry-documents",
                    "Retry",
                    false,
                    true,
                    cx.listener(|s, _, w, cx| s.open_advanced(w, cx)),
                ));
        };
        let mut tabs = div().flex().flex_wrap().gap_1();
        for (i, (doc, _)) in a.documents.iter().enumerate() {
            tabs = tabs.child(super::rail::segmented_button(
                p,
                ("document", i),
                doc.title.clone(),
                i == a.selected,
                !self.saving,
                cx.listener(move |s, _, _, cx| {
                    if s.saving {
                        return;
                    }
                    if let Some(a) = s.advanced.as_mut() {
                        a.selected = i;
                        a.conflict_revision = None;
                    }
                    s.notices.clear(Page::Advanced);
                    cx.notify();
                }),
            ));
        }
        let mut view=div().flex().flex_col().gap_3().child(tabs)
            .child(div().text_size(p.text(Step::Ui)).text_color(rgb(p.muted)).child("Edit provider, search and model settings as text. Private values and unrecognized registry fields stay in the saved file."));
        if let Some((doc, field)) = a.documents.get(a.selected) {
            view = view
                .child(doc.id.clone())
                .child(
                    div()
                        .h(px(330.))
                        .child(Textarea::new(field).readonly(self.saving).h_full()),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(crate::kit::button(
                            p,
                            "save-document",
                            "Save document",
                            true,
                            !self.saving,
                            cx.listener(|s, _, w, cx| s.save_advanced(w, cx)),
                        ))
                        .child(crate::kit::button(
                            p,
                            "reload-documents",
                            "Discard text and reload",
                            false,
                            !self.saving,
                            cx.listener(|s, _, w, cx| {
                                if s.saving {
                                    return;
                                }
                                if let Some((doc, field)) = s
                                    .advanced
                                    .as_ref()
                                    .and_then(|a| a.documents.get(a.selected))
                                {
                                    field.update(cx, |e, cx| e.set_value(doc.text.clone(), w, cx));
                                }
                                s.open_advanced(w, cx)
                            }),
                        )),
                );
        }
        view
    }
}
