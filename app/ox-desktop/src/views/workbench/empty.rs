//! The draft and its host, repository and agent share one reading column.
use super::Workbench;
use crate::appearance::{Palette, Step};
use crate::kit::{SPACE_S, col, row, toolbar_button};
use gpui::{prelude::FluentBuilder, *};
use ox_desk_core::runtime::{Billing, Runtime};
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

/// Steps of one trot across the picture, and how long each shows.
const TROT_STEPS: u8 = 32;
const TROT_STEP: std::time::Duration = std::time::Duration::from_millis(90);

/// Every so many clicks the ox jumps instead of trotting.
const CLICKS_TO_JUMP: u8 = 5;

/// The sprite has eight poses, so a longer walk repeats them.
fn trot_pose(step: u8) -> u8 {
    step % 8
}

impl Workbench {
    /// One trot from left to right, then the ox is gone. With reduced motion it stands
    /// in the middle for as long. The fifth click starts Ox Jump.
    fn start_trot(&mut self, motion: bool, cx: &mut Context<Self>) {
        self.mascot_clicks += 1;
        if self.mascot_clicks == CLICKS_TO_JUMP {
            self.mascot_clicks = 0;
            self.trot = None;
            self._trot = Task::ready(());
            cx.emit(super::OpenArcade(
                ox_desk_core::pocket_arcade::CartridgeGame::OxJump,
            ));
            cx.notify();
            return;
        }
        self.trot = Some(if motion { 0 } else { TROT_STEPS / 2 });
        self._trot = cx.spawn(async move |this, cx| {
            if motion {
                for step in 1..TROT_STEPS {
                    cx.background_executor().timer(TROT_STEP).await;
                    let shown = this.update(cx, |s, cx| {
                        s.trot = Some(step);
                        cx.notify();
                    });
                    if shown.is_err() {
                        return;
                    }
                }
                cx.background_executor().timer(TROT_STEP).await;
            } else {
                cx.background_executor()
                    .timer(TROT_STEP * u32::from(TROT_STEPS))
                    .await;
            }
            let _ = this.update(cx, |s, cx| {
                s.trot = None;
                cx.notify();
            });
        });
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
        let trot = self.trot;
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
                .on_click(cx.listener(move |s, _, _, cx| s.start_trot(p.motion, cx)))
                .child(img(WORKSTATION.clone()).size_full())
                .when_some(trot, |v, step| {
                    v.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left(px(f32::from(step) * art_width / TROT_STEPS as f32))
                            .child(crate::activity::ox(p, trot_pose(step), 2.)),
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
