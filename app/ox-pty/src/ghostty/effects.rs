use super::{Effects, Engine, checked, ffi::*};
use ox_terminal_grid::{
    AuthorizedClipboardRead, ClipboardContent, ClipboardLocation, ClipboardRead, ClipboardWrite,
    PromptEvent, PromptKind, TerminalEffect,
};
use std::{
    ffi::{c_int, c_void},
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{from_mut, null},
    slice,
};

const OPT_BELL: c_int = 3;
const OPT_TITLE_CHANGED: c_int = 6;
const OPT_PWD_CHANGED: c_int = 26;
const OPT_CLIPBOARD_WRITE: c_int = 27;
const OPT_NOTIFICATION: c_int = 30;
const OPT_CLIPBOARD_READ: c_int = 39;
const OPT_SEMANTIC_PROMPT: c_int = 43;

pub type EffectHandler = Box<dyn FnMut(TerminalEffect) + Send>;
pub type ClipboardWriter = Box<dyn FnMut(ClipboardWrite) -> bool + Send>;
pub type ClipboardReadAuthorizer = Box<dyn FnMut(ClipboardRead) -> ClipboardReadDecision + Send>;

pub enum ClipboardReadDecision {
    Allow(AuthorizedClipboardRead),
    Deny,
    /// The embedder will send the OSC 52 response after obtaining consent.
    DeferOsc52,
}

/// Callbacks run synchronously during VT processing, while the Screen is locked.
/// Dispatch UI work without waiting for the UI thread or calling back into the terminal.
#[derive(Default)]
pub struct TerminalHooks {
    pub effect: Option<EffectHandler>,
    /// Return true only after successfully applying the requested write.
    pub clipboard_write: Option<ClipboardWriter>,
    /// Decide each request explicitly. Only OSC 52 replies can be deferred.
    /// A session grant from the terminal never substitutes for this callback.
    pub clipboard_read: Option<ClipboardReadAuthorizer>,
}

impl Engine {
    pub(super) fn install_effect_callbacks(&self) -> io::Result<()> {
        for (option, callback) in [
            (OPT_BELL, bell as *const c_void),
            (OPT_TITLE_CHANGED, title as *const c_void),
            (OPT_PWD_CHANGED, pwd as *const c_void),
            (OPT_CLIPBOARD_WRITE, clipboard_write as *const c_void),
            (OPT_NOTIFICATION, notification as *const c_void),
            (OPT_CLIPBOARD_READ, clipboard_read as *const c_void),
            (OPT_SEMANTIC_PROMPT, semantic_prompt as *const c_void),
        ] {
            checked("effect callback", unsafe {
                ghostty_terminal_set(self.terminal, option, callback)
            })?;
        }
        Ok(())
    }

    pub(crate) fn set_hooks(&mut self, hooks: TerminalHooks) {
        unsafe { self.effects.as_mut() }.hooks = hooks;
    }

    pub(crate) fn title(&self) -> io::Result<String> {
        terminal_string(self.terminal, DATA_TITLE)
    }

    pub(crate) fn working_directory(&self) -> io::Result<String> {
        terminal_string(self.terminal, DATA_PWD)
    }
}

fn terminal_string(terminal: Handle, key: c_int) -> io::Result<String> {
    let mut value = Utf8 {
        ptr: null(),
        len: 0,
    };
    checked("terminal string", unsafe {
        ghostty_terminal_get(terminal, key, from_mut(&mut value).cast())
    })?;
    Ok(unsafe { value.text() })
}

impl Utf8 {
    /// Ghostty borrows both its outgoing strings and the strings it receives in a reply.
    fn borrowed(bytes: &[u8]) -> Self {
        Self {
            ptr: bytes.as_ptr(),
            len: bytes.len(),
        }
    }

    unsafe fn bytes(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    unsafe fn text(&self) -> String {
        String::from_utf8_lossy(unsafe { self.bytes() }).into_owned()
    }
}

fn emit(userdata: *mut c_void, effect: impl FnOnce() -> Option<TerminalEffect>) {
    // Ghostty calls synchronously with the registered, exclusively owned state.
    let hooks = &mut unsafe { &mut *userdata.cast::<Effects>() }.hooks;
    if let Some(handler) = &mut hooks.effect {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Some(effect) = effect() {
                handler(effect);
            }
        }));
    }
}

unsafe extern "C" fn bell(_: Handle, userdata: *mut c_void) {
    emit(userdata, || Some(TerminalEffect::Bell));
}

unsafe extern "C" fn title(terminal: Handle, userdata: *mut c_void) {
    emit(userdata, || {
        terminal_string(terminal, DATA_TITLE)
            .ok()
            .map(TerminalEffect::TitleChanged)
    });
}

unsafe extern "C" fn pwd(terminal: Handle, userdata: *mut c_void) {
    emit(userdata, || {
        terminal_string(terminal, DATA_PWD)
            .ok()
            .map(TerminalEffect::WorkingDirectoryChanged)
    });
}

unsafe extern "C" fn notification(_: Handle, userdata: *mut c_void, notice: *const Notification) {
    emit(userdata, || {
        let notice = unsafe { &*notice };
        Some(TerminalEffect::Notification {
            title: unsafe { notice.title.text() },
            body: unsafe { notice.body.text() },
        })
    });
}

unsafe extern "C" fn semantic_prompt(
    _: Handle,
    userdata: *mut c_void,
    event: *const SemanticPrompt,
) {
    emit(userdata, || {
        let event = unsafe { &*event };
        let prompt = match event.kind {
            1 => PromptEvent::Start(match event.prompt_kind {
                0 => PromptKind::Primary,
                1 => PromptKind::Right,
                2 => PromptKind::Continuation,
                3 => PromptKind::Secondary,
                _ => return None,
            }),
            2 => PromptEvent::InputStart,
            3 => PromptEvent::OutputStart {
                command: unsafe { event.command.text() },
            },
            4 => PromptEvent::CommandEnd {
                exit_code: event.has_exit_code.then_some(event.exit_code),
                error: unsafe { event.error.text() },
            },
            _ => return None,
        };
        Some(TerminalEffect::Prompt(prompt))
    });
}

fn clipboard_location(value: c_int) -> Option<ClipboardLocation> {
    match value {
        0 => Some(ClipboardLocation::Standard),
        1 => Some(ClipboardLocation::Selection),
        2 => Some(ClipboardLocation::Primary),
        _ => None,
    }
}

unsafe extern "C" fn clipboard_write(
    _: Handle,
    userdata: *mut c_void,
    request: *const WriteRequest,
) {
    let request = unsafe { &*request };
    let hooks = &mut unsafe { &mut *userdata.cast::<Effects>() }.hooks;
    let applied = catch_unwind(AssertUnwindSafe(|| {
        let Some((writer, location)) = hooks
            .clipboard_write
            .as_mut()
            .zip(clipboard_location(request.location))
        else {
            return false;
        };
        let contents = if request.contents_len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(request.contents, request.contents_len) }
        };
        writer(ClipboardWrite {
            location,
            program: unsafe { request.name.text() },
            contents: contents
                .iter()
                .map(|content| ClipboardContent {
                    mime: unsafe { content.mime.text() },
                    data: unsafe { content.data.bytes() }.to_vec(),
                })
                .collect(),
        })
    }))
    .unwrap_or(false);
    unsafe {
        (request.reply)(
            request,
            &WriteReply {
                size: size_of::<WriteReply>(),
                result: c_int::from(!applied),
                remember: false,
            },
        );
    }
}

unsafe extern "C" fn clipboard_read(_: Handle, userdata: *mut c_void, request: *const ReadRequest) {
    let request = unsafe { &*request };
    let hooks = &mut unsafe { &mut *userdata.cast::<Effects>() }.hooks;
    let authorized = catch_unwind(AssertUnwindSafe(|| {
        let authorize = hooks.clipboard_read.as_mut()?;
        let location = clipboard_location(request.location)?;
        let mimes = if request.mimes_len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(request.mimes, request.mimes_len) }
        };
        Some(authorize(ClipboardRead {
            location,
            program: unsafe { request.name.text() },
            mimes: mimes.iter().map(|mime| unsafe { mime.text() }).collect(),
            list_available: request.list,
        }))
    }))
    .ok()
    .flatten()
    .unwrap_or(ClipboardReadDecision::Deny);
    // Complete Ghostty's synchronous callback without sending its empty OSC 52
    // response to the PTY. The callback's borrowed reply state cannot outlive it.
    let deferred = matches!(authorized, ClipboardReadDecision::DeferOsc52)
        && !request.list
        && unsafe { request.name.text() }.is_empty();
    let authorized = match authorized {
        ClipboardReadDecision::Allow(value) => Some(value),
        _ => None,
    };
    let mut contents = Vec::new();
    let mut available = Vec::new();
    if let Some(authorized) = &authorized {
        contents.extend(authorized.contents.iter().map(|content| Content {
            mime: Utf8::borrowed(content.mime.as_bytes()),
            data: Utf8::borrowed(&content.data),
        }));
        available.extend(
            authorized
                .available
                .iter()
                .map(|mime| Utf8::borrowed(mime.as_bytes())),
        );
    }
    unsafe {
        let effects = userdata.cast::<Effects>();
        (*effects).suppress_pty_reply = deferred;
        (request.reply)(
            request,
            &ReadReply {
                size: size_of::<ReadReply>(),
                result: c_int::from(authorized.is_none()),
                contents: contents.as_ptr(),
                contents_len: contents.len(),
                available: available.as_ptr(),
                available_len: available.len(),
                remember: false,
            },
        );
        (*effects).suppress_pty_reply = false;
    }
}

#[repr(C)]
struct Notification {
    title: Utf8,
    body: Utf8,
}

#[repr(C)]
struct SemanticPrompt {
    kind: c_int,
    prompt_kind: c_int,
    has_exit_code: bool,
    exit_code: i32,
    command: Utf8,
    error: Utf8,
}

#[repr(C)]
struct Content {
    mime: Utf8,
    data: Utf8,
}

#[repr(C)]
struct WriteRequest {
    location: c_int,
    contents: *const Content,
    contents_len: usize,
    name: Utf8,
    granted: bool,
    can_remember: bool,
    ctx: *const c_void,
    reply: unsafe extern "C" fn(*const WriteRequest, *const WriteReply),
}

#[repr(C)]
struct WriteReply {
    size: usize,
    result: c_int,
    remember: bool,
}

#[repr(C)]
struct ReadRequest {
    location: c_int,
    mimes: *const Utf8,
    mimes_len: usize,
    list: bool,
    name: Utf8,
    granted: bool,
    can_remember: bool,
    ctx: *const c_void,
    reply: unsafe extern "C" fn(*const ReadRequest, *const ReadReply),
}

#[repr(C)]
struct ReadReply {
    size: usize,
    result: c_int,
    contents: *const Content,
    contents_len: usize,
    available: *const Utf8,
    available_len: usize,
    remember: bool,
}
