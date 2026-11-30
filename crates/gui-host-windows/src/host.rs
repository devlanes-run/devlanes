//! The desktop thread: it finds the unit's windows and follows them through
//! the window event hook, starts and stops their captures, and turns the
//! host's commands into window changes and input.
//!
//! Input goes into the one pointer and keyboard of the desktop, so before
//! each press, key or text the window that would get it is checked: a
//! press goes to the window on top at that point, keys to the foreground
//! window. When that is not one of the unit's windows the host brings the
//! target to the front; when Windows refuses, the input is dropped rather
//! than sent to another program. A drag that leaves the window is held at
//! its edge, since past it lies another program.

use std::collections::{HashSet, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use devlanes_gui_codec::Frame;
use devlanes_gui_host::{Command, Event, EventSink};
use devlanes_gui_proto::{
    Buttons, Cursor, CursorShape, Key, KeyCode, LockState, Point, Pointer, Size, Wheel, WheelUnit,
    WindowId, WindowInfo, WindowKind,
};
use devlanes_sys_windows::capture::{self, CaptureDevice, WindowCapture};
use devlanes_sys_windows::desktop::{
    self, Pump, Rect, SystemCursor, Waker, Window, WindowEvent, WindowEventKind, WindowEvents,
    WindowFacts,
};
use devlanes_sys_windows::input::{self, Input, MouseButton};
use devlanes_sys_windows::token;

use crate::clip;
use crate::filter::{self, Shape, Verdict};
use crate::keys::{self, Modifier};
use crate::stream::{Picture, Stream};
use crate::typing::{self, Repeater};
use crate::unit::Unit;

/// How often the unit's processes and windows are read again, for what the
/// event hook missed.
const RESCAN: Duration = Duration::from_secs(1);

/// The longest the input after a button press waits for the pressed window
/// to draw: toolkits such as egui move focus to a text field one frame
/// after the click and drop keys that come in that frame. The same bound as
/// the Linux host's wait for the app's next commit.
const PRESS_SETTLE: Duration = Duration::from_millis(150);

/// How often, after asking Windows for the foreground or the top of the
/// windows, the answer is read again, and how far apart: the switch is not
/// synchronous, and a check in the same instant can read the old window.
const FORWARD_CHECKS: u32 = 3;
const FORWARD_STEP: Duration = Duration::from_millis(10);

/// How many times the foreground is asked for before the input is dropped.
/// AutoHotkey's `WinActivate` tries five times, and found two enough
/// (`SetForegroundWindowEx` in its `source/window.cpp`).
const FOREGROUND_TRIES: u32 = 5;

/// What bringing a window forward needs from the desktop, so the steps can
/// be tested without one.
trait Forward {
    /// Whether input now reaches the window: it is on top at the point for
    /// a press, or the foreground window for keys.
    fn reaches(&mut self) -> bool;
    /// Asks for the foreground; the answer is not to be trusted either way.
    fn set_foreground(&mut self) -> bool;
    /// Sends a release of Alt.
    fn alt_up(&mut self);
    /// Waits a moment.
    fn pause(&mut self, how_long: Duration);
}

/// How the window came forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Forwarded {
    /// Input reached it already.
    Already,
    /// It became the foreground window at this attempt, after a release of
    /// Alt from the second attempt on.
    Foreground(u32),
    /// Windows kept another window in front.
    Refused,
}

/// Brings the window forward, for a press or for keys: both through the
/// foreground. Raising a window above the others without activating it
/// (`SetWindowPos` with `HWND_TOP` and `SWP_NOACTIVATE`) did not uncover the
/// point within 30 ms in any of six presses on the CI runner, where Windows
/// Terminal was in front, so a press takes the foreground as keys do.
/// `SetForegroundWindow` is refused unless this process may
/// take it (Microsoft's documented conditions: it received the last input
/// event, the foreground process did not call `LockSetForegroundWindow`,
/// no menu is open, the foreground lock timeout passed). As AutoHotkey's
/// `WinActivate` does, its answer is not trusted but the foreground read
/// again after a short wait, and from the second attempt on a release of
/// Alt goes first: "the system automatically enables calls to
/// SetForegroundWindow if the user presses the ALT key"
/// (`LockSetForegroundWindow`'s documentation); AutoHotkey found the
/// release alone as effective with fewer side effects. `AttachThreadInput`,
/// AutoHotkey's other means, is not used: it can block on a hung program.
/// On the CI runner the first attempt was refused and the second, after the
/// release of Alt, granted, in each of nine cases.
fn forward(desk: &mut impl Forward) -> Forwarded {
    if desk.reaches() {
        return Forwarded::Already;
    }
    for attempt in 1..=FOREGROUND_TRIES {
        if attempt > 1 {
            desk.alt_up();
        }
        desk.set_foreground();
        let settled = (0..FORWARD_CHECKS).any(|_| {
            desk.pause(FORWARD_STEP);
            desk.reaches()
        });
        if settled {
            return Forwarded::Foreground(attempt);
        }
    }
    Forwarded::Refused
}

/// How long input for a window is dropped without asking again after
/// Windows refused to bring it forward: asking again for every press, key
/// and text would send the window in front a release of Alt each time and
/// hold the desktop thread.
const REFUSAL_PAUSE: Duration = Duration::from_secs(1);

/// A window's refusals: when it may be asked for again, and whether the run
/// of refusals was logged.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Refusal {
    until: Option<Instant>,
    warned: bool,
}

/// [`forward`], unless Windows refused it less than [`REFUSAL_PAUSE`] ago
/// and the window is not in front by now. Also returns whether to log the
/// refusal: once per run of refusals.
fn forward_unless_refused(
    refusal: &mut Refusal,
    desk: &mut impl Forward,
    now: Instant,
) -> (Forwarded, bool) {
    if refusal.until.is_some_and(|until| now < until) {
        if desk.reaches() {
            *refusal = Refusal::default();
            return (Forwarded::Already, false);
        }
        return (Forwarded::Refused, false);
    }
    let outcome = forward(desk);
    if outcome == Forwarded::Refused {
        refusal.until = Some(now + REFUSAL_PAUSE);
        let warn = !refusal.warned;
        refusal.warned = true;
        return (outcome, warn);
    }
    *refusal = Refusal::default();
    (outcome, false)
}

/// The desktop as [`forward`] sees it, for window `window` of the unit and
/// a press at `point`, if any. Keeps what was asked and what Windows
/// answered, for the log.
struct Desk<'a> {
    host: &'a Host,
    window: Window,
    point: Option<(i32, i32)>,
    asked: Vec<(&'static str, bool)>,
}

impl Forward for Desk<'_> {
    fn reaches(&mut self) -> bool {
        match self.point {
            Some((x, y)) => desktop::window_at(x, y).is_some_and(|w| self.host.belongs(w)),
            None => desktop::foreground().is_some_and(|w| self.host.belongs(w)),
        }
    }

    fn set_foreground(&mut self) -> bool {
        let granted = desktop::bring_to_front(self.window);
        self.asked.push(("set_foreground", granted));
        granted
    }

    fn alt_up(&mut self) {
        // Not while Alt is down, held by the person or for a viewer: the
        // release would let go of it for them.
        if input::is_down(VK_ALT) {
            self.asked.push(("alt_up skipped, Alt held", false));
            return;
        }
        let sent = input::send(&[Input::Virtual {
            key: VK_ALT,
            down: false,
        }])
        .is_ok();
        self.asked.push(("alt_up", sent));
    }

    fn pause(&mut self, how_long: Duration) {
        std::thread::sleep(how_long);
    }
}

/// `window` for the log: its class, title and process.
fn describe(window: Option<Window>) -> String {
    let Some(facts) = window.and_then(desktop::facts) else {
        return "none".to_owned();
    };
    let name = devlanes_sys_windows::proc::process(facts.pid)
        .ok()
        .flatten()
        .map(|process| process.name)
        .unwrap_or_default();
    format!(
        "{name} ({}), class {:?}, title {:?}",
        facts.pid, facts.class, facts.title
    )
}

/// Pictures every capture of this process delivered, before the host core
/// paces them, for the frame rate example (`captured_pictures`).
pub(crate) static CAPTURED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The input after a press waits ([`PRESS_SETTLE`] at most) for a sign the
/// pressed window drew after it. All input waits, whichever of the unit's
/// windows it is for, since the press may have moved the focus.
///
/// Order needs no wait: a thread's mouse and keyboard input come in one
/// queue in the order they were sent, so an app that handles the press
/// when it reads it sees it before the keys. The wait is for apps that move
/// the focus, or become ready, only after drawing in response to the click
/// (egui, the fixture with `--focus-delay`).
///
/// Windows gives no answer that the app has read the press. A reply to a
/// sent message (`SendMessageTimeoutW`) would not do: sent messages are
/// handled before queued input, so the reply can come before the press is
/// read. Nor does `GetQueueStatus`, which reads only the caller's own
/// queue. The sign taken is a captured picture composed at least one
/// display refresh after the press: its content was presented after the
/// press, so a picture drawn before it, still pending or delivered late,
/// does not end the wait. It does not prove the app drew it in answer to
/// the press: an animation or a blinking caret can present one too, and
/// then a slow app can still lose keys sent within 150 ms of the click.
/// Without a capture there is no sign, and the wait is the whole
/// [`PRESS_SETTLE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Hold {
    /// The pressed window.
    window: Window,
    /// The earliest composition time, on the capture's clock, of a picture
    /// that ends the wait: the press plus one display refresh.
    after: Duration,
    until: Instant,
}

/// The refresh period taken when a monitor's rate cannot be read: that of
/// a 20 Hz display, longer than any monitor's, so a picture still has to
/// come well after the press; the cost is a hold that more often lasts the
/// whole [`PRESS_SETTLE`].
const FALLBACK_REFRESH: Duration = Duration::from_millis(50);

/// The refresh period of a monitor of `rate` hertz, or [`FALLBACK_REFRESH`].
fn refresh_period(rate: Option<u32>) -> Duration {
    rate.filter(|rate| *rate > 1)
        .map_or(FALLBACK_REFRESH, |rate| {
            Duration::from_secs_f64(1.0 / f64::from(rate))
        })
}

impl Hold {
    /// A hold for a press on `window` at `now`, sent at `pressed` on the
    /// capture's clock, with `refresh` the display's refresh period.
    fn new(window: Window, pressed: Duration, refresh: Duration, now: Instant) -> Self {
        Self {
            window,
            after: pressed + refresh,
            until: now + PRESS_SETTLE,
        }
    }

    /// Whether the input may go at `now`, with `composed` the time of the
    /// newest picture the pressed window's capture delivered, `None` when
    /// none runs or none came.
    fn over(&self, now: Instant, composed: Option<Duration>) -> bool {
        now >= self.until || composed.is_some_and(|composed| composed >= self.after)
    }
}

/// The host core's commands that wait, in order, behind a press's
/// [`Hold`]. State changes (watching, the unit's identity, freeze and
/// thaw) never wait.
#[derive(Debug, Default)]
struct Deferral {
    hold: Option<Hold>,
    queue: VecDeque<Command>,
}

impl Deferral {
    /// `command`, when it goes out now; otherwise it waits. A freeze drops
    /// the presses, keys and text that wait, which would reach the app only
    /// after it froze; releases still go, so nothing stays held.
    fn take(&mut self, command: Command) -> Option<Command> {
        match command {
            Command::Watch { .. } | Command::UnitIdentity { .. } | Command::Thawed => Some(command),
            Command::Frozen => {
                self.queue.retain(goes_after_a_freeze);
                Some(command)
            }
            _ if self.hold.is_some() || !self.queue.is_empty() => {
                self.queue.push_back(command);
                None
            }
            _ => Some(command),
        }
    }

    /// Makes what follows wait for `hold`.
    fn hold(&mut self, hold: Hold) {
        self.hold = Some(hold);
    }

    /// Whether input waits for a press.
    fn holding(&self) -> bool {
        self.hold.is_some()
    }

    /// When the hold ends at the latest.
    fn deadline(&self) -> Option<Instant> {
        self.hold.map(|hold| hold.until)
    }

    /// Ends the hold once it is over at `now`, `composed` telling when a
    /// window's newest captured picture was composed (`None` without a
    /// capture); then the next waiting command, while no hold is set. A
    /// press among them sets one again ([`Deferral::hold`]), which stops
    /// the rest.
    fn next(
        &mut self,
        now: Instant,
        composed: impl Fn(Window) -> Option<Duration>,
    ) -> Option<Command> {
        if let Some(hold) = self.hold
            && hold.over(now, composed(hold.window))
        {
            self.hold = None;
        }
        if self.hold.is_some() {
            return None;
        }
        self.queue.pop_front()
    }
}

/// Whether a waiting command still goes once the lane froze: releases and
/// what is no input, but no press, key, text or scroll.
fn goes_after_a_freeze(command: &Command) -> bool {
    match command {
        Command::Pointer(pointer) => pointer.buttons.is_empty(),
        Command::Key(key) => !key.down,
        Command::Text { .. } | Command::Wheel(_) => false,
        _ => true,
    }
}

/// The least time between two reads of the unit's processes for a window
/// of a process not known yet.
const MEMBERS_AGAIN: Duration = Duration::from_millis(250);

/// The least time between two pictures of a window: the host core streams
/// at most about 60 frames a second, so pictures beyond that would be read
/// back from the GPU and copied only to be dropped. Whether a viewer wants
/// the next picture at all is the host core's pacer's to know, so every
/// picture at this pace is read.
const CAPTURE_INTERVAL: Duration = Duration::from_micros(16_000);

/// How often the cursor is read while someone watches.
const CURSOR_POLL: Duration = Duration::from_millis(50);

/// The longest the thread sleeps with nothing due.
const IDLE: Duration = Duration::from_millis(500);

/// Pixels of a precise scroll that make one line of a wheel notch, as the
/// Linux host counts them.
const LINE_PIXELS: f32 = 15.0;

/// One notch of a wheel, in `SendInput`'s units.
const NOTCH: f32 = 120.0;

/// The virtual key of Alt, whose release lets this process take the
/// foreground ([`forward`]).
const VK_ALT: u16 = 0x12;

/// What the desktop thread shares with the clipboard thread.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// The unit's processes as last read.
    members: Mutex<HashSet<u32>>,
    /// The lane is frozen.
    frozen: AtomicBool,
    /// Input waits for a pressed window to draw, so a picture wakes the
    /// desktop thread.
    holding: AtomicBool,
}

impl Shared {
    /// Whether `pid` is one of the unit's processes.
    pub(crate) fn owns(&self, pid: u32) -> bool {
        lock(&self.members).contains(&pid)
    }

    /// Whether the lane is frozen.
    pub(crate) fn frozen(&self) -> bool {
        self.frozen.load(Ordering::SeqCst)
    }

    /// The lane froze, said by the thread that queues the command, ahead of
    /// the desktop thread reading it.
    pub(crate) fn freeze(&self) {
        self.frozen.store(true, Ordering::SeqCst);
    }
}

/// Locks `mutex`, also after a panic on another thread.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One of the unit's windows that viewers know.
struct Tracked {
    window: Window,
    pid: u32,
    stream: Arc<Mutex<Stream>>,
    capture: Option<WindowCapture>,
    watched: bool,
    /// Whether its process runs at a higher integrity level, read on the
    /// first input.
    elevated: Option<bool>,
    /// When Windows last refused to bring it forward.
    refusal: Refusal,
}

/// Starts the desktop thread and returns its waker once its hooks are in,
/// with the state it shares, which the sender of [`Command::Frozen`] sets
/// at once so text being typed stops before the thread reads the command.
pub(crate) fn start(
    sink: EventSink,
    device: Arc<CaptureDevice>,
    commands: mpsc::Receiver<Command>,
    done: mpsc::Sender<()>,
) -> io::Result<(Waker, Arc<Shared>, std::thread::JoinHandle<()>)> {
    let (ready, up) = mpsc::channel();
    let shared = Arc::new(Shared::default());
    let thread_shared = shared.clone();
    let thread = std::thread::Builder::new()
        .name("devlanes-gui-desktop".into())
        .spawn(move || {
            run(sink, device, commands, thread_shared, ready);
            let _ = done.send(());
        })?;
    let waker = up
        .recv()
        .map_err(|_| io::Error::other("the desktop thread ended early"))??;
    Ok((waker, shared, thread))
}

/// The thread's body.
fn run(
    sink: EventSink,
    device: Arc<CaptureDevice>,
    commands: mpsc::Receiver<Command>,
    shared: Arc<Shared>,
    ready: mpsc::Sender<io::Result<Waker>>,
) {
    if !desktop::per_monitor_dpi() {
        tracing::warn!(
            "this thread is not per-monitor DPI aware; windows on scaled monitors may be off"
        );
    }
    let pump = Pump::new();
    let hooks = match WindowEvents::install() {
        Ok(hooks) => hooks,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let clipboard = match clip::start(sink.clone(), shared.clone()) {
        Ok(clipboard) => clipboard,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(pump.waker()));
    let mut host = Host::new(sink, device, shared, clipboard, pump.waker());
    loop {
        let now = Instant::now();
        pump.wait(host.deadline(now).saturating_duration_since(now));
        for event in hooks.take() {
            host.window_event(event);
        }
        loop {
            match commands.try_recv() {
                Ok(command) => host.command(command),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    host.stop();
                    return;
                }
            }
        }
        host.tick(Instant::now());
    }
}

/// The desktop thread's state.
struct Host {
    sink: EventSink,
    device: Arc<CaptureDevice>,
    shared: Arc<Shared>,
    clipboard: clip::Handle,
    /// Wakes this thread, from a capture callback while input waits.
    waker: Waker,
    unit: Unit,
    windows: Vec<Tracked>,
    next_id: u32,
    frozen: bool,
    /// The buttons this host holds down.
    buttons: Buttons,
    /// The frame of the window the held buttons went down on, for a drag.
    pressed_at: Option<Rect>,
    /// The keys this host holds down for viewers, modifiers included, with
    /// the scan code each went down as (its layout's key for its character).
    keys: Vec<(KeyCode, keys::Scan)>,
    repeater: Repeater,
    cursor: Option<Cursor>,
    next_scan: Instant,
    next_cursor: Instant,
    members_read: Instant,
    /// This process's integrity level.
    integrity: u32,
    /// Problems already logged, so each is logged once per window.
    warned: HashSet<(isize, &'static str)>,
    /// The wait of input after a press.
    deferral: Deferral,
}

impl Host {
    /// The state before the unit's identity is known.
    fn new(
        sink: EventSink,
        device: Arc<CaptureDevice>,
        shared: Arc<Shared>,
        clipboard: clip::Handle,
        waker: Waker,
    ) -> Self {
        let (delay, interval) = input::repeat_settings()
            .unwrap_or((Duration::from_millis(500), Duration::from_millis(33)));
        let now = Instant::now();
        Self {
            sink,
            device,
            shared,
            clipboard,
            waker,
            unit: Unit::unknown(),
            windows: Vec::new(),
            next_id: 1,
            frozen: false,
            buttons: Buttons::NONE,
            pressed_at: None,
            keys: Vec::new(),
            repeater: Repeater::new(delay, interval),
            cursor: None,
            next_scan: now,
            next_cursor: now,
            members_read: now,
            integrity: token::current_facts()
                .map(|facts| facts.integrity)
                .unwrap_or(token::MEDIUM_INTEGRITY),
            warned: HashSet::new(),
            deferral: Deferral::default(),
        }
    }

    /// Reports `events`.
    fn emit(&self, events: Vec<Event>) {
        for event in events {
            let _ = self.sink.send(event);
        }
    }

    /// Runs `change` on window `index`'s stream and reports what it made
    /// while the stream is still locked, so it stays in order with the
    /// capture's reports.
    fn with_stream(&self, index: usize, change: impl FnOnce(&mut Stream, &mut Vec<Event>)) {
        let mut stream = lock(&self.windows[index].stream);
        let mut out = Vec::new();
        change(&mut stream, &mut out);
        for event in out {
            let _ = self.sink.send(event);
        }
    }

    /// The tracked window with handle `window`.
    fn index(&self, window: Window) -> Option<usize> {
        self.windows.iter().position(|w| w.window == window)
    }

    /// The tracked window viewers call `id`.
    fn index_of(&self, id: WindowId) -> Option<usize> {
        self.windows
            .iter()
            .position(|w| lock(&w.stream).info().id == id)
    }

    /// Whether tracked window `index` is still what it was: its handle names
    /// a window of the same process, and that process is still the unit's.
    /// Checked right before the host changes a window, since Windows may
    /// give a destroyed window's handle to a new window of another program
    /// before the next rescan notices.
    fn current(&self, index: usize) -> bool {
        let tracked = &self.windows[index];
        desktop::pid_of(tracked.window) == Some(tracked.pid) && self.shared.owns(tracked.pid)
    }

    /// Whether `window` belongs to one of the unit's processes.
    fn belongs(&self, window: Window) -> bool {
        desktop::root(window)
            .and_then(desktop::pid_of)
            .is_some_and(|pid| self.shared.owns(pid))
    }

    /// When `window`'s newest captured picture was composed, while a
    /// capture runs.
    fn composed(&self, window: Window) -> Option<Duration> {
        let tracked = &self.windows[self.index(window)?];
        tracked.capture.as_ref()?;
        lock(&tracked.stream).composed()
    }

    /// When the loop has something to do next.
    fn deadline(&self, now: Instant) -> Instant {
        let mut next = (now + IDLE).min(self.next_scan);
        for tracked in &self.windows {
            if let Some(at) = lock(&tracked.stream).deadline() {
                next = next.min(at);
            }
        }
        // No repeats while input waits for a press.
        if let Some(at) = self
            .repeater
            .deadline()
            .filter(|_| !self.deferral.holding())
        {
            next = next.min(at);
        }
        if let Some(at) = self.deferral.deadline() {
            next = next.min(at);
        }
        if self.windows.iter().any(|w| w.watched) {
            next = next.min(self.next_cursor);
        }
        next
    }

    /// Does what is due at `now`.
    fn tick(&mut self, now: Instant) {
        // What waited for a press goes out, until another press makes the
        // rest wait again.
        loop {
            let composed = self
                .deferral
                .hold
                .and_then(|hold| self.composed(hold.window));
            let next = self.deferral.next(now, |_| composed);
            let Some(command) = next else {
                break;
            };
            self.dispatch(command);
        }
        self.shared
            .holding
            .store(self.deferral.holding(), Ordering::SeqCst);
        if now >= self.next_scan {
            self.rescan();
            self.renew_device();
            self.next_scan = now + RESCAN;
        }
        for index in 0..self.windows.len() {
            self.with_stream(index, |stream, out| stream.expire(now, out));
        }
        // A capture started for one frame request ends once answered.
        for tracked in &mut self.windows {
            if !tracked.watched
                && tracked.capture.is_some()
                && !lock(&tracked.stream).wants_picture()
            {
                tracked.capture = None;
            }
        }
        // No repeat while input waits for a press: it would reach the app
        // ahead of the commands that wait.
        if !self.deferral.holding()
            && let Some(code) = self.repeater.due(now)
        {
            self.repeat(code);
        }
        if self.windows.iter().any(|w| w.watched) && now >= self.next_cursor {
            self.next_cursor = now + CURSOR_POLL;
            self.poll_cursor();
        }
    }

    /// Replaces a lost GPU device (a driver update or reset) and starts the
    /// captures that ran on it again on the new one.
    fn renew_device(&mut self) {
        if !self.device.lost() {
            return;
        }
        let device = match CaptureDevice::new() {
            Ok(device) => Arc::new(device),
            Err(error) => {
                tracing::warn!(%error, "the GPU device was lost and no new one starts");
                return;
            }
        };
        tracing::info!("the GPU device was lost; capturing again on a new one");
        self.device = device;
        for index in 0..self.windows.len() {
            if self.windows[index].capture.take().is_some() {
                self.capture(index);
            }
        }
    }

    /// Reads the unit's processes again.
    fn read_members(&mut self) {
        let members = self.unit.members();
        *lock(&self.shared.members) = members;
        self.members_read = Instant::now();
    }

    /// Reads the unit's processes and windows again: windows the hook did
    /// not report are added, gone ones removed, titles brought up to date.
    fn rescan(&mut self) {
        self.read_members();
        let mut index = 0;
        while index < self.windows.len() {
            let window = self.windows[index].window;
            match desktop::facts(window) {
                Some(facts)
                    if facts.pid == self.windows[index].pid && facts.visible && !facts.cloaked =>
                {
                    self.refresh(index);
                    index += 1;
                }
                _ => self.untrack(index),
            }
        }
        let windows: Vec<(Window, u32)> = desktop::top_level_windows()
            .into_iter()
            .filter(|(_, pid)| self.shared.owns(*pid))
            .collect();
        // Owners first, so a dialog finds the window it belongs to.
        for owned in [false, true] {
            for (window, _) in windows.iter().rev() {
                let has_owner = desktop::facts(*window).is_some_and(|f| f.owner.is_some());
                if has_owner == owned {
                    self.consider(*window, false);
                }
            }
        }
    }

    /// Starts tracking `window` when it is one of the unit's windows that
    /// viewers get. With `shown`, the window just appeared, possibly from a
    /// process started since the unit's processes were last read, which
    /// are read again then (other programs' title changes do not).
    fn consider(&mut self, window: Window, shown: bool) {
        if self.index(window).is_some() || desktop::root(window) != Some(window) {
            return;
        }
        let Some(facts) = desktop::facts(window) else {
            return;
        };
        if !self.shared.owns(facts.pid) {
            if !shown || !facts.visible || self.members_read.elapsed() < MEMBERS_AGAIN {
                return;
            }
            // A process that started since the last read.
            self.read_members();
            if !self.shared.owns(facts.pid) {
                return;
            }
        }
        // A minimized window has the size of its taskbar button; it is
        // taken up when restored.
        if facts.minimized {
            return;
        }
        let Ok(bounds) = desktop::frame_bounds(window) else {
            return;
        };
        let shape = Shape {
            class: &facts.class,
            style: facts.style,
            ex_style: facts.ex_style,
            owned: facts.owner.is_some(),
            shown: facts.visible && !facts.cloaked,
            size: (bounds.width(), bounds.height()),
        };
        let Verdict::Window(kind) = filter::classify(&shape) else {
            return;
        };
        let id = WindowId(self.next_id);
        self.next_id += 1;
        let info = self.describe(id, &facts, bounds, kind);
        tracing::info!(window = id.0, title = %info.title, ?kind, width = bounds.width(), height = bounds.height(), "found a window of the unit");
        self.emit(vec![Event::WindowAdded(info.clone())]);
        self.windows.push(Tracked {
            window,
            pid: facts.pid,
            stream: Arc::new(Mutex::new(Stream::new(info, Instant::now()))),
            capture: None,
            watched: false,
            elevated: None,
            refusal: Refusal::default(),
        });
    }

    /// What viewers are told of a window. The picture is the whole visible
    /// window as its app shows it, a title bar Windows draws for it
    /// included, so every window counts as drawing its own frame: a
    /// viewer's outer close button closes only the viewer's window. Viewers
    /// keep their OS's frame around the picture all the same, since this
    /// host reports no moves.
    fn describe(
        &self,
        id: WindowId,
        facts: &WindowFacts,
        bounds: Rect,
        kind: WindowKind,
    ) -> WindowInfo {
        let parent = facts
            .owner
            .and_then(desktop::root)
            .and_then(|owner| self.index(owner))
            .map(|index| {
                let parent = &self.windows[index];
                let origin = desktop::frame_bounds(parent.window).unwrap_or_default();
                (
                    lock(&parent.stream).info().id,
                    Point::new(bounds.left - origin.left, bounds.top - origin.top),
                )
            });
        WindowInfo {
            id,
            title: facts.title.clone(),
            app_id: String::new(),
            size: Size::new(bounds.width(), bounds.height()),
            min_size: None,
            max_size: None,
            draws_own_frame: true,
            reports_moves: false,
            parent: parent.map(|(id, _)| id),
            offset: parent.map(|(_, offset)| offset).unwrap_or_default(),
            lock: LockState::Unlocked,
            kind,
        }
    }

    /// Brings what viewers know of window `index` up to date, except its
    /// size, which the stream follows.
    fn refresh(&mut self, index: usize) {
        let window = self.windows[index].window;
        let (Some(facts), Ok(bounds)) = (desktop::facts(window), desktop::frame_bounds(window))
        else {
            return;
        };
        let (id, kind) = {
            let stream = lock(&self.windows[index].stream);
            (stream.info().id, stream.info().kind)
        };
        let info = self.describe(id, &facts, bounds, kind);
        self.with_stream(index, |stream, out| stream.describe(info, out));
    }

    /// Stops tracking window `index`: its capture ends and viewers hear it went.
    fn untrack(&mut self, index: usize) {
        let tracked = self.windows.remove(index);
        drop(tracked.capture);
        let mut stream = lock(&tracked.stream);
        let mut out = Vec::new();
        stream.close(&mut out);
        for event in out {
            let _ = self.sink.send(event);
        }
    }

    /// Handles what the window event hook reported.
    fn window_event(&mut self, event: WindowEvent) {
        let tracked = self.index(event.window);
        match (event.kind, tracked) {
            (WindowEventKind::Destroyed, Some(index)) => self.untrack(index),
            (WindowEventKind::Hidden | WindowEventKind::Cloaked, Some(index)) => {
                let shown = desktop::facts(event.window).is_some_and(|f| f.visible && !f.cloaked);
                if !shown {
                    self.untrack(index);
                }
            }
            (WindowEventKind::Moved | WindowEventKind::Restored, Some(index)) => {
                self.moved(index);
            }
            (WindowEventKind::TitleChanged, Some(index)) => self.refresh(index),
            (WindowEventKind::Shown, None) => self.consider(event.window, true),
            (
                WindowEventKind::Created
                | WindowEventKind::Uncloaked
                | WindowEventKind::Restored
                | WindowEventKind::TitleChanged,
                None,
            ) => self.consider(event.window, false),
            _ => {}
        }
    }

    /// Window `index` moved or changed size: its size, and the offsets of
    /// it and its dialogs.
    fn moved(&mut self, index: usize) {
        let window = self.windows[index].window;
        let minimized = desktop::facts(window).is_none_or(|f| f.minimized);
        if !minimized && let Ok(bounds) = desktop::frame_bounds(window) {
            let size = Size::new(bounds.width(), bounds.height());
            self.with_stream(index, |stream, out| stream.bounds(size, out));
        }
        let id = lock(&self.windows[index].stream).info().id;
        self.refresh(index);
        for other in 0..self.windows.len() {
            if lock(&self.windows[other].stream).info().parent == Some(id) {
                self.refresh(other);
            }
        }
    }

    /// Takes one command of the host core: state changes at once, the rest
    /// in order behind a settling press.
    fn command(&mut self, command: Command) {
        if let Some(command) = self.deferral.take(command) {
            self.dispatch(command);
        }
    }

    /// Applies one command of the host core.
    fn dispatch(&mut self, command: Command) {
        match command {
            Command::Watch { window, watched } => self.watch(window, watched),
            Command::Pointer(pointer) => self.pointer(pointer),
            Command::Wheel(wheel) => self.wheel(wheel),
            Command::Key(key) => self.key(key),
            Command::Text { window, text } => self.text(window, &text),
            Command::Resize { window, size, id } => self.resize(window, size, id),
            Command::Close { window } => {
                if let Some(index) = self.index_of(window)
                    && self.current(index)
                {
                    desktop::close(self.windows[index].window);
                }
            }
            Command::Clipboard { text } => self.clipboard.send(clip::Order::Set(text)),
            Command::RequestFrame { window, request } => self.request_frame(window, request),
            Command::UnitIdentity {
                pid,
                start_time,
                job,
            } => {
                self.unit = Unit::new(pid, start_time, job.as_deref());
                tracing::info!(
                    pid,
                    by_job = self.unit.by_job(),
                    "following the unit's windows"
                );
                self.rescan();
            }
            Command::Frozen => {
                self.frozen = true;
                self.shared.frozen.store(true, Ordering::SeqCst);
                self.repeater.stop();
            }
            Command::Thawed => {
                self.frozen = false;
                self.shared.frozen.store(false, Ordering::SeqCst);
                self.clipboard.send(clip::Order::Thawed);
            }
            // The pointer leaving a viewer's window, focus changes and the
            // unit's exit need nothing here: the foreground follows input,
            // and the windows go by themselves.
            _ => {}
        }
    }

    /// A window got its first viewer or lost its last.
    fn watch(&mut self, window: WindowId, watched: bool) {
        let Some(index) = self.index_of(window) else {
            return;
        };
        self.windows[index].watched = watched;
        if watched {
            self.capture(index);
        } else if !lock(&self.windows[index].stream).wants_picture() {
            self.windows[index].capture = None;
        }
    }

    /// Starts capturing window `index` unless it already is.
    fn capture(&mut self, index: usize) {
        if self.windows[index].capture.is_some() {
            return;
        }
        let window = self.windows[index].window;
        let stream = self.windows[index].stream.clone();
        let sink = self.sink.clone();
        let shared = self.shared.clone();
        let waker = self.waker;
        let started =
            WindowCapture::start(&self.device, window.raw(), CAPTURE_INTERVAL, move |image| {
                let Ok(frame) = Frame::packed(image.width, image.height, image.pixels) else {
                    return;
                };
                let frame = frame.with_timestamp(image.time);
                let bounds = desktop::frame_bounds(window)
                    .map(|rect| Size::new(rect.width(), rect.height()))
                    .unwrap_or_default();
                let mut stream = lock(&stream);
                let mut out = Vec::new();
                match stream.picture(frame, bounds, Instant::now(), &mut out) {
                    Picture::Taken => {}
                    Picture::Dropped => tracing::debug!(
                        width = image.width,
                        height = image.height,
                        ?bounds,
                        "dropped a picture of another size than the window"
                    ),
                    Picture::Adopted => tracing::warn!(
                        width = image.width,
                        height = image.height,
                        ?bounds,
                        "a window's pictures keep another size than its frame; taking theirs"
                    ),
                    Picture::TooFarOff => tracing::warn!(
                        width = image.width,
                        height = image.height,
                        ?bounds,
                        "a window's pictures keep a size far from its frame's; dropping them"
                    ),
                }
                for event in out {
                    let _ = sink.send(event);
                }
                drop(stream);
                CAPTURED.fetch_add(1, Ordering::Relaxed);
                // The pressed window may have drawn: the held input can go.
                if shared.holding.load(Ordering::SeqCst) {
                    waker.wake();
                }
            });
        match started {
            Ok(capture) => {
                let options = capture.options();
                if !options.border_off && self.warned.insert((0, "border")) {
                    tracing::warn!("this Windows draws a yellow border around captured windows");
                }
                if !options.secondary_windows && self.warned.insert((0, "secondary")) {
                    tracing::warn!("this Windows leaves menus out of captured windows");
                }
                self.windows[index].capture = Some(capture);
            }
            Err(error) => {
                if self.warned.insert((window.raw(), "capture")) {
                    tracing::warn!(%error, "cannot capture a window of the unit");
                }
            }
        }
    }

    /// A viewer asked for a picture of `window`.
    fn request_frame(&mut self, window: WindowId, request: u64) {
        let Some(index) = self.index_of(window) else {
            return;
        };
        let now = Instant::now();
        self.with_stream(index, |stream, _| stream.request(request, now));
        self.capture(index);
    }

    /// A viewer asked for `size`.
    fn resize(&mut self, window: WindowId, size: Size, id: u64) {
        let Some(index) = self.index_of(window) else {
            return;
        };
        let handle = self.windows[index].window;
        let facts = desktop::facts(handle);
        if !self.current(index) || facts.as_ref().is_none_or(|f| f.minimized) {
            self.with_stream(index, |stream, out| stream.refuse_resize(id, out));
            return;
        }
        let mut apply = None;
        let now = Instant::now();
        self.with_stream(index, |stream, out| {
            apply = stream
                .resize(id, size, now, out)
                .then(|| stream.frame_for(size));
        });
        let Some(size) = apply else {
            return;
        };
        if facts.is_some_and(|f| f.maximized) {
            desktop::restore(handle);
        }
        // Windows sizes a window with its invisible borders; viewers see
        // and ask for the visible frame.
        let (Ok(outer), Ok(visible)) =
            (desktop::window_rect(handle), desktop::frame_bounds(handle))
        else {
            return;
        };
        let width = size.width + outer.width().saturating_sub(visible.width());
        let height = size.height + outer.height().saturating_sub(visible.height());
        if let Err(error) = desktop::resize(handle, width, height) {
            tracing::debug!(%error, "cannot resize a window of the unit");
        }
    }

    /// Whether window `index` runs at a higher integrity level than the
    /// host, so Windows drops the input the host sends it. Logged once.
    fn elevated(&mut self, index: usize) -> bool {
        let tracked = &mut self.windows[index];
        let integrity = self.integrity;
        let elevated =
            *tracked
                .elevated
                .get_or_insert_with(|| match token::process_integrity(tracked.pid) {
                    Ok(Some(level)) => level > integrity,
                    Err(error) => error.kind() == io::ErrorKind::PermissionDenied,
                    Ok(None) => false,
                });
        if elevated && self.warned.insert((tracked.window.raw(), "elevated")) {
            tracing::warn!(
                pid = tracked.pid,
                "a window of the unit runs elevated; Windows drops input to it from this host"
            );
        }
        elevated
    }

    /// Makes window `index` the one input reaches: on top at `point` for
    /// the pointer, or the foreground window for keys ([`forward`]).
    /// Returns whether it is; when Windows refuses, the input is dropped,
    /// and for [`REFUSAL_PAUSE`] input for the window is dropped without
    /// asking again.
    fn bring_forward(&mut self, index: usize, point: Option<(i32, i32)>) -> bool {
        if !self.current(index) {
            return false;
        }
        let window = self.windows[index].window;
        let before = (
            point.and_then(|(x, y)| desktop::window_at(x, y)),
            desktop::foreground(),
        );
        let mut refusal = self.windows[index].refusal;
        let mut desk = Desk {
            host: self,
            window,
            point,
            asked: Vec::new(),
        };
        let (outcome, warn) = forward_unless_refused(&mut refusal, &mut desk, Instant::now());
        let asked = desk.asked;
        self.windows[index].refusal = refusal;
        if outcome == Forwarded::Already {
            return true;
        }
        if asked.is_empty() {
            // Dropped within the pause after a refusal, which was logged.
            return false;
        }
        let after = (
            point.and_then(|(x, y)| desktop::window_at(x, y)),
            desktop::foreground(),
        );
        tracing::debug!(
            window = window.raw(),
            ?outcome,
            ?asked,
            on_top_before = %describe(before.0),
            in_front_before = %describe(before.1),
            on_top_after = %describe(after.0),
            in_front_after = %describe(after.1),
            "brought the unit's window forward"
        );
        if outcome != Forwarded::Refused {
            return true;
        }
        if warn {
            tracing::warn!(
                window = window.raw(),
                ?asked,
                in_front = %describe(after.1),
                on_top = %describe(after.0),
                "Windows keeps another window in front of the unit's; input for it is dropped until it comes forward"
            );
        }
        false
    }

    /// Moves the shared pointer and presses or releases buttons.
    fn pointer(&mut self, pointer: Pointer) {
        let before = self.buttons;
        let pressed = pointer.buttons.pressed_since(before);
        let released = before.pressed_since(pointer.buttons);
        let mut inputs = Vec::new();
        let target = self.index_of(pointer.window).and_then(|index| {
            let bounds = desktop::frame_bounds(self.windows[index].window).ok()?;
            Some((index, bounds))
        });
        if let Some((index, bounds)) = target {
            let aim = Aim {
                bounds,
                pressed_at: self.pressed_at,
                position: pointer.position,
                held: before,
                pressing: !pressed.is_empty(),
            };
            let ours_at = |x, y| desktop::window_at(x, y).is_some_and(|w| self.belongs(w));
            let Some((x, y)) = place(aim, ours_at, desktop::on_monitor) else {
                // Nowhere to put the pointer; what was let go of still is,
                // where the pointer is.
                inputs.extend(buttons(released, false));
                self.buttons = Buttons(before.0 & !released.0);
                self.send_pointer(&inputs);
                return;
            };
            inputs.push(Input::MoveTo { x, y });
            let mut accepted = pressed;
            if !pressed.is_empty() {
                let window = self.windows[index].window;
                if !self.current(index) {
                    accepted = Buttons::NONE;
                } else if desktop::facts(window).is_some_and(|f| f.minimized) {
                    // Restored, it has its old place; the next press lands.
                    desktop::restore(window);
                    accepted = Buttons::NONE;
                } else if self.elevated(index) || !self.bring_forward(index, Some((x, y))) {
                    accepted = Buttons::NONE;
                }
            }
            if before.is_empty() && !accepted.is_empty() {
                self.pressed_at = Some(bounds);
            }
            if !accepted.is_empty() {
                let window = self.windows[index].window;
                // The pressed window's own monitor, read now: monitors
                // differ, and a display mode can change while the host runs.
                let refresh = refresh_period(desktop::refresh_rate_of(window));
                let hold = Hold::new(window, capture::clock_now(), refresh, Instant::now());
                self.deferral.hold(hold);
                self.shared.holding.store(true, Ordering::SeqCst);
            }
            inputs.extend(buttons(released, false));
            inputs.extend(buttons(accepted, true));
            self.buttons = Buttons((before.0 & !released.0) | accepted.0);
        } else {
            // The window went: what it held is still let go of, where the
            // pointer is.
            inputs.extend(buttons(released, false));
            self.buttons = Buttons(before.0 & !released.0);
        }
        self.send_pointer(&inputs);
    }

    /// Sends pointer `inputs`, and forgets where a drag started once every
    /// button is up.
    fn send_pointer(&mut self, inputs: &[Input]) {
        if self.buttons.is_empty() {
            self.pressed_at = None;
        }
        if let Err(error) = input::send(inputs) {
            tracing::debug!(%error, "Windows took no pointer input");
        }
    }

    /// Scrolls at a point of a window.
    fn wheel(&mut self, wheel: Wheel) {
        let Some(index) = self.index_of(wheel.window) else {
            return;
        };
        let Ok(bounds) = desktop::frame_bounds(self.windows[index].window) else {
            return;
        };
        let (x, y) = (
            bounds.left + wheel.position.x,
            bounds.top + wheel.position.y,
        );
        // As plain motion: nowhere another program covers, nowhere off the
        // monitors.
        if !desktop::window_at(x, y).is_some_and(|w| self.belongs(w)) || !desktop::on_monitor(x, y)
        {
            return;
        }
        let notches = |delta: f32| match wheel.unit {
            WheelUnit::Lines => delta * NOTCH,
            WheelUnit::Pixels => delta / LINE_PIXELS * NOTCH,
        };
        let mut inputs = vec![Input::MoveTo { x, y }];
        // The protocol counts down as positive, Windows away from the user.
        let vertical = -notches(wheel.delta_y).round() as i32;
        let horizontal = notches(wheel.delta_x).round() as i32;
        if vertical != 0 {
            inputs.push(Input::Wheel { delta: vertical });
        }
        if horizontal != 0 {
            inputs.push(Input::HorizontalWheel { delta: horizontal });
        }
        if let Err(error) = input::send(&inputs) {
            tracing::debug!(%error, "Windows took no wheel input");
        }
    }

    /// The modifiers Windows has down now, the person's and the viewers'.
    fn modifiers_down() -> Vec<Modifier> {
        Modifier::ALL
            .into_iter()
            .filter(|modifier| input::is_down(modifier.virtual_key()))
            .collect()
    }

    /// A physical key went down or up.
    fn key(&mut self, key: Key) {
        if !key.down {
            if let Some(at) = self.keys.iter().position(|(code, _)| *code == key.code) {
                let (_, scan) = self.keys.remove(at);
                self.repeater.release(key.code);
                // The key it went down as, whatever layout is in front now.
                let up = [Input::Scan {
                    code: scan.code,
                    extended: scan.extended,
                    down: false,
                }];
                if let Err(error) = input::send(&up) {
                    tracing::debug!(%error, "Windows took no key release");
                }
            }
            return;
        }
        if self.keys.iter().any(|(code, _)| *code == key.code) {
            return;
        }
        let Some(index) = self.index_of(key.window) else {
            return;
        };
        if self.elevated(index) || !self.bring_forward(index, None) {
            return;
        }
        // The layout of the window in front, which translates the key.
        let layout = HostLayout(desktop::foreground().and_then(input::Layout::of));
        let held: Vec<keys::Scan> = self.keys.iter().map(|(_, scan)| *scan).collect();
        let Some(scan) = keys::to_press(key.code, &layout, &held) else {
            return;
        };
        let inputs = match Modifier::of(key.code) {
            Some(_) => vec![Input::Scan {
                code: scan.code,
                extended: scan.extended,
                down: true,
            }],
            None => {
                self.repeater.press(key.code, Instant::now());
                typing::key_press(scan, &self.viewer_modifiers(), &Self::modifiers_down())
            }
        };
        self.keys.push((key.code, scan));
        if let Err(error) = input::send(&inputs) {
            tracing::debug!(%error, "Windows took no key press");
        }
    }

    /// The modifiers viewers hold through this host.
    fn viewer_modifiers(&self) -> Vec<Modifier> {
        self.keys
            .iter()
            .filter_map(|(code, _)| Modifier::of(*code))
            .collect()
    }

    /// Repeats the held key `code` as it went down, with its modifiers,
    /// while one of the unit's windows has the keyboard.
    fn repeat(&mut self, code: KeyCode) {
        let ours = desktop::foreground().is_some_and(|w| self.belongs(w));
        let held = self
            .keys
            .iter()
            .find(|(held, _)| *held == code)
            .map(|(_, scan)| *scan);
        let wanted = self.viewer_modifiers();
        let inputs = held.and_then(|scan| {
            repeat_inputs(scan, ours, self.frozen, &wanted, &Self::modifiers_down())
        });
        let Some(inputs) = inputs else {
            self.repeater.stop();
            return;
        };
        if input::send(&inputs).is_err() {
            self.repeater.stop();
        }
    }

    /// Types `text` into the window as given, a chunk at a time. Each chunk
    /// is one `SendInput` call that lifts the modifiers held at that moment
    /// and presses them again, so a modifier the person let go of meanwhile
    /// is not pressed again later; before each chunk after the first the
    /// unit's window must still be in front, or the rest is dropped, so text
    /// never goes on into a window the person switched to. Neither a viewer
    /// nor `devlanes gui type` is told: the protocol has no answer for input
    /// a host dropped.
    fn text(&mut self, window: WindowId, text: &str) {
        let Some(index) = self.index_of(window) else {
            tracing::debug!(?window, "text for a window this host does not have");
            return;
        };
        tracing::debug!(
            ?window,
            units = text.encode_utf16().count(),
            foreground = ?desktop::foreground().map(Window::raw),
            "typing"
        );
        if self.elevated(index) || !self.bring_forward(index, None) {
            return;
        }
        for (at, chunk) in typing::chunks(text, typing::CHUNK_UNITS)
            .into_iter()
            .enumerate()
        {
            let ours = desktop::foreground().is_some_and(|w| self.belongs(w));
            // The shared flag, which a freeze sets while this loop runs.
            if at > 0 && (!ours || self.shared.frozen()) {
                tracing::warn!(
                    "the unit's window left the front while text was typed; the rest of the text was dropped"
                );
                return;
            }
            if let Err(error) = input::send(&typing::text(chunk, &Self::modifiers_down())) {
                tracing::debug!(%error, "Windows took no text");
                return;
            }
        }
    }

    /// Reads the cursor and reports it when it is over one of the unit's
    /// windows and changed.
    fn poll_cursor(&mut self) {
        let Ok(cursor) = desktop::cursor() else {
            return;
        };
        let Some(index) = desktop::window_at(cursor.x, cursor.y)
            .and_then(desktop::root)
            .and_then(|w| self.index(w))
        else {
            return;
        };
        let Ok(bounds) = desktop::frame_bounds(self.windows[index].window) else {
            return;
        };
        let shape = if cursor.shown {
            shape_of(cursor.system)
        } else {
            CursorShape::Hidden
        };
        let report = Cursor {
            window: lock(&self.windows[index].stream).info().id,
            shape,
            position: Some(Point::new(cursor.x - bounds.left, cursor.y - bounds.top)),
        };
        if self.cursor.as_ref() != Some(&report) {
            self.cursor = Some(report.clone());
            self.emit(vec![Event::Cursor(report)]);
        }
    }

    /// The host is stopping: what it holds on the person's keyboard and
    /// pointer is let go of, and the captures end.
    fn stop(&mut self) {
        let mut inputs: Vec<Input> = buttons(self.buttons, false).collect();
        for (_, scan) in self.keys.drain(..).rev() {
            inputs.push(Input::Scan {
                code: scan.code,
                extended: scan.extended,
                down: false,
            });
        }
        if !inputs.is_empty() {
            let _ = input::send(&inputs);
        }
        self.buttons = Buttons::NONE;
        for tracked in &mut self.windows {
            tracked.capture = None;
        }
    }
}

impl Drop for Host {
    /// Lets go of held input when the thread ends some other way.
    fn drop(&mut self) {
        self.stop();
    }
}

/// The button events for `held`, pressed or released.
fn buttons(held: Buttons, down: bool) -> impl Iterator<Item = Input> {
    [
        (Buttons::LEFT, MouseButton::Left),
        (Buttons::RIGHT, MouseButton::Right),
        (Buttons::MIDDLE, MouseButton::Middle),
        (Buttons::BACK, MouseButton::Back),
        (Buttons::FORWARD, MouseButton::Forward),
    ]
    .into_iter()
    .filter(move |(bit, _)| held.contains(*bit))
    .map(move |(_, button)| Input::Button { button, down })
}

/// What a pointer event is aimed at.
#[derive(Debug, Clone, Copy)]
struct Aim {
    /// The window's visible frame now.
    bounds: Rect,
    /// Its frame when the buttons held now went down. Positions of a drag
    /// are placed against it: once a press on a title bar starts Windows'
    /// move loop the window follows the pointer, and placing each step
    /// against where the window is now would add every step to the last.
    pressed_at: Option<Rect>,
    /// The position in the window's picture.
    position: Point,
    /// The buttons held before this event.
    held: Buttons,
    /// A button goes down now.
    pressing: bool,
}

/// Where the pointer goes for `aim`, or `None` for nowhere: a drag (buttons
/// held) stays inside the frame it started on, since past its edge lies
/// another program; plain motion over a spot where `ours_at` says another
/// program covers the window goes nowhere, so the person's pointer is not
/// moved over that program; and a point on no monitor (`on_monitor`), such
/// as part of a window off the screen, goes nowhere, since `SendInput`
/// would put it at the nearest screen edge, on another program. A press
/// goes where it is aimed; the caller brings the window forward first.
fn place(
    aim: Aim,
    ours_at: impl FnOnce(i32, i32) -> bool,
    on_monitor: impl FnOnce(i32, i32) -> bool,
) -> Option<(i32, i32)> {
    let dragging = !aim.held.is_empty();
    let bounds = match aim.pressed_at {
        Some(pressed_at) if dragging => pressed_at,
        _ => aim.bounds,
    };
    let (mut x, mut y) = (bounds.left + aim.position.x, bounds.top + aim.position.y);
    if dragging {
        x = x.clamp(bounds.left, bounds.right - 1);
        y = y.clamp(bounds.top, bounds.bottom - 1);
    } else if !aim.pressing && !ours_at(x, y) {
        return None;
    }
    on_monitor(x, y).then_some((x, y))
}

/// The repeat of the held key `scan`, with exactly the `wanted` modifiers
/// as its first press had them while the modifiers `down` are held now, or
/// `None` when it stops: the unit's window lost the foreground (`ours`
/// false), so a repeat would type into another program, or the lane is
/// frozen.
fn repeat_inputs(
    scan: keys::Scan,
    ours: bool,
    frozen: bool,
    wanted: &[Modifier],
    down: &[Modifier],
) -> Option<Vec<Input>> {
    (ours && !frozen).then(|| typing::key_press(scan, wanted, down))
}

/// A Windows keyboard layout as the key mapping reads it.
struct HostLayout(Option<input::Layout>);

impl keys::LayoutKeys for HostLayout {
    /// The key that types `character` in the layout with no modifier.
    fn unshifted(&self, character: char) -> Option<keys::Scan> {
        let mut unit = [0_u16; 2];
        let [unit] = character.encode_utf16(&mut unit) else {
            return None;
        };
        let key = self.0?.key_for(*unit)?;
        (key.shift_state == 0).then_some(keys::Scan {
            code: key.code,
            extended: key.extended,
        })
    }
}

/// The protocol's shape for a system cursor; a cursor a program drew
/// itself goes as the arrow.
fn shape_of(cursor: Option<SystemCursor>) -> CursorShape {
    match cursor {
        Some(SystemCursor::IBeam) => CursorShape::Text,
        Some(SystemCursor::Wait) => CursorShape::Wait,
        Some(SystemCursor::AppStarting) => CursorShape::Progress,
        Some(SystemCursor::Cross) => CursorShape::Crosshair,
        Some(SystemCursor::Hand) => CursorShape::Pointer,
        Some(SystemCursor::Help) => CursorShape::Help,
        Some(SystemCursor::No) => CursorShape::NotAllowed,
        Some(SystemCursor::SizeAll) => CursorShape::Move,
        Some(SystemCursor::SizeNs) => CursorShape::NsResize,
        Some(SystemCursor::SizeWe) => CursorShape::EwResize,
        Some(SystemCursor::SizeNwse) => CursorShape::NwseResize,
        Some(SystemCursor::SizeNesw) => CursorShape::NeswResize,
        _ => CursorShape::Default,
    }
}

#[cfg(test)]
mod tests {
    use devlanes_gui_proto::keys;

    use super::*;

    /// A drag that leaves the window is held at its last pixel on each
    /// side; plain motion over a spot another program covers moves nothing,
    /// over the window's own spot it moves; a press is aimed whatever covers
    /// it, since the window is brought forward first.
    #[test]
    fn the_pointer_stays_on_the_units_window() {
        // A window at 100,50 of 200x100 on a second monitor's coordinates.
        let bounds = Rect {
            left: 100,
            top: 50,
            right: 300,
            bottom: 150,
        };
        // The same window after Windows' move loop took it 50 pixels right.
        let moved = Rect {
            left: 150,
            right: 350,
            ..bounds
        };
        let point = Point::new;
        let (left, none) = (Buttons::LEFT, Buttons::NONE);
        // (now, pressed at, position, held, pressing, covered, on a monitor, expected)
        let cases = [
            (
                bounds,
                Some(bounds),
                point(-40, 10),
                left,
                false,
                true,
                true,
                Some((100, 60)),
            ),
            (
                bounds,
                Some(bounds),
                point(250, 130),
                left,
                false,
                false,
                true,
                Some((299, 149)),
            ),
            // A title bar drag: placed against where the window was pressed.
            (
                moved,
                Some(bounds),
                point(30, 5),
                left,
                false,
                false,
                true,
                Some((130, 55)),
            ),
            (
                moved,
                None,
                point(30, 5),
                none,
                false,
                false,
                true,
                Some((180, 55)),
            ),
            (bounds, None, point(20, 20), none, false, true, true, None),
            (
                bounds,
                None,
                point(20, 20),
                none,
                false,
                false,
                true,
                Some((120, 70)),
            ),
            (
                bounds,
                None,
                point(20, 20),
                none,
                true,
                true,
                true,
                Some((120, 70)),
            ),
            // Part of the window off every monitor: nothing, press or not.
            (bounds, None, point(20, 20), none, true, false, false, None),
            (
                bounds,
                Some(bounds),
                point(20, 20),
                left,
                false,
                false,
                false,
                None,
            ),
        ];
        for (now, pressed_at, position, held, pressing, covered, monitor, expected) in cases {
            let aim = Aim {
                bounds: now,
                pressed_at,
                position,
                held,
                pressing,
            };
            let got = place(aim, |_, _| !covered, |_, _| monitor);
            assert_eq!(got, expected, "{aim:?}");
        }
    }

    /// A desktop on which input reaches the window after `reach_after`
    /// checks, counted from the step that `granted_by` names, recording the
    /// steps.
    struct FakeDesk {
        granted_by: &'static str,
        reach_after: u32,
        granted: bool,
        checks: u32,
        steps: Vec<&'static str>,
    }

    impl FakeDesk {
        fn new(granted_by: &'static str, reach_after: u32) -> Self {
            Self {
                granted_by,
                reach_after,
                granted: granted_by == "already",
                checks: 0,
                steps: Vec::new(),
            }
        }

        fn step(&mut self, name: &'static str) -> bool {
            self.steps.push(name);
            if name == self.granted_by {
                self.granted = true;
            }
            true
        }
    }

    impl Forward for FakeDesk {
        fn reaches(&mut self) -> bool {
            if !self.granted {
                return false;
            }
            self.checks += 1;
            self.checks > self.reach_after
        }
        fn set_foreground(&mut self) -> bool {
            self.step("set_foreground")
        }
        fn alt_up(&mut self) {
            self.step("alt_up");
        }
        fn pause(&mut self, _: Duration) {}
    }

    /// A window already in front needs nothing; otherwise the foreground is
    /// asked for, again after a release of Alt; a switch that shows a moment
    /// late still counts; a desktop that never lets the window forward is
    /// refused after the last attempt.
    #[test]
    fn a_window_comes_forward_by_the_least_it_needs() {
        let mut already = FakeDesk::new("already", 0);
        assert_eq!(forward(&mut already), Forwarded::Already);
        assert!(already.steps.is_empty());

        // The foreground shows on the second read.
        let mut late = FakeDesk::new("set_foreground", 1);
        assert_eq!(forward(&mut late), Forwarded::Foreground(1));
        assert_eq!(late.steps, ["set_foreground"]);

        // Windows keeps the foreground until Alt was released, as on the CI runner.
        let mut alt = FakeDesk::new("alt_up", 0);
        assert_eq!(forward(&mut alt), Forwarded::Foreground(2));
        assert_eq!(alt.steps, ["set_foreground", "alt_up", "set_foreground"]);

        let mut never = FakeDesk::new("nothing", 0);
        assert_eq!(forward(&mut never), Forwarded::Refused);
        assert_eq!(
            never
                .steps
                .iter()
                .filter(|s| **s == "set_foreground")
                .count(),
            FOREGROUND_TRIES as usize
        );
    }

    /// Commands as the deferral tests write them.
    fn said(command: &Command) -> String {
        match command {
            Command::Pointer(p) if p.buttons.is_empty() => "release".into(),
            Command::Pointer(_) => "press".into(),
            Command::Key(k) => format!("key {}", if k.down { "down" } else { "up" }),
            Command::Text { text, .. } => format!("text {text}"),
            other => format!("{other:?}"),
        }
    }

    /// Feeds `commands` to `deferral` at `now`, as the desktop thread does,
    /// and returns what went out; a press that goes out sets a hold.
    fn feed(deferral: &mut Deferral, commands: Vec<Command>, now: Instant) -> Vec<String> {
        let mut out = Vec::new();
        for command in commands {
            if let Some(command) = deferral.take(command) {
                sent(deferral, &command, (now, 0), &mut out);
            }
        }
        out
    }

    /// Records `command` as sent at `now`, with `arrived` pictures so far;
    /// a press holds what follows.
    fn sent(
        deferral: &mut Deferral,
        command: &Command,
        (now, clock): (Instant, u64),
        out: &mut Vec<String>,
    ) {
        if matches!(command, Command::Pointer(p) if !p.buttons.is_empty()) {
            let pressed = Duration::from_millis(clock);
            deferral.hold(Hold::new(Window::from_raw(1), pressed, REFRESH, now));
        }
        out.push(said(command));
    }

    /// The display's refresh period in these tests.
    const REFRESH: Duration = Duration::from_millis(10);

    /// What goes out at `now` once the pressed window's newest picture was
    /// composed at `clock` milliseconds on the capture's clock, where the
    /// commands fed went out at 0.
    fn drain(deferral: &mut Deferral, now: Instant, clock: u64) -> Vec<String> {
        let mut out = Vec::new();
        let composed = Duration::from_millis(clock);
        while let Some(command) = deferral.next(now, |_| Some(composed)) {
            sent(deferral, &command, (now, clock), &mut out);
        }
        out
    }

    fn pointer(down: bool) -> Command {
        Command::Pointer(Pointer {
            window: WindowId(1),
            position: Point::new(5, 5),
            buttons: if down { Buttons::LEFT } else { Buttons::NONE },
            screen_delta: None,
        })
    }

    fn key(down: bool) -> Command {
        Command::Key(Key {
            window: WindowId(1),
            code: keys::letter(b'a').expect("A"),
            down,
        })
    }

    /// Input behind a press waits for a picture of the pressed window
    /// composed a refresh after the press, not one presented before it, and
    /// then goes out in order; a second press among it holds the rest
    /// again; a freeze in the middle drops the waiting presses, keys and
    /// text and keeps the releases.
    #[test]
    fn input_behind_a_press_goes_out_in_order() {
        let now = Instant::now();
        let text = |t: &str| Command::Text {
            window: WindowId(1),
            text: t.into(),
        };

        let mut deferral = Deferral::default();
        let out = feed(
            &mut deferral,
            vec![pointer(true), key(true), key(false), pointer(false)],
            now,
        );
        assert_eq!(out, ["press"]);
        assert!(drain(&mut deferral, now, 0).is_empty(), "no picture yet");
        assert!(
            drain(&mut deferral, now, 5).is_empty(),
            "a picture presented before the press"
        );
        assert_eq!(
            drain(&mut deferral, now, 10),
            ["key down", "key up", "release"]
        );
        assert!(!deferral.holding());

        let mut twice = Deferral::default();
        feed(
            &mut twice,
            vec![
                pointer(true),
                text("a"),
                pointer(false),
                pointer(true),
                text("b"),
            ],
            now,
        );
        assert_eq!(drain(&mut twice, now, 10), ["text a", "release", "press"]);
        assert!(
            drain(&mut twice, now, 10).is_empty(),
            "the second press holds"
        );
        assert_eq!(drain(&mut twice, now + PRESS_SETTLE, 10), ["text b"]);

        let mut frozen = Deferral::default();
        let out = feed(
            &mut frozen,
            vec![
                pointer(true),
                key(true),
                text("c"),
                key(false),
                pointer(false),
                Command::Frozen,
            ],
            now,
        );
        assert_eq!(out, ["press", "Frozen"]);
        assert_eq!(drain(&mut frozen, now, 10), ["key up", "release"]);
    }

    /// After a refusal the window is not asked for again for a second, so
    /// the window in front gets no more releases of Alt meanwhile; one
    /// warning covers the run of refusals; a window that came forward by
    /// itself within the pause takes input again at once.
    #[test]
    fn a_refused_window_is_not_asked_for_again_at_once() {
        let now = Instant::now();
        let mut refusal = Refusal::default();
        let mut never = FakeDesk::new("nothing", 0);
        assert_eq!(
            forward_unless_refused(&mut refusal, &mut never, now),
            (Forwarded::Refused, true)
        );
        let asked = never.steps.len();
        let soon = now + REFUSAL_PAUSE / 2;
        assert_eq!(
            forward_unless_refused(&mut refusal, &mut never, soon),
            (Forwarded::Refused, false)
        );
        assert_eq!(never.steps.len(), asked, "nothing asked during the pause");
        // Asked again after the pause; the run was logged already.
        let later = now + REFUSAL_PAUSE;
        assert_eq!(
            forward_unless_refused(&mut refusal, &mut never, later),
            (Forwarded::Refused, false)
        );
        assert_eq!(never.steps.len(), 2 * asked);

        let mut back = FakeDesk::new("already", 0);
        assert_eq!(
            forward_unless_refused(&mut refusal, &mut back, later + REFUSAL_PAUSE / 2),
            (Forwarded::Already, false)
        );
        assert_eq!(refusal, Refusal::default());
    }

    /// Input after a press goes once the pressed window's capture delivers
    /// a picture composed a display refresh after the press, or after
    /// [`PRESS_SETTLE`] when no capture runs or no such picture comes. A
    /// picture the app drew before the press that arrives after it, as a
    /// redraw still pending from earlier input does, keeps the hold.
    #[test]
    fn input_after_a_press_waits_for_a_picture_composed_after_it() {
        let now = Instant::now();
        let pressed_at = Duration::from_secs(100);
        let refresh = Duration::from_micros(16_667);
        let hold = Hold::new(Window::from_raw(1), pressed_at, refresh, now);
        // Drawn before the press, delivered after it.
        assert!(!hold.over(now, Some(pressed_at - Duration::from_millis(5))));
        // Composed at the refresh right after the press: presented before it.
        assert!(!hold.over(now, Some(pressed_at + refresh / 2)));
        // Composed a refresh later: presented after the press.
        assert!(hold.over(now, Some(pressed_at + refresh)));
        // No picture, or no capture: it waits, at most PRESS_SETTLE.
        assert!(!hold.over(now + PRESS_SETTLE / 2, None));
        assert!(hold.over(now + PRESS_SETTLE, None));
        assert!(hold.over(now + PRESS_SETTLE, Some(pressed_at)));

        // The same picture, 20 ms after the press: a refresh later on a
        // 60 Hz monitor, within the first refresh on a 30 Hz one, where the
        // window is.
        let composed = Some(pressed_at + Duration::from_millis(20));
        let window = Window::from_raw(1);
        let at_60 = Hold::new(window, pressed_at, refresh_period(Some(60)), now);
        let at_30 = Hold::new(window, pressed_at, refresh_period(Some(30)), now);
        assert!(at_60.over(now, composed));
        assert!(!at_30.over(now, composed));
        // A rate Windows cannot tell takes the longest period.
        assert_eq!(refresh_period(None), FALLBACK_REFRESH);
        assert_eq!(refresh_period(Some(1)), FALLBACK_REFRESH);
    }

    /// A held key stops repeating once another window is in front or the
    /// lane froze.
    #[test]
    fn key_repeat_stops_when_the_app_loses_the_foreground() {
        let a = keys::letter(b'a').and_then(crate::keys::scan).expect("A");
        assert_eq!(repeat_inputs(a, false, false, &[], &[]), None);
        assert_eq!(repeat_inputs(a, true, true, &[], &[]), None);
    }
}
