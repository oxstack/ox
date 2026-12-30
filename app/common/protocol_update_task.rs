//! One request at a time per host. Rendering only schedules work. A background
//! window resumes status reads when it becomes active again.
use crate::protocol_update::Recovery;
use gpui::{Context, Window};
use ox_host_web::host_updates::{Command, Status};
use std::io;

pub(crate) trait UpdateView: Sized + 'static {
    fn recovery(&mut self) -> &mut Recovery;
    fn binding(&self) -> String;
    fn request_update(
        &self,
        command: Command,
    ) -> impl FnOnce() -> io::Result<Status> + Send + 'static;
    fn reconnect_host(&mut self, window: &mut Window, cx: &mut Context<Self>);

    fn run_update(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.recovery().busy {
            return;
        }
        let binding = self.binding();
        let request = self.request_update(command);
        let state = self.recovery();
        let poll_delay = state.updating.then(|| state.poll_delay());
        let reconnect_after_check = state.error.is_some();
        state.begin(command);
        cx.spawn_in(window, async move |this, cx| {
            if let Some(delay) = poll_delay {
                cx.background_executor().timer(delay).await;
                if !this
                    .update_in(cx, |view, window, _| {
                        if view.binding() != binding {
                            return false;
                        }
                        if !window.is_window_active() {
                            view.recovery().busy = false;
                            return false;
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let result = cx
                .background_executor()
                .spawn(async move { request() })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                if view.binding() != binding {
                    return;
                }
                let state = view.recovery();
                let reconnect = state.updating || reconnect_after_check;
                if !state.finish(command, result) && reconnect && state.error.is_none() {
                    view.reconnect_host(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}
