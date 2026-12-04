use ox_desk_core::settings_protocol::model::Secret;
use std::{
    io,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[cfg(target_os = "android")]
use android as platform;
#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "ios")]
use ios as platform;
#[cfg(target_os = "ios")]
mod ios;

struct Pending {
    ticket: u64,
    reply: flume::Sender<Option<Secret>>,
}

static ACTIVE: Mutex<Option<Pending>> = Mutex::new(None);
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

pub(super) struct Prompt {
    ticket: u64,
    reply: flume::Receiver<Option<Secret>>,
}

impl Prompt {
    pub(super) async fn result(&self) -> Option<Secret> {
        self.reply.recv_async().await.ok().flatten()
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        if take(self.ticket).is_some() {
            platform::dismiss(self.ticket);
        }
    }
}

pub(super) fn open(title: &str, detail: &str) -> io::Result<Prompt> {
    let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
    let (reply, receiver) = flume::bounded(1);
    {
        let mut active = ACTIVE.lock().expect("provider key prompt lock");
        if active.is_some() {
            return Err(io::Error::other("Another API key prompt is already open."));
        }
        *active = Some(Pending { ticket, reply });
    }
    let prompt = Prompt {
        ticket,
        reply: receiver,
    };
    platform::present(ticket, title, detail)?;
    Ok(prompt)
}

fn take(ticket: u64) -> Option<Pending> {
    let mut active = ACTIVE.lock().expect("provider key prompt lock");
    if active
        .as_ref()
        .is_some_and(|pending| pending.ticket == ticket)
    {
        return active.take();
    }
    None
}

fn finish(ticket: u64, value: Option<String>) {
    let value = value.map(Secret::from);
    if let Some(pending) = take(ticket) {
        let _ = pending.reply.try_send(value);
    }
}
