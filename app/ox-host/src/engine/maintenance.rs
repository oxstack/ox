use super::*;
use ox_desk_core::modes::ModeRequest;
use ox_host_web::maintenance::{Request, call};

impl Engine {
    pub(super) fn host_maintenance(
        &mut self,
        caller: &Caller,
        host: String,
        request: Value,
        reply: Replier,
    ) -> io::Result<()> {
        if matches!(caller, Caller::Linked { .. }) {
            return self.answer(
                reply,
                Err("Discover maintenance from the host running your session.".into()),
            );
        }
        let Ok(request) = serde_json::from_value::<Request>(request) else {
            return self.answer(reply, Err("Unknown host maintenance request.".into()));
        };
        let level = match self.worker_source(caller, ModeRequest::Inherit) {
            Ok((_, _, level, _)) => level,
            Err(error) => return self.answer(reply, Err(error)),
        };
        if matches!(request, Request::Reclaim { .. })
            && level.is_none_or(|level| level < Level::Write)
        {
            return self.answer(
                reply,
                Err("Disk cleanup needs a write-capable session on this host.".into()),
            );
        }
        let registry = self.host_dir.join("worker-links.json");
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = call(&registry, &host, request).map_err(|error| {
                let message = error.to_string();
                if let Request::Reclaim { id } | Request::CheckProject { id } = request {
                    format!("{message} Check the outcome with the same operation ID {id} before starting another operation.")
                } else {
                    message
                }
            });
            let _ = tx.send(Message::HostMaintenanceReply(reply, result));
        });
        Ok(())
    }
}
