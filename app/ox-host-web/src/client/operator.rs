//! A typed session on the signed operator WebSocket.
//!
//! Interactive shells start on open. Supplied commands still require the
//! host's preview and a single Run answer.
use crate::terminal_protocol::{
    Event, Input, MAX_COLS, MAX_FRAME_BYTES, MAX_KEY_BYTES, MAX_ROWS, MIN_COLS, MIN_ROWS,
    TerminalKey, Viewport, WireViewport, scroll_allowed, size_allowed,
};
use ox_terminal_grid::{ViewportState, ViewportUpdate};
use std::{io, sync::Mutex, time::Duration};

#[derive(Default)]
pub(super) struct RemoteViewport {
    state: ViewportState,
    awaiting_full: bool,
}

pub(super) enum ViewportAction {
    Show(Viewport),
    Resync,
    Wait,
}

impl RemoteViewport {
    pub fn apply(&mut self, frame: WireViewport) -> ViewportAction {
        if self.awaiting_full && matches!(frame.update, ViewportUpdate::Delta(_)) {
            return ViewportAction::Wait;
        }
        if let Some(grid) = self.state.apply(frame.sequence, frame.update) {
            self.awaiting_full = false;
            ViewportAction::Show(Viewport {
                sequence: frame.sequence,
                grid: grid.clone(),
                echo: frame.echo,
                login_url: frame.login_url,
                scrolled_back: None,
                replaces_text: false,
            })
        } else if self.awaiting_full {
            ViewportAction::Wait
        } else {
            self.awaiting_full = true;
            ViewportAction::Resync
        }
    }
}

/// One connection to `/api/operator`, opened with a signed terminal proof.
///
/// Dropping this value detaches a running session. A provider sign-in ends with
/// its connection unless the host named it with [`Event::Login`].
pub struct Operator {
    input: flume::Sender<Input>,
    events: flume::Receiver<Event>,
    gate: Mutex<Gate>,
}

/// How far the host's review/start exchange has come on this connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    OpeningShell,
    AwaitingReview,
    Reviewed,
    Starting,
    Running,
    Closed,
}

struct Gate {
    phase: Phase,
}

impl Operator {
    #[cfg(test)]
    pub(crate) fn new(input: flume::Sender<Input>, events: flume::Receiver<Event>) -> Self {
        Self::with_review(input, events, true)
    }

    pub(crate) fn with_review(
        input: flume::Sender<Input>,
        events: flume::Receiver<Event>,
        review: bool,
    ) -> Self {
        Self {
            input,
            events,
            gate: Mutex::new(Gate {
                phase: if review {
                    Phase::AwaitingReview
                } else {
                    Phase::OpeningShell
                },
            }),
        }
    }

    /// The host's next frame, or `None` when the review, revocation, exit or
    /// the socket itself has ended it.
    pub async fn next(&self) -> Option<Event> {
        let Ok(event) = self.events.recv_async().await else {
            self.gate.lock().unwrap().close();
            return None;
        };
        self.gate.lock().unwrap().observe(&event);
        Some(event)
    }

    /// Receive without awaiting, for a caller that already drives its runtime.
    pub fn try_next(&self) -> Result<Event, flume::TryRecvError> {
        match self.events.try_recv() {
            Ok(event) => {
                self.gate.lock().unwrap().observe(&event);
                Ok(event)
            }
            Err(error) => {
                if matches!(error, flume::TryRecvError::Disconnected) {
                    self.gate.lock().unwrap().close();
                }
                Err(error)
            }
        }
    }

    /// Answer the preview the host is showing. This is the only frame that
    /// starts the process, so it is accepted once and only after a review.
    pub fn run(&self) -> io::Result<()> {
        let mut gate = self.gate.lock().unwrap();
        gate.can_run()?;
        self.input.try_send(Input::Run).map_err(queue_error)?;
        gate.phase = Phase::Starting;
        Ok(())
    }

    /// Send a bounded UI operation for an active terminal.
    pub fn operate(&self, input: Input) -> io::Result<()> {
        self.gate.lock().unwrap().started()?;
        if !input.fits_frame() {
            return Err(refused("Terminal input exceeds the operator frame size."));
        }
        self.send([input])
    }

    /// End the PTY explicitly and continue receiving until the host reports its exit.
    pub fn close(&self) -> io::Result<()> {
        self.input.try_send(Input::Close).map_err(queue_error)
    }

    /// End the PTY and wait until the host has. Dropping this value right after
    /// [`Operator::close`] can close the socket before the request is sent. A
    /// host still waiting for the review starts nothing. A dead connection
    /// cannot carry the request, so the wait is bounded.
    pub async fn end(&self) {
        if self.close().is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(10), async {
                while self.next().await.is_some() {}
            })
            .await;
        }
    }

    /// Send a single bounded frame of committed keyboard text.
    pub fn keys(&self, text: &str) -> io::Result<()> {
        self.send_keys(text)
    }

    pub fn paste(&self, text: &str) -> io::Result<()> {
        self.send([Input::Paste { text: text.into() }])
    }

    /// Paste text and press Enter after it. A queue without room for both takes
    /// neither, so the caller can send the same text again.
    pub fn paste_and_enter(&self, text: &str) -> io::Result<()> {
        self.send([
            Input::Paste { text: text.into() },
            Input::Key {
                event: TerminalKey {
                    name: "enter".into(),
                    ..Default::default()
                },
            },
        ])
    }

    /// Send what the keyboard committed at once, as several frames. Like
    /// [`Self::paste_and_enter`], a queue without room for all takes none.
    pub fn commit(&self, frames: Vec<Input>) -> io::Result<()> {
        self.gate.lock().unwrap().started()?;
        if !frames.iter().all(Input::fits_frame) {
            return Err(refused("Terminal input exceeds the operator frame size."));
        }
        self.send(frames)
    }

    /// Queue every frame or none. The gate stays locked, so no other input can
    /// take the room or land between them.
    fn send(
        &self,
        frames: impl IntoIterator<Item = Input, IntoIter: ExactSizeIterator>,
    ) -> io::Result<()> {
        let frames = frames.into_iter();
        let gate = self.gate.lock().unwrap();
        gate.started()?;
        if let Some(capacity) = self.input.capacity()
            && !self.input.is_disconnected()
            && capacity.saturating_sub(self.input.len()) < frames.len()
        {
            return Err(queue_full());
        }
        for frame in frames {
            self.input.try_send(frame).map_err(queue_error)?;
        }
        Ok(())
    }

    pub fn key(&self, event: TerminalKey) -> io::Result<()> {
        self.gate.lock().unwrap().started()?;
        if !event.fits_frame() {
            return Err(refused(
                "Terminal keystroke exceeds the operator frame size.",
            ));
        }
        self.send([Input::Key { event }])
    }

    fn send_keys(&self, text: &str) -> io::Result<()> {
        self.gate.lock().unwrap().started()?;
        if text.len() > MAX_KEY_BYTES {
            return Err(refused(format!(
                "Terminal input is limited to {MAX_KEY_BYTES} bytes per frame."
            )));
        }
        let frame = Input::Keys { text: text.into() };
        // Escaped control bytes can make the JSON larger than the text; the
        // host's WebSocket would drop such a frame and the terminal with it.
        if serde_json::to_string(&frame)
            .map_err(io::Error::other)?
            .len()
            > MAX_FRAME_BYTES
        {
            return Err(refused(format!(
                "Terminal input needs more than the {MAX_FRAME_BYTES}-byte operator frame."
            )));
        }
        self.send([frame])
    }

    /// Give the running process its viewport. The host closes the socket on a
    /// size outside the remote bounds, so it is refused here.
    pub fn resize(&self, rows: u16, cols: u16) -> io::Result<()> {
        self.gate.lock().unwrap().started()?;
        if !size_allowed(rows, cols) {
            return Err(refused(format!(
                "Terminal size must be {MIN_ROWS}–{MAX_ROWS} rows by {MIN_COLS}–{MAX_COLS} columns, not {rows} by {cols}."
            )));
        }
        self.send([Input::Resize { rows, cols }])
    }

    /// Move the host's viewport through its scrollback, in terminal rows.
    pub fn scroll(&self, rows: i16) -> io::Result<()> {
        self.gate.lock().unwrap().started()?;
        if !scroll_allowed(rows) {
            return Err(refused("Invalid terminal scroll distance."));
        }
        self.send([Input::Scroll { rows }])
    }
}

impl Gate {
    fn close(&mut self) {
        self.phase = Phase::Closed;
    }

    fn observe(&mut self, event: &Event) {
        self.phase = match (self.phase, event) {
            (Phase::Closed, _) => Phase::Closed,
            (_, Event::Exit { .. } | Event::Error { .. }) => Phase::Closed,
            (Phase::AwaitingReview | Phase::OpeningShell, Event::Review { .. }) => Phase::Reviewed,
            (
                Phase::Starting | Phase::OpeningShell | Phase::AwaitingReview,
                Event::Running { running: true },
            ) => Phase::Running,
            _ => self.phase,
        };
    }

    fn can_run(&self) -> io::Result<()> {
        match self.phase {
            Phase::Reviewed => Ok(()),
            Phase::AwaitingReview | Phase::OpeningShell => Err(refused(
                "The host has not shown this terminal's review yet.",
            )),
            Phase::Starting | Phase::Running => Err(refused("This terminal was already started.")),
            Phase::Closed => Err(refused("This terminal has ended.")),
        }
    }

    fn started(&self) -> io::Result<()> {
        match self.phase {
            Phase::Running => Ok(()),
            Phase::AwaitingReview | Phase::Reviewed => {
                Err(refused("Run the reviewed terminal before typing into it."))
            }
            Phase::Starting | Phase::OpeningShell => {
                Err(refused("The host is still starting this terminal."))
            }
            Phase::Closed => Err(refused("This terminal has ended.")),
        }
    }
}

fn refused(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn queue_full() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "The terminal input queue is full.",
    )
}

fn queue_error(error: flume::TrySendError<Input>) -> io::Error {
    match error {
        flume::TrySendError::Full(_) => queue_full(),
        flume::TrySendError::Disconnected(_) => {
            io::Error::new(io::ErrorKind::BrokenPipe, "This terminal has ended.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_gap_requests_resync_once_and_recovers_from_a_full_grid() {
        use ox_terminal_grid::{Cell, Grid, Row, RowDelta};

        let mut viewport = RemoteViewport::default();
        let size = (MIN_ROWS, MIN_COLS);
        let full = |sequence| WireViewport {
            sequence,
            update: ViewportUpdate::Full(Grid {
                size,
                cursor: None,
                rows: vec![
                    Row {
                        cells: vec![Cell::default(); usize::from(MIN_COLS)],
                        ..Row::default()
                    };
                    usize::from(MIN_ROWS)
                ],
                ..Grid::default()
            }),
            echo: None,
            login_url: None,
        };
        let delta = |sequence| WireViewport {
            sequence,
            update: ViewportUpdate::Delta(RowDelta {
                size,
                cursor: Some((1, 2)),
                rows: vec![],
                presentation: Default::default(),
            }),
            echo: Some(false),
            login_url: None,
        };
        assert!(matches!(viewport.apply(delta(1)), ViewportAction::Resync));
        assert!(matches!(viewport.apply(full(2)), ViewportAction::Show(_)));
        assert!(matches!(viewport.apply(delta(4)), ViewportAction::Resync));
        assert!(matches!(viewport.apply(delta(3)), ViewportAction::Wait));
        assert!(matches!(viewport.apply(full(2)), ViewportAction::Wait));
        assert!(matches!(viewport.apply(delta(5)), ViewportAction::Wait));
        assert!(matches!(viewport.apply(full(6)), ViewportAction::Show(_)));
        let ViewportAction::Show(viewport) = viewport.apply(delta(7)) else {
            panic!("expected updates to resume after the full viewport");
        };
        assert_eq!(viewport.grid.cursor, Some((1, 2)));
        assert_eq!(viewport.echo, Some(false));
    }

    fn fixture() -> (Operator, flume::Sender<Event>, flume::Receiver<Input>) {
        let (input, frames) = flume::bounded(64);
        let (events, updates) = flume::bounded(8);
        (Operator::new(input, updates), events, frames)
    }

    #[test]
    fn the_session_can_share_one_task_with_a_mobile_view() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Operator>();
    }

    #[test]
    fn shell_keys_are_enabled_by_running_without_a_run_frame() {
        let (input, frames) = flume::bounded(1);
        let (events, updates) = flume::bounded(1);
        let operator = Operator::with_review(input, updates, false);
        assert!(operator.keys("é").is_err());
        events.send(Event::Running { running: true }).unwrap();
        operator.try_next().unwrap();
        assert!(operator.run().is_err());
        operator.keys("é").unwrap();
        assert!(matches!(frames.try_recv(), Ok(Input::Keys { text }) if text == "é"));
    }

    #[test]
    fn a_paste_and_its_enter_are_queued_together_or_not_at_all() {
        let (operator, host, frames) = fixture();
        running(&operator, &host, &frames);
        for _ in 0..63 {
            operator.keys("x").unwrap();
        }
        // One place is left: the text alone would sit at the prompt unsent.
        let error = operator.paste_and_enter("cargo test").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(frames.len(), 63);

        frames.try_recv().unwrap();
        operator.paste_and_enter("cargo test").unwrap();
        let sent = frames.drain().skip(62).collect::<Vec<_>>();
        assert!(matches!(
            sent.as_slice(),
            [Input::Paste { text }, Input::Key { event }]
                if text == "cargo test" && event.name == "enter"
        ));
    }

    #[test]
    fn a_keyboard_commit_is_queued_whole_or_not_at_all() {
        let (operator, host, frames) = fixture();
        running(&operator, &host, &frames);
        for _ in 0..62 {
            operator.keys("x").unwrap();
        }
        let keys = |text: &str| Input::Keys { text: text.into() };
        let commit = || vec![keys("one"), keys("\r"), keys("two")];
        let error = operator.commit(commit()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(frames.len(), 62);
        // One part that does not fit a frame holds back the others too.
        frames.try_recv().unwrap();
        let long = "x".repeat(MAX_KEY_BYTES + 1);
        assert!(operator.commit(vec![keys("one"), keys(&long)]).is_err());
        assert_eq!(frames.len(), 61);
        operator.commit(commit()).unwrap();
        let sent = serde_json::to_value(frames.drain().skip(61).collect::<Vec<_>>());
        assert_eq!(sent.unwrap(), serde_json::to_value(commit()).unwrap());
    }

    #[test]
    fn oversized_paste_is_one_queue_item() {
        let (operator, host, frames) = fixture();
        running(&operator, &host, &frames);
        let text = "ø".repeat(MAX_KEY_BYTES);
        operator.paste(&text).unwrap();
        assert!(matches!(frames.try_recv(), Ok(Input::Paste { text: sent }) if sent == text));
        assert!(frames.is_empty());
    }

    fn review() -> Event {
        Event::Review {
            review: "ox login claude".into(),
            cwd: "/work/ox".into(),
            cancels_turn: false,
        }
    }

    fn running(operator: &Operator, host: &flume::Sender<Event>, frames: &flume::Receiver<Input>) {
        host.send(review()).unwrap();
        assert!(matches!(operator.try_next().unwrap(), Event::Review { .. }));
        operator.run().unwrap();
        assert!(matches!(frames.try_recv().unwrap(), Input::Run));
        host.send(Event::Running { running: true }).unwrap();
        assert!(matches!(
            operator.try_next().unwrap(),
            Event::Running { running: true }
        ));
    }

    #[test]
    fn nothing_starts_before_the_hosts_preview() {
        let (operator, host, frames) = fixture();
        assert_eq!(
            operator.run().unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            operator.keys("ls\r").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            operator.resize(24, 80).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(frames.try_recv().is_err(), "no frame may start the host");
        // A frame the host sends before its review neither starts anything nor
        // unlocks input.
        host.send(Event::Unknown(serde::de::IgnoredAny)).unwrap();
        assert!(matches!(operator.try_next().unwrap(), Event::Unknown(_)));
        assert!(operator.run().is_err());
        assert!(frames.try_recv().is_err());
    }

    #[test]
    fn review_operator_accepts_immediate_running_when_confirmation_is_off() {
        let (operator, host, frames) = fixture();
        host.send(Event::Running { running: true }).unwrap();
        assert!(matches!(
            operator.try_next().unwrap(),
            Event::Running { running: true }
        ));
        operator.keys("ls\r").unwrap();
        assert!(matches!(frames.try_recv().unwrap(), Input::Keys { .. }));
    }

    #[test]
    fn the_preview_is_answered_exactly_once() {
        let (operator, host, frames) = fixture();
        host.send(review()).unwrap();
        assert!(matches!(operator.try_next().unwrap(), Event::Review { .. }));
        operator.run().unwrap();
        assert!(matches!(frames.try_recv().unwrap(), Input::Run));
        assert_eq!(
            operator.run().unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(frames.try_recv().is_err(), "a second run must not be sent");
        // Input is still held until the host reports the process.
        assert!(operator.keys("x").is_err());
        host.send(Event::Running { running: true }).unwrap();
        operator.try_next().unwrap();
        operator.keys("x").unwrap();
        assert!(matches!(frames.try_recv().unwrap(), Input::Keys { .. }));
    }

    #[test]
    fn scroll_is_only_sent_for_a_running_terminal() {
        let (operator, host, frames) = fixture();
        assert!(operator.scroll(-1).is_err());
        running(&operator, &host, &frames);
        assert!(operator.scroll(0).is_err());
        assert!(operator.scroll(MAX_ROWS as i16 + 1).is_err());
        operator.scroll(-12).unwrap();
        assert!(matches!(frames.try_recv(), Ok(Input::Scroll { rows: -12 })));
        host.send(Event::Exit { exit: None }).unwrap();
        operator.try_next().unwrap();
        assert!(operator.scroll(1).is_err());
        assert!(frames.try_recv().is_err());
    }

    #[test]
    fn keys_and_resize_stay_inside_the_hosts_frame_limits() {
        let (operator, host, frames) = fixture();
        running(&operator, &host, &frames);

        let longest = "x".repeat(MAX_KEY_BYTES);
        operator.keys(&longest).unwrap();
        assert!(matches!(
            frames.try_recv().unwrap(),
            Input::Keys { text } if text.len() == MAX_KEY_BYTES
        ));
        assert_eq!(
            operator
                .keys(&"x".repeat(MAX_KEY_BYTES + 1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(
            frames.try_recv().is_err(),
            "oversized keys must not be sent"
        );
        // Control bytes escape to six JSON bytes each, so a paste inside the
        // text bound can still exceed the operator's frame ceiling.
        let escaped = "\u{3}".repeat(MAX_KEY_BYTES);
        assert!(
            serde_json::to_string(&Input::Keys {
                text: escaped.clone()
            })
            .unwrap()
            .len()
                > MAX_FRAME_BYTES
        );
        assert_eq!(
            operator.keys(&escaped).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(frames.try_recv().is_err());

        for (rows, cols) in [(MIN_ROWS, MIN_COLS), (24, 80), (MAX_ROWS, MAX_COLS)] {
            operator.resize(rows, cols).unwrap();
            assert!(matches!(
                frames.try_recv().unwrap(),
                Input::Resize { rows: r, cols: c } if (r, c) == (rows, cols)
            ));
        }
        for (rows, cols) in [
            (MIN_ROWS - 1, MIN_COLS),
            (MAX_ROWS + 1, MAX_COLS),
            (MIN_ROWS, MIN_COLS - 1),
            (MAX_ROWS, MAX_COLS + 1),
        ] {
            assert_eq!(
                operator.resize(rows, cols).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
            assert!(
                frames.try_recv().is_err(),
                "out-of-range size {rows}x{cols}"
            );
        }
    }

    #[test]
    fn an_ended_terminal_refuses_every_frame() {
        let (operator, host, frames) = fixture();
        running(&operator, &host, &frames);
        host.send(Event::Exit { exit: Some(0) }).unwrap();
        assert!(matches!(
            operator.try_next().unwrap(),
            Event::Exit { exit: Some(0) }
        ));
        for result in [operator.keys("x"), operator.resize(24, 80), operator.run()] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        assert!(frames.try_recv().is_err());
    }

    #[test]
    fn a_closed_event_stream_ends_the_typed_session() {
        let (operator, host, frames) = fixture();
        running(&operator, &host, &frames);
        drop(host);
        assert!(matches!(
            operator.try_next(),
            Err(flume::TryRecvError::Disconnected)
        ));
        assert_eq!(
            operator.keys("x").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[tokio::test]
    async fn awaiting_the_next_frame_keeps_the_same_review_boundary() {
        let (operator, host, frames) = fixture();
        assert_eq!(
            operator.run().unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        host.send(review()).unwrap();
        assert!(matches!(operator.next().await, Some(Event::Review { .. })));
        operator.run().unwrap();
        assert!(matches!(frames.try_recv().unwrap(), Input::Run));
        host.send(Event::Running { running: true }).unwrap();
        assert!(matches!(
            operator.next().await,
            Some(Event::Running { running: true })
        ));
        operator.keys("x").unwrap();
        drop(host);
        assert!(operator.next().await.is_none());
        assert_eq!(
            operator.keys("x").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn a_full_or_closed_queue_is_reported_instead_of_blocking() {
        let (input, frames) = flume::bounded(1);
        let (host, updates) = flume::bounded(8);
        let operator = Operator::new(input, updates);
        running(&operator, &host, &frames);
        operator.keys("a").unwrap();
        assert_eq!(
            operator.keys("b").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(frames);
        assert_eq!(
            operator.keys("c").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
