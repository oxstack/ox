//! The draft and its host, repository and agent share one reading column.
use super::Workbench;
use crate::appearance::{Palette, Step};
use crate::kit::{SPACE_S, col, row, toolbar_button};
use gpui::{prelude::FluentBuilder, *};
use ox_desk_core::{
    activity::Pet,
    runtime::{Billing, Runtime},
};
use std::sync::{Arc, LazyLock};

// All panes share one GPUI image identity, including after a tab switch.
static WORKSTATION: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../../assets/workstation.png").to_vec(),
    ))
});

/// Ask the host to open its folder picker, so a user with no thread can open a project.
pub(in crate::views) struct OpenProject;
impl EventEmitter<OpenProject> for Workbench {}

/// The ox that trots past the workstation when it is clicked.
#[derive(Default)]
pub(super) struct Mascot {
    pet: Pet,
    /// Steps taken on the way across. None until the first click.
    step: Option<u8>,
    trot: Option<Task<()>>,
}

impl Mascot {
    /// Two seconds from one edge of the picture to the other.
    const STEPS: u8 = 16;

    /// One more step. Returns whether there is further to go.
    fn advance(&mut self) -> bool {
        let step = self.step.map_or(0, |step| (step + 1).min(Self::STEPS));
        self.step = Some(step);
        step < Self::STEPS
    }

    /// How far across the ox is, from 0 to 1, and its pose. It stands still at the far edge.
    fn pose(&self) -> Option<(f32, u8)> {
        let step = self.step?;
        let frame = if step == Self::STEPS { 0 } else { step % 8 };
        Some((f32::from(step) / f32::from(Self::STEPS), frame))
    }
}

impl Workbench {
    /// Pet the ox and let it trot across once. With motion off it appears at the far edge.
    fn pet_mascot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mascot.pet.pet();
        if !Palette::get(cx).motion {
            self.mascot.step = Some(Mascot::STEPS);
        } else if self.mascot.trot.is_none() {
            self.mascot.step = Some(0);
            self.mascot.trot = Some(cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(125))
                        .await;
                    let more = this.update_in(cx, |s, window, cx| {
                        let more = s.mascot.advance();
                        cx.notify();
                        if !more || !window.is_window_active() {
                            s.mascot.step = Some(Mascot::STEPS);
                            s.mascot.trot = None;
                            return false;
                        }
                        true
                    });
                    if !more.unwrap_or(false) {
                        return;
                    }
                }
            }));
        }
        cx.notify();
    }

    pub(super) fn empty_state(
        &mut self,
        p: Palette,
        dock: Div,
        height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let project = self
            .project
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.project.display().to_string());
        let billing = match &self.route.billing {
            Billing::Subscription => self.route.label(),
            Billing::Api(alias) => format!("API · {alias}"),
        };
        let host = self
            .link
            .remote()
            .map_or("This computer", |host| host.name.as_str());
        let roomy = self.pane_width >= px(575.) && height >= px(565.);
        let short = height < px(430. * p.text_base as f32 / 16.);
        let mascot = self.mascot.pose();
        let heart = self.mascot.pet.heart();
        let choose_project =
            self.link.remote().is_none() && crate::platform::onboarding::is_home(&self.project);
        let offer_setup = !choose_project
            && self.store.as_ref().is_some_and(|store| {
                store.state() == &ox_desk_core::store::Connection::Ready
                    && store.selected().is_none()
                    && store.draft(None).trim().is_empty()
            });
        let heading = col()
            .flex_1()
            .min_w_0()
            .gap(px(7.))
            .child(
                row()
                    .gap(px(SPACE_S))
                    .child(div().w(px(18.)).h(px(2.)).bg(rgb(p.accent)))
                    .child(
                        div()
                            .font_family(crate::appearance::LABEL_FONT)
                            .text_size(p.text(Step::Label))
                            .text_color(rgb(p.muted))
                            .truncate()
                            .child(project),
                    ),
            )
            .child(
                div()
                    .text_size(if short {
                        p.text(Step::Title)
                    } else {
                        p.text(Step::Display) * 1.22
                    })
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.fg))
                    .child("Start a thread"),
            )
            .when(!short, |v| {
                v.child(
                    row()
                        .min_w_0()
                        .gap(px(SPACE_S))
                        .child(crate::activity::cartridge(
                            p,
                            crate::activity::cartridge_for_route(&self.route),
                            true,
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(p.text(Step::Ui))
                                .text_color(rgb(p.muted))
                                .child(format!(
                                    "{} · {billing} · {host}",
                                    self.route.runtime.name()
                                )),
                        ),
                )
            });
        let art_width = if roomy { 220. } else { 80. };
        let hero = row().w_full().gap(px(12.)).child(heading).child(
            div()
                .id("empty-mascot")
                .relative()
                .w(px(art_width))
                .h(px(art_width * (300. / 441.)))
                .flex_shrink_0()
                .cursor_pointer()
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new("Click to trot").build(window, cx)
                })
                .on_click(cx.listener(|s, _, window, cx| s.pet_mascot(window, cx)))
                .child(img(WORKSTATION.clone()).size_full())
                .when_some(mascot, |v, (across, frame)| {
                    v.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left(px((across * (art_width - 40.)).round()))
                            .when(heart, |ox| {
                                ox.child(
                                    div()
                                        .absolute()
                                        .top(px(-12.))
                                        .left(px(24.))
                                        .child(crate::activity::heart(p)),
                                )
                            })
                            .child(crate::activity::ox(p, frame, 2.)),
                    )
                }),
        );
        let actions = row().w_full().flex_wrap().gap(px(SPACE_S))
            .when(choose_project, |view| {
                view.child(toolbar_button(
                    p,
                    "choose-project",
                    "Choose project folder…",
                    true,
                    cx.listener(|_, _, _, cx| cx.emit(OpenProject)),
                ))
            })
            .when(offer_setup, |view| {
                view.child(toolbar_button(
                    p, "project-setup-starter", "Get project setup help", true,
                    cx.listener(|s, _, _, cx| {
                        if let Some(store) = s.store.as_mut()
                            && store.selected().is_none()
                            && store.draft(None).trim().is_empty()
                        {
                            store.edit(None, "Help me set up this project. Read its setup instructions, check the prerequisites, and explain the next steps. Ask before changing my machine or installing anything.".into());
                            s.focus_editor_for = Some(None);
                            cx.notify();
                        }
                    }),
                ))
            })
            .child(div().flex_1())
            .when(!short, |v| v.child(div().text_size(p.text(Step::Meta)).text_color(rgb(p.quiet()))
                .child(if self.route.runtime == Runtime::OpenCode {
                    "Type /model to choose a model"
                } else {
                    "Drop files   ·   @ mention   ·   / commands"
                })));
        col().flex_1().min_h_0().child(
            col()
                .id("new-thread-content")
                .size_full()
                .overflow_y_scroll()
                .child(div().flex_1())
                .child(
                    col()
                        .flex_shrink_0()
                        .w_full()
                        .gap(px(if short { 4. } else { 12. }))
                        .child(hero)
                        .child(dock)
                        .child(actions),
                )
                .child(div().flex_1()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::Mascot;

    #[test]
    fn a_click_takes_the_ox_all_the_way_across_and_then_it_stands_still() {
        let mut mascot = Mascot::default();
        assert_eq!(mascot.pose(), None);
        mascot.step = Some(0);
        let mut across = 0.;
        while mascot.advance() {
            let (now, _) = mascot.pose().unwrap();
            assert!(now > across && now < 1.);
            across = now;
        }
        assert_eq!(mascot.pose(), Some((1., 0)));
        assert!(!mascot.advance());
        assert_eq!(mascot.pose(), Some((1., 0)));
    }
}
