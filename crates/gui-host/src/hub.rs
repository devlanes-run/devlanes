//! The host task: one owner for windows, streams, sessions and input, fed
//! by the connections, the backend and the encoders, and woken by a timer
//! for whatever the state machines say happens next.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use devlanes_gui_codec::{
    CodecError, EncodeParams, EncoderBackend, Frame, RawEncoder, VideoEncoder, select,
};
use devlanes_gui_proto::{
    Buttons, ClientMessage, CodecId, CodecOffer, Encode, EncodeError, HEARTBEAT_INTERVAL, Hello,
    Holder, HostLock, HostMessage, InputArbiter, Key, LockState, MAX_APP_ID, MAX_CLIPBOARD,
    MAX_DIMENSION, MAX_SCREENSHOTS_IN_FLIGHT, MAX_TITLE, MAX_WINDOWS, Pacer, Point, Pointer,
    RESIZE_TIMEOUT, Released, Role, SYNC_FEATURE, Screenshot, ScreenshotResult, SessionId, Size,
    Verdict, VideoFrame, Welcome, Wheel, WindowId, WindowInfo, WindowKind, X11_FEATURE,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::backend::{BackendControl, CapturedFrame, Command, Event};
use crate::outbox::Outbox;
use crate::{
    ActivityCallback, CLIPBOARD_GAP, MAX_PENDING_SYNCS, MAX_SCREENSHOT_JOBS, SYNC_TIMEOUT,
    ServeError, ServeOptions, UNIT_POLL, UnitAlive,
};

/// Resize requests kept per window while the backend has not answered; the
/// oldest goes first, and its viewer ends Resizing on its timeout.
const MAX_PENDING_RESIZES: usize = 64;

/// Failures of one encoder at sizes it takes, within [`STRIKE_WINDOW`],
/// after which nobody is given it again. Fewer move only the failed
/// stream's viewers to the next codec for that window: a start can fail on a
/// vendor's cap on concurrent hardware sessions, which the next window need
/// not hit.
const START_STRIKES: usize = 3;

/// How long a start failure counts towards [`START_STRIKES`], so failures
/// days apart do not add up.
const STRIKE_WINDOW: Duration = Duration::from_secs(600);

/// How far, as a share of its pixels, a window's size must move from the
/// size its encoder order was chosen for before the order is chosen again,
/// so a window dragged around a backend's preferred sizes does not switch
/// encoders on every step.
const RERANK_CHANGE: f64 = 0.15;

/// The pixels, one macroblock, a window must have to spare under an
/// encoder's size limit to go back to that encoder.
const FITS_MARGIN: u32 = 16;

/// What the connections send the host task.
pub(crate) enum Inbox {
    /// A hello passed its checks.
    Join {
        hello: Hello,
        /// A viewer's codec.
        codec: Option<CodecOffer>,
        outbox: Arc<Outbox>,
        reply: oneshot::Sender<SessionId>,
    },
    /// A message the session's role may send.
    Message {
        session: SessionId,
        message: ClientMessage,
    },
    /// The connection ended.
    Leave { session: SessionId },
}

/// The current time on tokio's clock, which tests pause and advance.
fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

/// One window and one codec.
type StreamKey = (WindowId, CodecOffer);

/// One connection.
struct Session {
    role: Role,
    client_id: String,
    name: String,
    outbox: Arc<Outbox>,
    /// The decoders a viewer offered, for choosing again when an encoder fails.
    decoders: Vec<CodecOffer>,
    /// A viewer's codec as chosen at the hello, which says it shares one with
    /// the host; each window's comes from [`Hub::preferred`].
    codec: Option<CodecOffer>,
    /// The codec this viewer watches each window in.
    window_codecs: HashMap<WindowId, CodecOffer>,
    /// Encoders that failed to start for a window; this viewer is not given
    /// them again for it. Size limits are not kept here: they are checked
    /// against the window's size each time.
    excluded: HashMap<WindowId, HashSet<CodecOffer>>,
    /// When the last message was queued, for heartbeats.
    last_sent: Instant,
    /// The window its last input went to, which `Sync` waits on.
    last_input_window: Option<WindowId>,
    /// Screenshots asked for and not answered yet.
    screenshots: usize,
    /// It listed [`X11_FEATURE`], so it may be sent [`HostMessage::X11Lost`].
    x11: bool,
}

/// One window as viewers see it. Its id is the one viewers know, which stays
/// the same when a new window of the app takes the place of one that closed.
struct Window {
    info: WindowInfo,
    /// The backend's id of the window now in this place.
    backend_id: WindowId,
    lock: HostLock,
    /// The state viewers were last told.
    sent_lock: LockState,
    /// The last frame captured, for keyframes and screenshots.
    frame: Option<Frame>,
    /// When the last size change was applied.
    resized_at: Option<Instant>,
    /// Whether `frame` was captured after that change.
    frame_after_resize: bool,
    /// A size change waits for its first frame to be queued to every viewer.
    awaiting_frame: bool,
    /// The request each session's answer to the last size change named, so
    /// a viewer moved to another stream can be told again.
    resize_answers: HashMap<SessionId, u32>,
    /// The newest size asked for while the lane was frozen, applied on thaw.
    frozen_resize: Option<Size>,
    /// Closed while the service runs; waiting for the app to open another.
    gone: bool,
    /// What the backend was last told with [`Command::Watch`].
    watched: bool,
    /// The size the order of its encoders was last chosen for; see
    /// [`RERANK_CHANGE`].
    ranked: Option<Size>,
}

impl Window {
    /// Whether it is a main window.
    fn is_toplevel(&self) -> bool {
        self.info.kind == WindowKind::Toplevel && self.info.parent.is_none()
    }

    /// The size of its pictures: the last frame's, or the announced one
    /// before any came.
    fn picture_size(&self) -> Size {
        self.frame
            .as_ref()
            .map_or(self.info.size, |f| Size::new(f.width(), f.height()))
    }

    /// Follows a picture of `size`: the order of the encoders is chosen
    /// again once the size moved [`RERANK_CHANGE`] away from the one it was
    /// chosen for. Returns whether it was.
    fn rerank(&mut self, size: Size) -> bool {
        let pixels = |s: Size| u64::from(s.width) * u64::from(s.height);
        let moved = self.ranked.is_none_or(|ranked| {
            let (now, then) = (pixels(size) as f64, pixels(ranked).max(1) as f64);
            (now - then).abs() / then >= RERANK_CHANGE
        });
        if moved {
            self.ranked = Some(size);
        }
        moved
    }
}

/// One window's frames in one codec, shared by the viewers that chose it.
struct Stream {
    /// Tells a result of an earlier stream with the same key from one of this.
    generation: u64,
    pacer: Pacer<Frame>,
    backend: Arc<dyn EncoderBackend>,
    /// Away on the blocking pool while `busy`; created there on first use.
    encoder: Option<Box<dyn VideoEncoder>>,
    busy: bool,
    /// Whether the encoder gave a frame since it was created.
    produced: bool,
    /// Whether the encoder was replaced once after failing mid-stream.
    restarted: bool,
    viewers: Vec<SessionId>,
    /// The first sequence number after a size change, until a frame from it on is queued.
    awaiting_from: Option<u64>,
    /// When to give a new stream the window's cached frame, which a recent
    /// resize holds back.
    seed_at: Option<Instant>,
}

/// A resize request the backend has not answered.
struct PendingResize {
    id: u64,
    window: WindowId,
    session: SessionId,
    request: u32,
}

/// What waits for a fresh frame of a window.
#[derive(Clone, Copy)]
enum Waiter {
    /// A `Sync`, answered with `Synced`.
    Sync { request: u32 },
    /// A screenshot of a window nobody watches, taken from the fresh frame.
    Screenshot { request: u32 },
}

/// A request waiting for the backend's frame of a window.
struct FrameWait {
    window: WindowId,
    session: SessionId,
    waiter: Waiter,
    deadline: Instant,
    /// The [`Command::RequestFrame`] whose frame answers it; `None` while
    /// it waits for the one already out to come back first, since that was
    /// asked for before this request's input.
    frame_request: Option<u64>,
}

/// The frame request out for a window.
struct Outstanding {
    id: u64,
    sent: Instant,
}

/// Why a frame was not encoded.
#[derive(Debug, thiserror::Error)]
enum EncodeFailure {
    #[error("the encoder failed")]
    Codec(#[from] CodecError),
    #[error("the frame message could not be written")]
    Message(#[from] EncodeError),
    #[error("the encoder panicked")]
    Panicked,
    #[error("the encoder does not take {width}x{height} frames")]
    TooLarge { width: u32, height: u32 },
}

/// Work finished on the blocking pool.
enum Done {
    Encoded {
        key: StreamKey,
        generation: u64,
        seq: u64,
        keyframe: bool,
        recipients: Vec<SessionId>,
        encoder: Option<Box<dyn VideoEncoder>>,
        /// The encoded frame message and whether it is a keyframe, or `None`
        /// when the picture did not change.
        result: Result<Option<(Bytes, bool)>, EncodeFailure>,
    },
    Screenshot {
        session: SessionId,
        message: Bytes,
    },
    /// Whether the unit still ran, after its control connection closed.
    UnitChecked {
        alive: bool,
    },
}

/// The host task's state.
pub(crate) struct Hub {
    service: String,
    real_desktop: bool,
    encoders: Vec<Arc<dyn EncoderBackend>>,
    /// Encoders that failed [`START_STRIKES`] times; nobody is given them again.
    failed_encoders: HashSet<CodecOffer>,
    /// When each encoder failed at a size it takes, within the last
    /// [`STRIKE_WINDOW`], towards [`START_STRIKES`].
    strikes: HashMap<CodecOffer, VecDeque<Instant>>,
    on_activity: Option<ActivityCallback>,
    shutdown: CancellationToken,
    backend: Box<dyn BackendControl>,
    sessions: BTreeMap<SessionId, Session>,
    windows: BTreeMap<WindowId, Window>,
    /// The backend's window ids to the ids viewers know.
    by_backend: HashMap<WindowId, WindowId>,
    streams: HashMap<StreamKey, Stream>,
    arbiter: InputArbiter,
    holder: Option<SessionId>,
    resizes: Vec<PendingResize>,
    waits: Vec<FrameWait>,
    /// At most one frame request out per window.
    outstanding: HashMap<WindowId, Outstanding>,
    tasks: JoinSet<Done>,
    screenshot_jobs: usize,
    next_session: u64,
    next_id: u64,
    next_generation: u64,
    last_activity: Option<Instant>,
    frozen: bool,
    stopped: bool,
    /// The display's buttons as last sent to the backend.
    buttons: Buttons,
    /// Where the last accepted pointer message was, in backend ids, for releases.
    last_pointer: Option<(WindowId, Point)>,
    /// The window the last accepted key went to, in backend ids, for releases.
    last_key_window: Option<WindowId>,
    /// Clipboard text waiting for [`CLIPBOARD_GAP`] to pass.
    clipboard_pending: Option<String>,
    clipboard_sent: Option<Instant>,
    /// Sessions to close at the end of this turn.
    closing: Vec<SessionId>,
    heartbeat: Bytes,
    /// When the host gives up waiting for the unit's identity; `None` once it
    /// came or without a [`DaemonWatch`].
    identity_deadline: Option<Instant>,
    /// [`DaemonWatch::unit_alive`].
    unit_alive: Option<UnitAlive>,
    /// The unit's pid and start time, once the daemon told them.
    identity: Option<(u32, u64)>,
    /// When to check the unit next, once every control connection closed
    /// after the identity came.
    unit_poll: Option<Instant>,
    /// Why serving ends after this turn.
    ending: Option<Result<(), ServeError>>,
}

impl Hub {
    /// A host task for `backend`.
    pub(crate) fn new(
        backend: Box<dyn BackendControl>,
        options: &ServeOptions,
        real_desktop: bool,
    ) -> Self {
        let mut heartbeat = BytesMut::new();
        // A heartbeat has no fields, so encoding cannot fail.
        let _ = HostMessage::Heartbeat.encode(&mut heartbeat);
        Self {
            service: options.service.clone(),
            real_desktop,
            encoders: options.encoders.clone(),
            failed_encoders: HashSet::new(),
            strikes: HashMap::new(),
            on_activity: options.on_activity.clone(),
            shutdown: options.shutdown.clone(),
            backend,
            sessions: BTreeMap::new(),
            windows: BTreeMap::new(),
            by_backend: HashMap::new(),
            streams: HashMap::new(),
            arbiter: InputArbiter::new(),
            holder: None,
            resizes: Vec::new(),
            waits: Vec::new(),
            outstanding: HashMap::new(),
            tasks: JoinSet::new(),
            screenshot_jobs: 0,
            next_session: 1,
            next_id: 1,
            next_generation: 1,
            last_activity: None,
            frozen: false,
            stopped: false,
            buttons: Buttons::NONE,
            last_pointer: None,
            last_key_window: None,
            clipboard_pending: None,
            clipboard_sent: None,
            closing: Vec::new(),
            heartbeat: heartbeat.freeze(),
            identity_deadline: options
                .daemon
                .as_ref()
                .map(|daemon| now() + daemon.identity_timeout),
            unit_alive: options
                .daemon
                .as_ref()
                .map(|daemon| daemon.unit_alive.clone()),
            identity: None,
            unit_poll: None,
            ending: None,
        }
    }

    /// Every control connection closed: before the identity the daemon is
    /// gone and so is the reason to run; after it the unit decides.
    fn control_gone(&mut self, now: Instant) {
        if self.unit_alive.is_none() || self.ending.is_some() {
            return;
        }
        if self.identity.is_none() {
            tracing::warn!("the daemon's control connection closed before the unit ran; stopping");
            self.ending = Some(Err(ServeError::NoUnitIdentity));
        } else {
            self.unit_poll = Some(now);
        }
    }

    /// Starts a check of the unit once its control connection is gone, on the
    /// blocking pool since reading the process table blocks; the answer
    /// comes back as [`Done::UnitChecked`]. The next check is due only then.
    fn poll_unit(&mut self, now: Instant) {
        let (Some(at), Some((pid, start_time)), Some(alive)) =
            (self.unit_poll, self.identity, self.unit_alive.clone())
        else {
            return;
        };
        if now < at {
            return;
        }
        self.unit_poll = None;
        self.tasks.spawn_blocking(move || {
            // A check that panicked proves nothing, so the unit counts as running.
            let alive = std::panic::catch_unwind(AssertUnwindSafe(|| alive(pid, start_time)))
                .unwrap_or(true);
            Done::UnitChecked { alive }
        });
    }

    /// The answer of a check [`Hub::poll_unit`] started: check again later,
    /// or end serving once the unit is gone.
    fn unit_checked(&mut self, alive: bool) {
        if alive {
            self.unit_poll = Some(now() + UNIT_POLL);
        } else {
            tracing::info!("the unit is gone and so is its daemon; stopping");
            self.ending.get_or_insert(Ok(()));
        }
    }

    /// Runs until shutdown or until the backend stops.
    pub(crate) async fn run(
        mut self,
        mut inbox: mpsc::Receiver<Inbox>,
        mut events: mpsc::UnboundedReceiver<Event>,
    ) -> Result<(), ServeError> {
        let shutdown = self.shutdown.clone();
        loop {
            let wake = self.next_wake(now());
            let backend_wait = wake.and_then(|at| self.backend.wait_until(at));
            let timer = async {
                match (wake, backend_wait) {
                    (_, Some(wait)) => wait.await,
                    (Some(at), None) => tokio::time::sleep_until(at.into()).await,
                    (None, None) => std::future::pending().await,
                }
            };
            tokio::select! {
                // Without the unit's exit, as for a restart: viewers see the
                // connection close and reconnect to the next host.
                _ = shutdown.cancelled() => {
                    self.close_all();
                    return Ok(());
                }
                event = events.recv() => match event {
                    Some(event) => self.on_event(event),
                    None => {
                        self.backend_gone();
                        return Err(ServeError::BackendStopped);
                    }
                },
                message = inbox.recv() => match message {
                    Some(message) => self.on_inbox(message),
                    None => {
                        self.close_all();
                        return Ok(());
                    }
                },
                Some(done) = self.tasks.join_next(), if !self.tasks.is_empty() => {
                    // Jobs catch their own panics, so a join error is a cancelled task at shutdown.
                    if let Ok(done) = done {
                        self.on_done(done);
                    }
                }
                _ = timer => {}
            }
            self.tick();
            let now = now();
            if self.ending.is_none() && self.identity_deadline.is_some_and(|at| now >= at) {
                tracing::warn!("no unit identity came in time; stopping");
                self.ending = Some(Err(ServeError::NoUnitIdentity));
            }
            self.poll_unit(now);
            if let Some(ending) = self.ending.take() {
                self.close_all();
                return ending;
            }
        }
    }

    /// The earliest time a timer-driven change is due.
    fn next_wake(&self, now: Instant) -> Option<Instant> {
        let streams = self
            .streams
            .values()
            .filter(|s| !s.busy)
            .flat_map(|s| [s.pacer.wake_at(now), s.seed_at]);
        let windows = self.windows.values().map(|w| w.lock.next_change(now));
        let heartbeats = self
            .sessions
            .values()
            .map(|s| Some(s.last_sent + HEARTBEAT_INTERVAL));
        let waits = self.waits.iter().map(|w| Some(w.deadline));
        let outstanding = self
            .outstanding
            .values()
            .map(|o| Some(o.sent + SYNC_TIMEOUT));
        let clipboard = self
            .clipboard_pending
            .as_ref()
            .and(self.clipboard_sent)
            .map(|at| at + CLIPBOARD_GAP);
        streams
            .chain(windows)
            .chain(heartbeats)
            .chain(waits)
            .chain(outstanding)
            .chain([
                self.arbiter.next_change(now),
                clipboard,
                self.identity_deadline,
                self.unit_poll,
            ])
            .flatten()
            .min()
    }

    /// Everything that follows from time passing or the last change.
    fn tick(&mut self) {
        let now = now();
        let released = self.arbiter.expire(now);
        self.release(released);
        self.refresh_holder(now);
        // A frame request the backend never answered stops blocking new ones.
        let lost: Vec<_> = self
            .outstanding
            .iter()
            .filter(|(_, o)| now >= o.sent + SYNC_TIMEOUT)
            .map(|(window, _)| *window)
            .collect();
        for window in lost {
            self.outstanding.remove(&window);
            self.reissue(window, now);
        }
        let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waits)
            .into_iter()
            .partition(|w| w.deadline <= now);
        self.waits = waiting;
        for wait in due {
            self.complete(wait);
        }
        if self
            .clipboard_sent
            .is_none_or(|at| now >= at + CLIPBOARD_GAP)
            && let Some(text) = self.clipboard_pending.take()
        {
            self.clipboard_sent = Some(now);
            self.backend.send(Command::Clipboard { text });
        }
        for ((window, _), stream) in &mut self.streams {
            if stream.seed_at.is_some_and(|at| at <= now) {
                stream.seed_at = None;
                if let Some(frame) = self.windows.get(window).and_then(|w| w.frame.clone()) {
                    stream.pacer.offer(frame);
                }
            }
        }
        self.refresh_locks(now);
        self.pump(now);
        let heartbeat = self.heartbeat.clone();
        let due: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| now >= s.last_sent + HEARTBEAT_INTERVAL)
            .map(|(id, _)| *id)
            .collect();
        for session in due {
            self.push(session, heartbeat.clone());
        }
        for session in std::mem::take(&mut self.closing) {
            self.leave(session);
        }
    }

    /// Queues `message` for `session`; one past the write cap closes it.
    fn push(&mut self, session: SessionId, message: Bytes) {
        let Some(s) = self.sessions.get_mut(&session) else {
            return;
        };
        match s.outbox.push(message) {
            Ok(()) => s.last_sent = now(),
            Err(_) => {
                tracing::debug!(
                    session = session.0,
                    "closing a GUI connection whose write queue is full"
                );
                self.closing.push(session);
            }
        }
    }

    /// Encodes `message` and queues it for `session`.
    fn send(&mut self, session: SessionId, message: &HostMessage) {
        if let Some(bytes) = encode(message) {
            self.push(session, bytes);
        }
    }

    /// Encodes `message` once and queues it for every session whose role passes `to`.
    fn broadcast(&mut self, to: fn(Role) -> bool, message: &HostMessage) {
        let Some(bytes) = encode(message) else {
            return;
        };
        let targets: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| to(s.role))
            .map(|(id, _)| *id)
            .collect();
        for session in targets {
            self.push(session, bytes.clone());
        }
    }

    /// Handles a message from a connection.
    fn on_inbox(&mut self, message: Inbox) {
        match message {
            Inbox::Join {
                hello,
                codec,
                outbox,
                reply,
            } => self.join(hello, codec, outbox, reply),
            Inbox::Message { session, message } => self.on_message(session, message),
            Inbox::Leave { session } => self.leave(session),
        }
    }

    /// The best codec for `decoders` among the encoders that still start.
    fn choose(&self, decoders: &[CodecOffer]) -> Option<CodecOffer> {
        choose(
            &self.encoders,
            |offer| self.failed_encoders.contains(offer),
            decoders,
        )
    }

    /// The codec `session` watches `window` in.
    fn codec_of(&self, session: SessionId, window: WindowId) -> Option<CodecOffer> {
        self.sessions
            .get(&session)?
            .window_codecs
            .get(&window)
            .copied()
    }

    /// The codec `session` should watch `window` in now: the best both ends
    /// share among the encoders that take the window's size and neither
    /// failed for good nor failed to start for this window, the encoders
    /// ordered by their rank for the size the order was last chosen for.
    fn preferred(&self, session: SessionId, window: WindowId) -> Option<CodecOffer> {
        let s = self.sessions.get(&session)?;
        s.codec?;
        let win = self.windows.get(&window)?;
        let size = win.picture_size();
        let ranked = win.ranked.unwrap_or(size);
        // An encoder the viewer left for this window takes it back only with
        // a macroblock to spare, so a window at its limit that the app
        // changes by a few pixels does not move on every change.
        let current = s.window_codecs.get(&window);
        let fits = |e: &Arc<dyn EncoderBackend>| {
            let margin = match current {
                Some(codec) if *codec != e.offer() => FITS_MARGIN,
                _ => 0,
            };
            e.fits(size.width + margin, size.height + margin)
        };
        let mut encoders: Vec<_> = self.encoders.iter().filter(|e| fits(e)).cloned().collect();
        // Stable, so equal ranks keep the order the host listed them in.
        encoders.sort_by_key(|e| std::cmp::Reverse(e.rank(ranked.width, ranked.height)));
        let excluded = s.excluded.get(&window);
        let skip = |offer: &CodecOffer| {
            self.failed_encoders.contains(offer) || excluded.is_some_and(|x| x.contains(offer))
        };
        choose(&encoders, skip, &s.decoders)
    }

    /// Moves every viewer of `window` whose codec is no longer the one it
    /// should watch the window in to that one, starting with a keyframe;
    /// one left with none is closed.
    fn reassign(&mut self, window: WindowId) {
        let viewers: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.role == Role::Viewer && s.window_codecs.contains_key(&window))
            .map(|(id, _)| *id)
            .collect();
        let mut moved = false;
        for session in viewers {
            let current = self.codec_of(session, window);
            let next = self.preferred(session, window);
            if current == next {
                continue;
            }
            moved = true;
            if let Some(current) = current {
                self.unwatch(window, current, session);
            }
            if let Some(s) = self.sessions.get_mut(&session) {
                s.window_codecs.remove(&window);
            }
            let Some(codec) = next else {
                // It would wait for frames forever; closing lets it see why.
                tracing::warn!(
                    session = session.0,
                    "closing a GUI viewer that has no codec left"
                );
                if !self.closing.contains(&session) {
                    self.closing.push(session);
                }
                continue;
            };
            let key = (window, codec);
            let new_stream = !self.streams.contains_key(&key);
            self.watch_in(window, session, codec);
            self.resize_again(window, session, key, new_stream);
        }
        if moved {
            self.refresh_watch(window);
            self.check_resize_done(window);
        }
    }

    /// Takes `session` off the stream of `window` in `codec`, ending the
    /// stream when it was the last viewer.
    fn unwatch(&mut self, window: WindowId, codec: CodecOffer, session: SessionId) {
        let key = (window, codec);
        let Some(stream) = self.streams.get_mut(&key) else {
            return;
        };
        stream.viewers.retain(|v| *v != session);
        stream.pacer.remove_viewer(session);
        if stream.viewers.is_empty() {
            self.streams.remove(&key);
        }
    }

    /// Welcomes a connection and, for a viewer, adds it to every window's stream.
    fn join(
        &mut self,
        hello: Hello,
        codec: Option<CodecOffer>,
        outbox: Arc<Outbox>,
        reply: oneshot::Sender<SessionId>,
    ) {
        let session = SessionId(self.next_session);
        self.next_session += 1;
        let welcome = HostMessage::Welcome(Welcome {
            session,
            service: self.service.clone(),
            encoders: self.encoders.iter().map(|e| e.offer()).collect(),
            real_desktop: self.real_desktop,
            windows: self.windows.values().map(|w| w.info.clone()).collect(),
            features: vec![SYNC_FEATURE.to_owned(), X11_FEATURE.to_owned()],
        });
        let Some(welcome) = encode(&welcome) else {
            return;
        };
        if outbox.push(welcome).is_err() {
            return;
        }
        // The connection chose among every encoder; one may have failed since.
        let codec = match codec {
            Some(offer) if self.failed_encoders.contains(&offer) => self.choose(&hello.decoders),
            other => other,
        };
        if hello.role == Role::Viewer {
            tracing::info!(
                session = session.0,
                viewer = %hello.client_name,
                client = %hello.client_id,
                codec = codec.and_then(|offer| offer.codec.name()).unwrap_or("none"),
                "a GUI viewer connected"
            );
        }
        self.sessions.insert(
            session,
            Session {
                role: hello.role,
                client_id: hello.client_id,
                name: hello.client_name,
                outbox,
                decoders: hello.decoders,
                codec,
                window_codecs: HashMap::new(),
                excluded: HashMap::new(),
                last_sent: now(),
                last_input_window: None,
                screenshots: 0,
                x11: hello.features.iter().any(|f| f == X11_FEATURE),
            },
        );
        if hello.role == Role::Viewer {
            let windows: Vec<_> = self.windows.keys().copied().collect();
            for window in windows {
                self.watch(window, session);
            }
        }
        if matches!(hello.role, Role::Viewer | Role::Tool) && self.holder.is_some() {
            let notice = HostMessage::InputHolder(self.holder_notice());
            self.send(session, &notice);
        }
        let _ = reply.send(session);
    }

    /// Forgets a session: its streams, what it held, what it waited for.
    fn leave(&mut self, session: SessionId) {
        let Some(gone) = self.sessions.remove(&session) else {
            return;
        };
        gone.outbox.close(false);
        if gone.role == Role::Control && !self.sessions.values().any(|s| s.role == Role::Control) {
            self.control_gone(now());
        }
        let mut emptied = Vec::new();
        for (key, stream) in &mut self.streams {
            if stream.viewers.contains(&session) {
                stream.viewers.retain(|v| *v != session);
                stream.pacer.remove_viewer(session);
                if stream.viewers.is_empty() {
                    emptied.push(*key);
                }
            }
        }
        for key in emptied {
            self.streams.remove(&key);
            self.refresh_watch(key.0);
            self.check_resize_done(key.0);
        }
        let released = self.arbiter.remove(session);
        self.release(vec![(session, released)]);
        self.resizes.retain(|r| r.session != session);
        self.waits.retain(|w| w.session != session);
    }

    /// Adds viewer `session` to the stream of `window` in the codec it
    /// should watch it in, starting the stream with the cached frame when
    /// there is one.
    fn watch(&mut self, window: WindowId, session: SessionId) {
        if let Some(codec) = self.preferred(session, window) {
            self.watch_in(window, session, codec);
        }
    }

    /// Adds viewer `session` to the stream of `window` in `codec`.
    fn watch_in(&mut self, window: WindowId, session: SessionId, codec: CodecOffer) {
        if let Some(s) = self.sessions.get_mut(&session)
            && s.window_codecs.insert(window, codec) != Some(codec)
        {
            // The host's log then says which codec each viewer gets for each
            // window, and when a window moves to another one.
            tracing::info!(
                session = session.0,
                viewer = %s.name,
                window = window.0,
                codec = codec.codec.name().unwrap_or("unknown"),
                encoder = if codec.hardware { "hardware" } else { "software" },
                "streaming a GUI window"
            );
        }
        let Some(win) = self.windows.get(&window) else {
            return;
        };
        let key = (window, codec);
        if !self.streams.contains_key(&key) {
            let Some(backend) = self.encoders.iter().find(|e| e.offer() == codec).cloned() else {
                return;
            };
            // Lossy codecs blur thin text; `raw` is exact already.
            let pacer = match codec.codec {
                CodecId::RAW => Pacer::new(),
                _ => Pacer::new().with_refinement(),
            };
            let mut stream = Stream {
                generation: self.next_generation,
                pacer,
                backend,
                encoder: None,
                busy: false,
                produced: false,
                restarted: false,
                viewers: Vec::new(),
                awaiting_from: None,
                seed_at: None,
            };
            self.next_generation += 1;
            if let Some(frame) = win.frame.clone() {
                let held_back = win
                    .resized_at
                    .filter(|_| !win.frame_after_resize)
                    .map(|at| at + RESIZE_TIMEOUT)
                    .filter(|until| now() < *until);
                match held_back {
                    Some(until) => stream.seed_at = Some(until),
                    None => stream.pacer.offer(frame),
                }
            }
            self.streams.insert(key, stream);
        }
        if let Some(stream) = self.streams.get_mut(&key) {
            stream.viewers.push(session);
            stream.pacer.add_viewer(session);
        }
        self.refresh_watch(window);
    }

    /// Tells the backend when `window` got its first stream or lost its last.
    fn refresh_watch(&mut self, window: WindowId) {
        let watched = self.streams.keys().any(|(id, _)| *id == window);
        let Some(win) = self.windows.get_mut(&window) else {
            return;
        };
        if win.watched != watched {
            win.watched = watched;
            // A window waiting for the app has no backend window to tell.
            if !win.gone {
                self.backend.send(Command::Watch {
                    window: win.backend_id,
                    watched,
                });
            }
        }
    }

    /// The stream `session` watches `window` in.
    fn stream_of(&mut self, session: SessionId, window: WindowId) -> Option<&mut Stream> {
        let codec = self.codec_of(session, window)?;
        self.streams.get_mut(&(window, codec))
    }

    /// Handles a message the session's role may send.
    fn on_message(&mut self, session: SessionId, message: ClientMessage) {
        if !self.sessions.contains_key(&session) {
            return;
        }
        let now = now();
        match message {
            ClientMessage::FrameAck { window, seq } => {
                self.arbiter.alive(session, now);
                if let Some(stream) = self.stream_of(session, window) {
                    stream.pacer.ack(session, seq, now);
                }
            }
            ClientMessage::KeyframeRequest { window } => {
                self.arbiter.alive(session, now);
                if let Some(stream) = self.stream_of(session, window) {
                    stream.pacer.request_keyframe(session);
                }
            }
            ClientMessage::KeepAlive => self.arbiter.alive(session, now),
            ClientMessage::Screenshot { request, window } => {
                self.arbiter.alive(session, now);
                self.screenshot(session, request, window, now);
            }
            ClientMessage::Sync { request } => {
                self.arbiter.alive(session, now);
                self.sync(session, request, now);
            }
            ClientMessage::UnitProcess {
                pid,
                start_time,
                job,
            } => {
                self.identity_deadline = None;
                self.identity = Some((pid, start_time));
                self.backend.send(Command::UnitIdentity {
                    pid,
                    start_time,
                    job,
                });
            }
            // The unit's run is over: viewers show Closed, and serving ends
            // once this turn sent them that.
            ClientMessage::UnitExited { code } => {
                self.backend.send(Command::UnitExited { code });
                self.stopped = true;
                for window in self.windows.values_mut() {
                    window.lock.service_stopped();
                }
                self.ending.get_or_insert(Ok(()));
            }
            ClientMessage::LaneFrozen | ClientMessage::LaneThawed => {
                let frozen = matches!(message, ClientMessage::LaneFrozen);
                self.frozen = frozen;
                for window in self.windows.values_mut() {
                    window.lock.set_frozen(frozen);
                }
                self.backend.send(match frozen {
                    true => Command::Frozen,
                    false => Command::Thawed,
                });
                if !frozen {
                    self.apply_frozen_resizes();
                }
            }
            // The reader never forwards a hello.
            ClientMessage::Hello(_) => {}
            input => self.input(session, input, now),
        }
    }

    /// Handles input from a viewer or tool.
    fn input(&mut self, session: SessionId, message: ClientMessage, now: Instant) {
        self.activity(now);
        let released = self.arbiter.expire(now);
        self.release(released);
        let window = match &message {
            ClientMessage::Pointer(p) => Some(p.window),
            ClientMessage::Wheel(w) => Some(w.window),
            ClientMessage::Key(k) => Some(k.window),
            ClientMessage::PointerLeft { window }
            | ClientMessage::Text { window, .. }
            | ClientMessage::Focus { window, .. }
            | ClientMessage::Resize { window, .. }
            | ClientMessage::Close { window } => Some(*window),
            _ => None,
        };
        if let (Some(window), Some(s)) = (window, self.sessions.get_mut(&session)) {
            s.last_input_window = Some(window);
        }
        match message {
            ClientMessage::Resize {
                window,
                size,
                request,
            } => return self.resize(session, window, size, request),
            // A close request reaches even a frozen app, which handles it on thaw.
            ClientMessage::Close { window } => {
                if let Some(win) = self.windows.get(&window).filter(|w| !w.gone) {
                    self.backend.send(Command::Close {
                        window: win.backend_id,
                    });
                }
                return;
            }
            ClientMessage::Clipboard { text } => return self.clipboard(text, now),
            _ => {}
        }
        let Some(window) = window else {
            return;
        };
        // A release always goes through, so nothing stays held on the app,
        // or with the arbiter, because the window locked or went meanwhile.
        let release = match &message {
            ClientMessage::Pointer(p) => !Buttons(self.buttons.0 & !p.buttons.0).is_empty(),
            ClientMessage::Key(k) => !k.down,
            _ => false,
        };
        let target = self
            .windows
            .get(&window)
            .filter(|w| !w.gone)
            .map(|w| (w.backend_id, w.lock.state(now).is_locked()));
        let (target, only_release) = match target {
            Some((id, false)) => (Some(id), false),
            Some((id, true)) if release => (Some(id), true),
            None if release => (None, true),
            _ => {
                self.arbiter.alive(session, now);
                return;
            }
        };
        // A press, plain motion or a scroll outside the window's geometry is
        // dropped, so a backend on the real desktop never sends it to whatever
        // lies there. A drag that leaves the window and its release go on.
        let outside = |position: Point| {
            let size = self
                .windows
                .get(&window)
                .map(|w| w.info.size)
                .unwrap_or_default();
            !(0..i64::from(size.width)).contains(&i64::from(position.x))
                || !(0..i64::from(size.height)).contains(&i64::from(position.y))
        };
        let stray = match &message {
            ClientMessage::Pointer(p) if !only_release => {
                outside(p.position)
                    && (self.buttons.is_empty()
                        || !p.buttons.pressed_since(self.buttons).is_empty())
            }
            ClientMessage::Wheel(w) => outside(w.position),
            _ => false,
        };
        if stray {
            self.arbiter.alive(session, now);
            return;
        }
        let mut message = message;
        if only_release && let ClientMessage::Pointer(pointer) = &mut message {
            // A press that came with the release is dropped; the release stays.
            pointer.buttons = Buttons(pointer.buttons.0 & self.buttons.0);
        }
        let command = match message {
            ClientMessage::Pointer(pointer) => {
                match self.arbiter.pointer(session, pointer.buttons, now) {
                    Verdict::Accept => {
                        self.buttons = pointer.buttons;
                        match target {
                            Some(target) => {
                                self.last_pointer = Some((target, pointer.position));
                                Some(Command::Pointer(Pointer {
                                    window: target,
                                    ..pointer
                                }))
                            }
                            // The window is gone; the pointer is still down on
                            // the display (a Windows host's real one), so release
                            // it where it last was.
                            None => self.last_pointer.map(|(window, position)| {
                                Command::Pointer(Pointer {
                                    window,
                                    position,
                                    buttons: pointer.buttons,
                                    screen_delta: None,
                                })
                            }),
                        }
                    }
                    Verdict::Drop => None,
                }
            }
            ClientMessage::Key(key) => match self.arbiter.key(session, key.code, key.down, now) {
                Verdict::Accept => match target.or(self.last_key_window) {
                    Some(window) => {
                        self.last_key_window = Some(window);
                        Some(Command::Key(Key { window, ..key }))
                    }
                    None => None,
                },
                Verdict::Drop => None,
            },
            ClientMessage::Text { text, .. } => match (target, self.arbiter.text(session, now)) {
                (Some(target), Verdict::Accept) => Some(Command::Text {
                    window: target,
                    text,
                }),
                _ => None,
            },
            ClientMessage::Wheel(wheel) => match (target, self.arbiter.wheel(session, now)) {
                (Some(target), Verdict::Accept) => Some(Command::Wheel(Wheel {
                    window: target,
                    ..wheel
                })),
                _ => None,
            },
            ClientMessage::PointerLeft { .. } => match (target, self.arbiter.wheel(session, now)) {
                (Some(target), Verdict::Accept) => Some(Command::PointerLeft { window: target }),
                _ => None,
            },
            ClientMessage::Focus { focused, .. } => {
                match (target, self.arbiter.wheel(session, now)) {
                    (Some(target), Verdict::Accept) => Some(Command::Focus {
                        window: target,
                        focused,
                    }),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(command) = command {
            self.backend.send(command);
        }
        self.refresh_holder(now);
    }

    /// Hands clipboard text to the backend at most once per [`CLIPBOARD_GAP`];
    /// text that comes sooner replaces any still waiting.
    fn clipboard(&mut self, text: String, now: Instant) {
        if self
            .clipboard_sent
            .is_some_and(|at| now < at + CLIPBOARD_GAP)
        {
            self.clipboard_pending = Some(text);
            return;
        }
        self.clipboard_pending = None;
        self.clipboard_sent = Some(now);
        self.backend.send(Command::Clipboard { text });
    }

    /// Releases on the backend what silent or departed clients held.
    fn release(&mut self, released: Vec<(SessionId, Released)>) {
        for (_, held) in released {
            if !held.buttons.is_empty()
                && let Some((window, position)) = self.last_pointer
            {
                self.buttons = Buttons(self.buttons.0 & !held.buttons.0);
                self.backend.send(Command::Pointer(Pointer {
                    window,
                    position,
                    buttons: self.buttons,
                    screen_delta: None,
                }));
            }
            if let Some(window) = self.last_key_window {
                for code in held.keys {
                    self.backend.send(Command::Key(Key {
                        window,
                        code,
                        down: false,
                    }));
                }
            }
        }
    }

    /// Tells viewers and tools when the input holder changed.
    fn refresh_holder(&mut self, now: Instant) {
        let holder = self.arbiter.holder(now);
        if holder != self.holder {
            self.holder = holder;
            let notice = HostMessage::InputHolder(self.holder_notice());
            self.broadcast(sees_windows, &notice);
        }
    }

    /// The notice naming the current holder.
    fn holder_notice(&self) -> Option<Holder> {
        let session = self.holder?;
        let s = self.sessions.get(&session)?;
        Some(Holder {
            session,
            client_id: s.client_id.clone(),
            name: s.name.clone(),
        })
    }

    /// Input counts as lane activity, reported at most once per heartbeat interval.
    fn activity(&mut self, now: Instant) {
        if self
            .last_activity
            .is_some_and(|at| now < at + HEARTBEAT_INTERVAL)
        {
            return;
        }
        self.last_activity = Some(now);
        if let Some(callback) = &self.on_activity {
            callback();
        }
        self.broadcast(|role| role == Role::Control, &HostMessage::Activity);
    }

    /// Forwards a resize request and remembers whom to answer. A frozen
    /// app cannot resize, so the request is answered at once and dropped.
    fn resize(&mut self, session: SessionId, window: WindowId, size: Size, request: u32) {
        let Some(win) = self.windows.get(&window).filter(|w| !w.gone) else {
            return;
        };
        let backend_id = win.backend_id;
        if self.frozen {
            // Any frame from now on ends the viewer's own Resizing; Frozen
            // shows meanwhile. The newest size is applied on thaw, so the
            // window ends at the size the viewer has.
            if let Some(win) = self.windows.get_mut(&window) {
                win.frozen_resize = Some(size);
            }
            let answer = HostMessage::ResizeApplied {
                window,
                request,
                from_seq: 0,
            };
            return self.send(session, &answer);
        }
        let id = self.next_id;
        self.next_id += 1;
        let pending = self.resizes.iter().filter(|r| r.window == window).count();
        if pending >= MAX_PENDING_RESIZES
            && let Some(oldest) = self.resizes.iter().position(|r| r.window == window)
        {
            self.resizes.remove(oldest);
        }
        self.resizes.push(PendingResize {
            id,
            window,
            session,
            request,
        });
        self.backend.send(Command::Resize {
            window: backend_id,
            size,
            id,
        });
    }

    /// Sends the backend the newest size asked for per window while the lane
    /// was frozen. The requests were answered then, so the change that
    /// follows answers nobody's request, as a change the app made would.
    fn apply_frozen_resizes(&mut self) {
        let mut resizes = Vec::new();
        for win in self.windows.values_mut() {
            if let Some(size) = win.frozen_resize.take()
                && !win.gone
            {
                resizes.push((win.backend_id, size));
            }
        }
        for (window, size) in resizes {
            let id = self.next_id;
            self.next_id += 1;
            self.backend.send(Command::Resize { window, size, id });
        }
    }

    /// Answers a screenshot: from the cached frame of a window viewers watch,
    /// which the backend keeps current, or from a frame asked for now.
    fn screenshot(
        &mut self,
        session: SessionId,
        request: u32,
        window: Option<WindowId>,
        now: Instant,
    ) {
        let target = match window {
            Some(id) => self.windows.get(&id),
            None => self.windows.values().find(|w| w.is_toplevel() && !w.gone),
        };
        // Answered at once, so it is not work in progress.
        let Some(win) = target.filter(|w| !w.gone) else {
            let answer = HostMessage::Screenshot {
                request,
                result: ScreenshotResult::NoSuchWindow,
            };
            return self.send(session, &answer);
        };
        let (window, current) = (win.info.id, win.watched && win.frame.is_some());
        if self
            .sessions
            .get(&session)
            .is_none_or(|s| s.screenshots >= MAX_SCREENSHOTS_IN_FLIGHT)
        {
            tracing::debug!(
                session = session.0,
                "closing a GUI connection with too many screenshots in progress"
            );
            self.closing.push(session);
            return;
        }
        if let Some(s) = self.sessions.get_mut(&session) {
            s.screenshots += 1;
        }
        match current {
            true => self.capture(session, request, window),
            false => self.wait_for_frame(session, window, Waiter::Screenshot { request }, now),
        }
    }

    /// Encodes the cached frame of `window` as a raw keyframe on the blocking
    /// pool for a counted screenshot request.
    fn capture(&mut self, session: SessionId, request: u32, window: WindowId) {
        let frame = match self.windows.get(&window).filter(|w| !w.gone) {
            None => {
                return self.answer_screenshot(session, request, ScreenshotResult::NoSuchWindow);
            }
            Some(win) => win.frame.clone(),
        };
        let Some(frame) = frame else {
            return self.answer_screenshot(session, request, ScreenshotResult::NoFrame);
        };
        if self.screenshot_jobs >= MAX_SCREENSHOT_JOBS {
            let busy =
                ScreenshotResult::Failed("the GUI host is busy with other screenshots".into());
            return self.answer_screenshot(session, request, busy);
        }
        self.screenshot_jobs += 1;
        self.tasks.spawn_blocking(move || {
            let work = AssertUnwindSafe(|| screenshot_result(window, &frame));
            let result = std::panic::catch_unwind(work)
                .unwrap_or_else(|_| ScreenshotResult::Failed("the encoder panicked".to_owned()));
            let message = encode(&HostMessage::Screenshot { request, result }).unwrap_or_default();
            Done::Screenshot { session, message }
        });
    }

    /// Sends the answer to a counted screenshot request.
    fn answer_screenshot(&mut self, session: SessionId, request: u32, result: ScreenshotResult) {
        if let Some(s) = self.sessions.get_mut(&session) {
            s.screenshots = s.screenshots.saturating_sub(1);
        }
        self.send(session, &HostMessage::Screenshot { request, result });
    }

    /// Waits for a frame of the window the session last sent input to, or
    /// of the first main window, and answers once it arrives.
    fn sync(&mut self, session: SessionId, request: u32, now: Instant) {
        let pending = self
            .waits
            .iter()
            .filter(|w| w.session == session && matches!(w.waiter, Waiter::Sync { .. }));
        if pending.count() >= MAX_PENDING_SYNCS {
            tracing::debug!(
                session = session.0,
                "closing a GUI connection with too many syncs waiting"
            );
            self.closing.push(session);
            return;
        }
        let last = self
            .sessions
            .get(&session)
            .and_then(|s| s.last_input_window);
        let window = last
            .and_then(|id| self.windows.get(&id))
            .filter(|w| !w.gone)
            .or_else(|| self.windows.values().find(|w| w.is_toplevel() && !w.gone))
            .map(|w| w.info.id);
        match window {
            None => self.send(session, &HostMessage::Synced { request }),
            Some(window) => self.wait_for_frame(session, window, Waiter::Sync { request }, now),
        }
    }

    /// Makes `waiter` wait for a frame of `window` captured from now on. With
    /// a request already out for the window, it waits for the next one.
    fn wait_for_frame(
        &mut self,
        session: SessionId,
        window: WindowId,
        waiter: Waiter,
        now: Instant,
    ) {
        let frame_request = match self.outstanding.contains_key(&window) {
            true => None,
            false => self.request_frame(window, now),
        };
        self.waits.push(FrameWait {
            window,
            session,
            waiter,
            deadline: now + SYNC_TIMEOUT,
            frame_request,
        });
    }

    /// Asks the backend for a frame of `window` and records it as out.
    fn request_frame(&mut self, window: WindowId, now: Instant) -> Option<u64> {
        let backend_id = self.windows.get(&window).filter(|w| !w.gone)?.backend_id;
        let id = self.next_id;
        self.next_id += 1;
        self.backend.send(Command::RequestFrame {
            window: backend_id,
            request: id,
        });
        self.outstanding
            .insert(window, Outstanding { id, sent: now });
        Some(id)
    }

    /// Sends one new frame request for the waits of `window` that came after
    /// the last one, once nothing is out for it.
    fn reissue(&mut self, window: WindowId, now: Instant) {
        let behind = self
            .waits
            .iter()
            .any(|w| w.window == window && w.frame_request.is_none());
        if !behind || self.outstanding.contains_key(&window) {
            return;
        }
        let Some(id) = self.request_frame(window, now) else {
            return;
        };
        for wait in &mut self.waits {
            if wait.window == window && wait.frame_request.is_none() {
                wait.frame_request = Some(id);
            }
        }
    }

    /// A frame of `window` answered request `answered`: complete every wait
    /// it covers, and ask again for those that came after.
    fn frame_answered(&mut self, window: WindowId, answered: u64, now: Instant) {
        if self
            .outstanding
            .get(&window)
            .is_some_and(|o| o.id <= answered)
        {
            self.outstanding.remove(&window);
        }
        let (done, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waits)
            .into_iter()
            .partition(|w| w.window == window && w.frame_request.is_some_and(|id| id <= answered));
        self.waits = waiting;
        for wait in done {
            self.complete(wait);
        }
        self.reissue(window, now);
    }

    /// Answers a wait: its frame came, its window went, or time ran out.
    fn complete(&mut self, wait: FrameWait) {
        match wait.waiter {
            Waiter::Sync { request } => self.send(wait.session, &HostMessage::Synced { request }),
            Waiter::Screenshot { request } => self.capture(wait.session, request, wait.window),
        }
    }

    /// Answers every wait for `window`, which is gone or going.
    fn complete_all(&mut self, window: WindowId) {
        self.outstanding.remove(&window);
        let (done, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waits)
            .into_iter()
            .partition(|w| w.window == window);
        self.waits = waiting;
        for wait in done {
            self.complete(wait);
        }
    }

    /// Handles an event from the backend.
    fn on_event(&mut self, event: Event) {
        match event {
            Event::WindowAdded(info) => self.window_added(info),
            Event::WindowChanged(info) => self.window_changed(info),
            Event::WindowRemoved(id) => self.window_removed(id),
            Event::Frame(frame) => self.frame(frame),
            Event::Resized { window, answers } => self.resized(window, answers),
            Event::Cursor(mut cursor) => {
                if let Some(id) = self.by_backend.get(&cursor.window) {
                    cursor.window = *id;
                    self.broadcast(is_viewer, &HostMessage::Cursor(cursor));
                }
            }
            Event::MoveResizeStarted(mut started) => {
                if let Some(id) = self.by_backend.get(&started.window) {
                    started.window = *id;
                    self.broadcast(is_viewer, &HostMessage::MoveResizeStarted(started));
                }
            }
            Event::X11Lost(problem) => {
                // Only control connections that know the message get it.
                let targets: Vec<_> = self
                    .sessions
                    .iter()
                    .filter(|(_, s)| s.role == Role::Control && s.x11)
                    .map(|(id, _)| *id)
                    .collect();
                if let Some(bytes) = encode(&HostMessage::X11Lost(problem)) {
                    for session in targets {
                        self.push(session, bytes.clone());
                    }
                }
            }
            Event::Clipboard(mut text) => {
                truncate(&mut text, MAX_CLIPBOARD);
                self.broadcast(is_viewer, &HostMessage::Clipboard { text });
            }
        }
    }

    /// Fits a backend's description into the protocol's limits and the ids viewers know.
    fn adapt(&self, mut info: WindowInfo, id: WindowId) -> WindowInfo {
        truncate(&mut info.title, MAX_TITLE);
        truncate(&mut info.app_id, MAX_APP_ID);
        info.size = fit(info.size);
        info.min_size = info.min_size.map(fit);
        info.max_size = info.max_size.map(fit);
        info.parent = info
            .parent
            .map(|parent| self.by_backend.get(&parent).copied().unwrap_or(parent));
        info.id = id;
        info
    }

    /// A window appeared. A main window that opens while another waits for
    /// the app takes that one's place, with streams started afresh so no
    /// picture of the old instance is sent as a keyframe.
    fn window_added(&mut self, info: WindowInfo) {
        let backend_id = info.id;
        if self.by_backend.contains_key(&backend_id) {
            tracing::debug!(
                window = backend_id.0,
                "the GUI backend added a window twice"
            );
            return;
        }
        let now = now();
        let toplevel = info.kind == WindowKind::Toplevel && info.parent.is_none();
        let waiting = self
            .windows
            .values()
            .find(|w| w.gone && w.is_toplevel())
            .map(|w| w.info.id)
            .filter(|_| toplevel);
        if let Some(shown) = waiting {
            let mut info = self.adapt(info, shown);
            self.by_backend.insert(backend_id, shown);
            self.streams.retain(|(id, _), _| *id != shown);
            let Some(win) = self.windows.get_mut(&shown) else {
                return;
            };
            win.backend_id = backend_id;
            win.gone = false;
            win.frame = None;
            win.resized_at = None;
            win.awaiting_frame = false;
            // A size asked for before this instance of the app existed.
            win.frozen_resize = None;
            // The new backend window has not been told anything yet.
            win.watched = false;
            win.ranked = None;
            win.lock.window_back();
            win.sent_lock = win.lock.state(now);
            info.lock = win.sent_lock;
            win.info = info.clone();
            self.broadcast(sees_windows, &HostMessage::WindowChanged(info));
            self.watch_all(shown);
            return;
        }
        if self.windows.len() >= MAX_WINDOWS {
            tracing::warn!(
                "the GUI backend has more windows than the protocol lists; ignoring one"
            );
            return;
        }
        let mut lock = HostLock::new();
        lock.set_frozen(self.frozen);
        if self.stopped {
            lock.service_stopped();
        }
        let mut info = self.adapt(info, backend_id);
        info.lock = lock.state(now);
        self.by_backend.insert(backend_id, backend_id);
        self.windows.insert(
            backend_id,
            Window {
                info: info.clone(),
                backend_id,
                sent_lock: info.lock,
                lock,
                frame: None,
                resized_at: None,
                frame_after_resize: false,
                awaiting_frame: false,
                resize_answers: HashMap::new(),
                frozen_resize: None,
                gone: false,
                watched: false,
                ranked: None,
            },
        );
        self.broadcast(sees_windows, &HostMessage::WindowAdded(info));
        self.watch_all(backend_id);
    }

    /// Adds every viewer to `window`'s streams.
    fn watch_all(&mut self, window: WindowId) {
        let viewers: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.role == Role::Viewer)
            .map(|(id, _)| *id)
            .collect();
        for viewer in viewers {
            self.watch(window, viewer);
        }
    }

    /// A window's description changed.
    fn window_changed(&mut self, info: WindowInfo) {
        let Some(&shown) = self.by_backend.get(&info.id) else {
            return;
        };
        let mut info = self.adapt(info, shown);
        let Some(win) = self.windows.get_mut(&shown) else {
            return;
        };
        info.lock = win.sent_lock;
        win.info = info.clone();
        self.broadcast(sees_windows, &HostMessage::WindowChanged(info));
    }

    /// A window closed. The last main window of a running service waits for
    /// the app to open another; anything else goes at once.
    fn window_removed(&mut self, backend_id: WindowId) {
        let Some(shown) = self.by_backend.remove(&backend_id) else {
            return;
        };
        self.resizes.retain(|r| r.window != shown);
        let other_main = self
            .windows
            .values()
            .any(|w| w.info.id != shown && w.is_toplevel() && !w.gone);
        let Some(win) = self.windows.get_mut(&shown) else {
            return;
        };
        if win.is_toplevel() && !other_main && !self.stopped {
            win.gone = true;
            win.frame = None;
            win.lock.window_gone(now());
            self.complete_all(shown);
        } else {
            self.remove_window(shown);
        }
    }

    /// Forgets a window and tells viewers and tools.
    fn remove_window(&mut self, window: WindowId) {
        if let Some(win) = self.windows.remove(&window) {
            self.by_backend.remove(&win.backend_id);
        }
        self.streams.retain(|(id, _), _| *id != window);
        for session in self.sessions.values_mut() {
            session.window_codecs.remove(&window);
            session.excluded.remove(&window);
        }
        self.resizes.retain(|r| r.window != window);
        self.complete_all(window);
        self.broadcast(sees_windows, &HostMessage::WindowRemoved { window });
    }

    /// A frame arrived: cache it, offer it to the window's streams, and
    /// answer what waited for it.
    fn frame(&mut self, captured: CapturedFrame) {
        let Some(&shown) = self.by_backend.get(&captured.window) else {
            return;
        };
        let Some(win) = self.windows.get_mut(&shown) else {
            return;
        };
        let size = Size::new(captured.frame.width(), captured.frame.height());
        let resized = win
            .frame
            .as_ref()
            .is_none_or(|f| (f.width(), f.height()) != (size.width, size.height));
        win.frame = Some(captured.frame.clone());
        win.frame_after_resize = true;
        // A new size can change which encoders take the window and their
        // order; the frame is offered first, so a stream it moves to starts
        // from it.
        if resized {
            win.rerank(size);
        }
        let mut streams = 0;
        for ((window, _), stream) in &mut self.streams {
            if *window == shown {
                stream.pacer.offer(captured.frame.clone());
                stream.seed_at = None;
                streams += 1;
            }
        }
        if streams == 0 && win.awaiting_frame {
            win.awaiting_frame = false;
            win.lock.frame_queued();
        }
        if resized {
            self.reassign(shown);
        }
        if let Some(id) = captured.answers {
            self.frame_answered(shown, id, now());
        }
    }

    /// The backend applied a size change: lock the window and tell every
    /// viewer from which sequence number its frames follow the change.
    fn resized(&mut self, backend_id: WindowId, answers: Option<u64>) {
        let Some(&shown) = self.by_backend.get(&backend_id) else {
            return;
        };
        let now = now();
        // A size the app chose itself (none asked for), while nobody streams
        // the window: no click can be aimed at the old layout of a picture
        // nobody sees, and no frame would end the lock, so the window stays
        // unlocked instead of locking until the timeout.
        let asked = answers.is_some() || self.resizes.iter().any(|r| r.window == shown);
        let streamed = self.streams.keys().any(|(window, _)| *window == shown);
        let Some(win) = self.windows.get_mut(&shown) else {
            return;
        };
        if asked || streamed {
            win.lock.resize_applied(now);
            win.awaiting_frame = true;
        }
        win.resized_at = Some(now);
        win.frame_after_resize = false;
        // Requests are answered in order, so a merged change answers each
        // session with its newest request.
        let mut answered = HashMap::new();
        if let Some(id) = answers {
            self.resizes.retain(|r| {
                let covered = r.window == shown && r.id <= id;
                if covered {
                    answered.insert(r.session, r.request);
                }
                !covered
            });
        }
        if let Some(win) = self.windows.get_mut(&shown) {
            win.resize_answers = answered.clone();
        }
        let mut from = HashMap::new();
        for ((window, _), stream) in &mut self.streams {
            if *window != shown {
                continue;
            }
            let first = stream.pacer.resize_applied(now);
            stream.awaiting_from = Some(first);
            if stream.seed_at.is_some() {
                stream.seed_at = Some(now + RESIZE_TIMEOUT);
            }
            for viewer in &stream.viewers {
                from.insert(*viewer, first);
            }
        }
        self.refresh_locks(now);
        let targets: Vec<_> = self.sessions.iter().map(|(id, s)| (*id, s.role)).collect();
        for (session, role) in targets {
            let request = answered.get(&session).copied();
            let from_seq = match role {
                Role::Viewer => from.get(&session).copied().unwrap_or(0),
                Role::Tool if request.is_some() => 0,
                _ => continue,
            };
            self.send(
                session,
                &HostMessage::ResizeApplied {
                    window: shown,
                    request: request.unwrap_or(0),
                    from_seq,
                },
            );
        }
    }

    /// Ends Resizing for `window` once none of its streams waits for a frame
    /// after the change.
    fn check_resize_done(&mut self, window: WindowId) {
        let waiting = self
            .streams
            .iter()
            .any(|((id, _), s)| *id == window && s.awaiting_from.is_some());
        if let Some(win) = self.windows.get_mut(&window)
            && win.awaiting_frame
            && !waiting
        {
            win.awaiting_frame = false;
            win.lock.frame_queued();
        }
    }

    /// Sends LockChanged for every window whose state changed, and forgets
    /// windows that waited past the grace period.
    fn refresh_locks(&mut self, now: Instant) {
        let mut changed = Vec::new();
        let mut closed = Vec::new();
        for (id, win) in &mut self.windows {
            let state = win.lock.state(now);
            if state != win.sent_lock {
                win.sent_lock = state;
                win.info.lock = state;
                changed.push((*id, state));
            }
            if win.gone && state == LockState::Closed && !self.stopped {
                closed.push(*id);
            }
        }
        for (window, state) in changed {
            self.broadcast(sees_windows, &HostMessage::LockChanged { window, state });
        }
        for window in closed {
            self.remove_window(window);
        }
    }

    /// Starts an encode for every idle stream the pacer has a frame for.
    fn pump(&mut self, now: Instant) {
        for (key, stream) in &mut self.streams {
            if stream.busy {
                continue;
            }
            let Some(job) = stream.pacer.poll(now) else {
                continue;
            };
            stream.busy = true;
            let encoder = stream.encoder.take();
            let backend = stream.backend.clone();
            let (key, generation) = (*key, stream.generation);
            let (seq, keyframe, recipients) = (job.seq, job.keyframe, job.recipients.clone());
            self.tasks.spawn_blocking(move || {
                let work = AssertUnwindSafe(|| encode_frame(encoder, &*backend, key, job));
                let (encoder, result) = std::panic::catch_unwind(work)
                    .unwrap_or_else(|_| (None, Err(EncodeFailure::Panicked)));
                Done::Encoded {
                    key,
                    generation,
                    seq,
                    keyframe,
                    recipients,
                    encoder,
                    result,
                }
            });
        }
    }

    /// Handles finished blocking work.
    fn on_done(&mut self, done: Done) {
        match done {
            Done::UnitChecked { alive } => self.unit_checked(alive),
            Done::Encoded {
                key,
                generation,
                seq,
                keyframe,
                recipients,
                encoder,
                result,
            } => {
                let Some(stream) = self
                    .streams
                    .get_mut(&key)
                    .filter(|s| s.generation == generation)
                else {
                    return;
                };
                stream.busy = false;
                stream.encoder = encoder;
                // A skipped frame after the change means the picture did not
                // change, which ends Resizing as much as a sent one.
                let after_resize = stream.awaiting_from.is_some_and(|from| seq >= from);
                match result {
                    Ok(Some((message, coded_keyframe))) => {
                        stream.produced = true;
                        stream.pacer.encoded(seq, message.len(), coded_keyframe);
                        let targets: Vec<_> = recipients
                            .into_iter()
                            .filter(|r| stream.viewers.contains(r))
                            .collect();
                        if after_resize {
                            stream.awaiting_from = None;
                        }
                        for viewer in targets {
                            self.push(viewer, message.clone());
                        }
                    }
                    Ok(None) => {
                        stream.pacer.skipped(seq);
                        if after_resize {
                            stream.awaiting_from = None;
                        }
                    }
                    // Past the encoder's limits: this window's viewers of it
                    // take the next codec while it is that large, and the
                    // encoder stays offered. Frames are checked as they
                    // arrive, so this is a frame that raced that check.
                    Err(error @ EncodeFailure::TooLarge { .. }) => {
                        tracing::info!(%error, window = key.0.0, codec = ?key.1.codec.name(), hardware = key.1.hardware, "a GUI window is too large for its encoder; its viewers take the next codec");
                        stream.pacer.skipped(seq);
                        return self.reassign(key.0);
                    }
                    // A timeout or a lost device after frames came out: one
                    // new encoder, with a keyframe for everybody.
                    Err(error)
                        if stream.encoder.is_none() && stream.produced && !stream.restarted =>
                    {
                        tracing::warn!(%error, window = key.0.0, "a GUI encoder failed mid-stream; starting a new one");
                        stream.restarted = true;
                        stream.produced = false;
                        stream.pacer.restart();
                    }
                    Err(error) if stream.encoder.is_none() => {
                        return self.stream_failed(key, &error);
                    }
                    Err(error) => {
                        tracing::warn!(%error, window = key.0.0, "a GUI frame was not encoded");
                        stream.pacer.skipped(seq);
                        // The pacer counted the keyframe as sent; its viewers still need one.
                        if keyframe {
                            for viewer in recipients {
                                stream.pacer.request_keyframe(viewer);
                            }
                        }
                    }
                }
                if after_resize {
                    self.check_resize_done(key.0);
                }
            }
            Done::Screenshot { session, message } => {
                self.screenshot_jobs = self.screenshot_jobs.saturating_sub(1);
                if let Some(s) = self.sessions.get_mut(&session) {
                    s.screenshots = s.screenshots.saturating_sub(1);
                }
                if !message.is_empty() {
                    self.push(session, message);
                }
            }
        }
    }

    /// The encoder of stream `key` could not start, or failed again after
    /// its one restart: a strike against the encoder, and the stream's
    /// viewers take the next codec for that window. At [`START_STRIKES`]
    /// nobody gets the encoder again.
    fn stream_failed(&mut self, key: StreamKey, error: &EncodeFailure) {
        let offer = key.1;
        let now = now();
        let strikes = self.strikes.entry(offer).or_default();
        strikes.retain(|at| now.saturating_duration_since(*at) < STRIKE_WINDOW);
        strikes.push_back(now);
        let count = strikes.len();
        if count >= START_STRIKES {
            return self.encoder_failed(offer, error);
        }
        tracing::warn!(%error, window = key.0.0, codec = ?offer.codec.name(), hardware = offer.hardware, strikes = count, "a GUI encoder did not start; this window's viewers take the next codec");
        self.exclude(key);
    }

    /// Nobody gets the encoder of `offer` again, and its viewers move to the
    /// next codec both ends share, starting with a keyframe. Frames name
    /// their codec, so clients follow.
    fn encoder_failed(&mut self, offer: CodecOffer, error: &EncodeFailure) {
        if !self.failed_encoders.insert(offer) {
            return;
        }
        tracing::warn!(%error, codec = ?offer.codec.name(), hardware = offer.hardware, "a GUI encoder failed; its viewers fall back to another codec");
        let (encoders, failed) = (&self.encoders, &self.failed_encoders);
        for (id, s) in &mut self.sessions {
            if s.codec == Some(offer) {
                s.codec = choose(encoders, |o| failed.contains(o), &s.decoders);
                if s.codec.is_none() && s.role == Role::Viewer {
                    tracing::warn!(
                        session = id.0,
                        "closing a GUI viewer that has no codec left"
                    );
                    self.closing.push(*id);
                }
            }
        }
        let windows: Vec<_> = self.windows.keys().copied().collect();
        for window in windows {
            self.reassign(window);
        }
    }

    /// The viewers of stream `key` are not given its encoder for that window
    /// again, and move to the next codec, starting with a keyframe.
    fn exclude(&mut self, key: StreamKey) {
        let (window, offer) = key;
        let viewers = self
            .streams
            .get(&key)
            .map(|s| s.viewers.clone())
            .unwrap_or_default();
        for session in viewers {
            if let Some(s) = self.sessions.get_mut(&session) {
                s.excluded.entry(window).or_default().insert(offer);
            }
        }
        self.reassign(window);
    }

    /// Tells a viewer moved to the stream `key` from which sequence number
    /// its frames follow the size change `window` still waits on, since the
    /// number it got belongs to its old stream.
    fn resize_again(
        &mut self,
        window: WindowId,
        session: SessionId,
        key: StreamKey,
        new_stream: bool,
    ) {
        let Some(win) = self.windows.get(&window).filter(|w| w.awaiting_frame) else {
            return;
        };
        let request = win.resize_answers.get(&session).copied().unwrap_or(0);
        let Some(stream) = self.streams.get_mut(&key) else {
            return;
        };
        // Every frame of a new stream comes after the change (a cached one
        // from before it is held back), and so does every frame of an
        // existing stream that already sent its first one after it.
        if new_stream {
            stream.awaiting_from = Some(1);
        }
        let from_seq = stream.awaiting_from.unwrap_or(1);
        let answer = HostMessage::ResizeApplied {
            window,
            request,
            from_seq,
        };
        self.send(session, &answer);
    }

    /// The backend stopped: every window is Closed, and connections send what
    /// is queued and close.
    fn backend_gone(&mut self) {
        self.stopped = true;
        for window in self.windows.values_mut() {
            window.lock.service_stopped();
        }
        self.refresh_locks(now());
        self.close_all();
    }

    /// Closes every connection after what is queued for it.
    fn close_all(&mut self) {
        for session in self.sessions.values() {
            session.outbox.close(true);
        }
    }
}

/// The best codec for `decoders` among `encoders`, without those `skip`
/// rules out.
fn choose(
    encoders: &[Arc<dyn EncoderBackend>],
    skip: impl Fn(&CodecOffer) -> bool,
    decoders: &[CodecOffer],
) -> Option<CodecOffer> {
    let available: Vec<_> = encoders
        .iter()
        .map(|e| e.offer())
        .filter(|offer| !skip(offer))
        .collect();
    select(&available, decoders).map(|chosen| CodecOffer {
        codec: chosen.codec,
        hardware: chosen.encoder_hardware,
    })
}

/// Roles that get window descriptions, lock changes and the input holder.
fn sees_windows(role: Role) -> bool {
    matches!(role, Role::Viewer | Role::Tool)
}

/// Roles that get the cursor, moves and the clipboard.
fn is_viewer(role: Role) -> bool {
    role == Role::Viewer
}

/// Encodes a host message, logging the rare one that does not fit.
fn encode(message: &HostMessage) -> Option<Bytes> {
    let mut out = BytesMut::new();
    match message.encode(&mut out) {
        Ok(()) => Some(out.freeze()),
        Err(error) => {
            tracing::warn!(%error, "a GUI message could not be encoded");
            None
        }
    }
}

/// `size` with each side cut to [`MAX_DIMENSION`].
fn fit(size: Size) -> Size {
    Size::new(
        size.width.min(MAX_DIMENSION),
        size.height.min(MAX_DIMENSION),
    )
}

/// Cuts `text` to at most `max` bytes on a character boundary.
fn truncate(text: &mut String, max: usize) {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

/// The encoder to keep, if any, and the frame message with whether it is a
/// keyframe, or why there is none.
type Encoded = (
    Option<Box<dyn VideoEncoder>>,
    Result<Option<(Bytes, bool)>, EncodeFailure>,
);

/// Encodes one frame of a stream and writes its message. Runs on the
/// blocking pool.
fn encode_frame(
    encoder: Option<Box<dyn VideoEncoder>>,
    backend: &dyn EncoderBackend,
    (window, offer): StreamKey,
    job: Encode<Frame>,
) -> Encoded {
    let (width, height) = (job.frame.width(), job.frame.height());
    if !backend.fits(width, height) {
        return (None, Err(EncodeFailure::TooLarge { width, height }));
    }
    let mut encoder = match encoder {
        Some(encoder) => encoder,
        None => match backend.encoder() {
            Ok(encoder) => encoder,
            Err(error) => return (None, Err(error.into())),
        },
    };
    let params = EncodeParams {
        bitrate_bps: job.target.bitrate_bps,
        frame_interval: job.target.frame_interval,
        quality: job.target.quality,
        keyframe: job.keyframe,
        refine: job.refine,
    };
    let result = match encoder.encode(&job.frame, &params) {
        Ok(Some(encoded)) => {
            let message = HostMessage::VideoFrame(VideoFrame {
                window,
                seq: job.seq,
                codec: offer.codec,
                keyframe: encoded.keyframe,
                size: Size::new(encoded.width, encoded.height),
                timestamp_us: u64::try_from(job.frame.timestamp().as_micros()).unwrap_or(u64::MAX),
                payload: encoded.payload,
            });
            let mut out = BytesMut::new();
            message
                .encode(&mut out)
                .map(|()| Some((out.freeze(), encoded.keyframe)))
                .map_err(Into::into)
        }
        Ok(None) => Ok(None),
        // A frame the encoder cannot take is that frame's problem; any other
        // error means the encoder broke mid-stream (a hardware encoder's
        // device went away), and losing it moves its viewers to another codec.
        Err(error @ CodecError::InvalidFrame(_)) => Err(error.into()),
        Err(error) => return (None, Err(error.into())),
    };
    (Some(encoder), result)
}

/// One window's picture as a raw keyframe.
fn screenshot_result(window: WindowId, frame: &Frame) -> ScreenshotResult {
    let params = EncodeParams {
        bitrate_bps: 0,
        frame_interval: std::time::Duration::ZERO,
        quality: 100,
        keyframe: true,
        refine: false,
    };
    match RawEncoder::new().encode(frame, &params) {
        Ok(Some(encoded)) => ScreenshotResult::Image(Screenshot {
            window,
            size: Size::new(encoded.width, encoded.height),
            codec: CodecId::RAW,
            payload: encoded.payload,
        }),
        // A keyframe is never skipped.
        Ok(None) => ScreenshotResult::NoFrame,
        Err(error) => ScreenshotResult::Failed(error.to_string()),
    }
}
