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

use std::collections::HashSet;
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
use devlanes_sys_windows::capture::{CaptureDevice, WindowCapture};
use devlanes_sys_windows::desktop::{
    self, Pump, Rect, SystemCursor, TimerResolution, Waker, Window, WindowEvent, WindowEventKind,
    WindowEvents, WindowFacts,
};
use devlanes_sys_windows::input::{self, Input, MouseButton};
use devlanes_sys_windows::token;

use crate::clip;
use crate::filter::{self, Shape, Verdict};
use crate::keys::{self, Modifier};
use crate::stream::Stream;
use crate::typing::{self, Repeater};
use crate::unit::Unit;

/// How often the unit's processes and windows are read again, for what the
/// event hook missed.
const RESCAN: Duration = Duration::from_secs(1);

/// The least time between two reads of the unit's processes for a window
/// of a process not known yet.
const MEMBERS_AGAIN: Duration = Duration::from_millis(250);

/// How often the cursor is read while someone watches.
const CURSOR_POLL: Duration = Duration::from_millis(50);

/// The longest the thread sleeps with nothing due.
const IDLE: Duration = Duration::from_millis(500);

/// Pixels of a precise scroll that make one line of a wheel notch, as the
/// Linux host counts them.
const LINE_PIXELS: f32 = 15.0;

/// One notch of a wheel, in `SendInput`'s units.
const NOTCH: f32 = 120.0;

/// An unassigned virtual key: sending it makes this process the last one
/// that sent input, which Windows requires before it lets a background
/// process bring a window to the front.
const MASK_KEY: u16 = 0xe8;

/// What the desktop thread shares with the clipboard thread.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// The unit's processes as last read.
    members: Mutex<HashSet<u32>>,
    /// The lane is frozen.
    frozen: AtomicBool,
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
}

/// Starts the desktop thread and returns its waker once its hooks are in.
pub(crate) fn start(
    sink: EventSink,
    device: Arc<CaptureDevice>,
    commands: mpsc::Receiver<Command>,
    done: mpsc::Sender<()>,
) -> io::Result<(Waker, std::thread::JoinHandle<()>)> {
    let (ready, up) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("devlanes-gui-desktop".into())
        .spawn(move || {
            run(sink, device, commands, ready);
            let _ = done.send(());
        })?;
    let waker = up
        .recv()
        .map_err(|_| io::Error::other("the desktop thread ended early"))??;
    Ok((waker, thread))
}

/// The thread's body.
fn run(
    sink: EventSink,
    device: Arc<CaptureDevice>,
    commands: mpsc::Receiver<Command>,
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
    let shared = Arc::new(Shared::default());
    let clipboard = match clip::start(sink.clone(), shared.clone()) {
        Ok(clipboard) => clipboard,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(pump.waker()));
    let mut host = Host::new(sink, device, shared, clipboard);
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
    unit: Unit,
    windows: Vec<Tracked>,
    next_id: u32,
    frozen: bool,
    /// The buttons this host holds down.
    buttons: Buttons,
    /// The keys this host holds down for viewers, modifiers included.
    keys: Vec<KeyCode>,
    repeater: Repeater,
    /// Held while anyone watches, so the host core's encode schedule keeps time.
    timer: Option<TimerResolution>,
    cursor: Option<Cursor>,
    next_scan: Instant,
    next_cursor: Instant,
    members_read: Instant,
    /// This process's integrity level.
    integrity: u32,
    /// Problems already logged, so each is logged once per window.
    warned: HashSet<(isize, &'static str)>,
}

impl Host {
    /// The state before the unit's identity is known.
    fn new(
        sink: EventSink,
        device: Arc<CaptureDevice>,
        shared: Arc<Shared>,
        clipboard: clip::Handle,
    ) -> Self {
        let (delay, interval) = input::repeat_settings()
            .unwrap_or((Duration::from_millis(500), Duration::from_millis(33)));
        let now = Instant::now();
        Self {
            sink,
            device,
            shared,
            clipboard,
            unit: Unit::Unknown,
            windows: Vec::new(),
            next_id: 1,
            frozen: false,
            buttons: Buttons::NONE,
            keys: Vec::new(),
            repeater: Repeater::new(delay, interval),
            timer: None,
            cursor: None,
            next_scan: now,
            next_cursor: now,
            members_read: now,
            integrity: token::current_facts()
                .map(|facts| facts.integrity)
                .unwrap_or(token::MEDIUM_INTEGRITY),
            warned: HashSet::new(),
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

    /// Whether `window` belongs to one of the unit's processes.
    fn belongs(&self, window: Window) -> bool {
        desktop::root(window)
            .and_then(desktop::pid_of)
            .is_some_and(|pid| self.shared.owns(pid))
    }

    /// When the loop has something to do next.
    fn deadline(&self, now: Instant) -> Instant {
        let mut next = (now + IDLE).min(self.next_scan);
        for tracked in &self.windows {
            if let Some(at) = lock(&tracked.stream).deadline() {
                next = next.min(at);
            }
        }
        if let Some(at) = self.repeater.deadline() {
            next = next.min(at);
        }
        if self.windows.iter().any(|w| w.watched) {
            next = next.min(self.next_cursor);
        }
        next
    }

    /// Does what is due at `now`.
    fn tick(&mut self, now: Instant) {
        if now >= self.next_scan {
            self.rescan();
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
        if let Some(code) = self.repeater.due(now) {
            self.repeat(code);
        }
        if self.windows.iter().any(|w| w.watched) && now >= self.next_cursor {
            self.next_cursor = now + CURSOR_POLL;
            self.poll_cursor();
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
        drop(stream);
        self.watching_changed();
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

    /// Applies one command of the host core.
    fn command(&mut self, command: Command) {
        match command {
            Command::Watch { window, watched } => self.watch(window, watched),
            Command::Pointer(pointer) => self.pointer(pointer),
            Command::Wheel(wheel) => self.wheel(wheel),
            Command::Key(key) => self.key(key),
            Command::Text { window, text } => self.text(window, &text),
            Command::Resize { window, size, id } => self.resize(window, size, id),
            Command::Close { window } => {
                if let Some(index) = self.index_of(window) {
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
                    by_job = matches!(self.unit, Unit::Job(_)),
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
        self.watching_changed();
    }

    /// Holds the 1 ms timer resolution while anyone watches a window.
    fn watching_changed(&mut self) {
        let watching = self.windows.iter().any(|w| w.watched);
        if watching && self.timer.is_none() {
            self.timer = TimerResolution::one_millisecond();
        } else if !watching {
            self.timer = None;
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
        let started = WindowCapture::start(&self.device, window.raw(), move |image| {
            let Ok(frame) = Frame::packed(image.width, image.height, image.pixels) else {
                return;
            };
            let frame = frame.with_timestamp(image.time);
            let bounds = desktop::frame_bounds(window)
                .map(|rect| Size::new(rect.width(), rect.height()))
                .unwrap_or_default();
            let mut stream = lock(&stream);
            let mut out = Vec::new();
            if !stream.picture(frame, bounds, Instant::now(), &mut out) {
                tracing::debug!(
                    width = image.width,
                    height = image.height,
                    ?bounds,
                    "dropped a picture of another size than the window"
                );
            }
            for event in out {
                let _ = sink.send(event);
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
        if facts.as_ref().is_none_or(|f| f.minimized) {
            self.with_stream(index, |stream, out| stream.refuse_resize(id, out));
            return;
        }
        let mut apply = false;
        let now = Instant::now();
        self.with_stream(index, |stream, out| {
            apply = stream.resize(id, size, now, out)
        });
        if !apply {
            return;
        }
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
    /// the pointer, or the foreground window for keys. Returns whether it
    /// is; when Windows refuses the foreground, the input is dropped.
    fn bring_forward(&mut self, index: usize, point: Option<(i32, i32)>) -> bool {
        let reaches = |host: &Self| match point {
            Some((x, y)) => desktop::window_at(x, y).is_some_and(|w| host.belongs(w)),
            None => desktop::foreground().is_some_and(|w| host.belongs(w)),
        };
        if reaches(self) {
            return true;
        }
        let window = self.windows[index].window;
        if !desktop::bring_to_front(window) {
            // Windows lets the process that sent the last input take the
            // foreground; the mask key makes this one that process.
            let mask = [
                Input::Virtual {
                    key: MASK_KEY,
                    down: true,
                },
                Input::Virtual {
                    key: MASK_KEY,
                    down: false,
                },
            ];
            let _ = input::send(&mask);
            desktop::bring_to_front(window);
        }
        if reaches(self) {
            return true;
        }
        tracing::warn!(
            window = window.raw(),
            "Windows keeps another window in front of the unit's; the input was dropped"
        );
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
            let ours_at = |x, y| desktop::window_at(x, y).is_some_and(|w| self.belongs(w));
            let Some((x, y)) = aim(
                bounds,
                pointer.position,
                before,
                !pressed.is_empty(),
                ours_at,
            ) else {
                return;
            };
            inputs.push(Input::MoveTo { x, y });
            let mut accepted = pressed;
            if !pressed.is_empty() {
                let window = self.windows[index].window;
                if desktop::facts(window).is_some_and(|f| f.minimized) {
                    // Restored, it has its old place; the next press lands.
                    desktop::restore(window);
                    accepted = Buttons::NONE;
                } else if self.elevated(index) || !self.bring_forward(index, Some((x, y))) {
                    accepted = Buttons::NONE;
                }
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
        if let Err(error) = input::send(&inputs) {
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
        if !desktop::window_at(x, y).is_some_and(|w| self.belongs(w)) {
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
        let Some(scan) = keys::scan(key.code) else {
            return;
        };
        if !key.down {
            if let Some(at) = self.keys.iter().position(|code| *code == key.code) {
                self.keys.remove(at);
                self.repeater.release(key.code);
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
        if self.keys.contains(&key.code) {
            return;
        }
        let Some(index) = self.index_of(key.window) else {
            return;
        };
        if self.elevated(index) || !self.bring_forward(index, None) {
            return;
        }
        let inputs = match Modifier::of(key.code) {
            Some(_) => vec![Input::Scan {
                code: scan.code,
                extended: scan.extended,
                down: true,
            }],
            None => {
                let wanted: Vec<Modifier> =
                    self.keys.iter().filter_map(|c| Modifier::of(*c)).collect();
                self.repeater.press(key.code, Instant::now());
                typing::key_press(scan, &wanted, &Self::modifiers_down())
            }
        };
        self.keys.push(key.code);
        if let Err(error) = input::send(&inputs) {
            tracing::debug!(%error, "Windows took no key press");
        }
    }

    /// Repeats the held key `code`, while one of the unit's windows has the
    /// keyboard.
    fn repeat(&mut self, code: KeyCode) {
        let ours = desktop::foreground().is_some_and(|w| self.belongs(w));
        let Some(press) = repeat_press(code, ours, self.frozen) else {
            self.repeater.stop();
            return;
        };
        if input::send(&[press]).is_err() {
            self.repeater.stop();
        }
    }

    /// Types `text` into the window as given.
    fn text(&mut self, window: WindowId, text: &str) {
        let Some(index) = self.index_of(window) else {
            return;
        };
        if self.elevated(index) || !self.bring_forward(index, None) {
            return;
        }
        if let Err(error) = input::send(&typing::text(text, &Self::modifiers_down())) {
            tracing::debug!(%error, "Windows took no text");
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
        for code in self.keys.drain(..).rev() {
            if let Some(scan) = keys::scan(code) {
                inputs.push(Input::Scan {
                    code: scan.code,
                    extended: scan.extended,
                    down: false,
                });
            }
        }
        if !inputs.is_empty() {
            let _ = input::send(&inputs);
        }
        self.buttons = Buttons::NONE;
        for tracked in &mut self.windows {
            tracked.capture = None;
        }
        self.timer = None;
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

/// Where the pointer goes for `position` in a window whose visible frame is
/// `bounds`, with `held` the buttons held before and `pressing` whether a
/// button goes down now: a drag (buttons held) stays inside the window,
/// since past its edge lies another program; plain motion over a spot where
/// `ours_at` says another program covers the window goes nowhere (`None`),
/// so the person's pointer is not moved over that program. A press goes
/// where it is aimed; the caller brings the window forward first.
fn aim(
    bounds: Rect,
    position: Point,
    held: Buttons,
    pressing: bool,
    ours_at: impl FnOnce(i32, i32) -> bool,
) -> Option<(i32, i32)> {
    let (x, y) = (bounds.left + position.x, bounds.top + position.y);
    if !held.is_empty() {
        return Some((
            x.clamp(bounds.left, bounds.right - 1),
            y.clamp(bounds.top, bounds.bottom - 1),
        ));
    }
    (pressing || ours_at(x, y)).then_some((x, y))
}

/// The repeat of the held key `code`, or `None` when it stops: the unit's
/// window lost the foreground (`ours` false), so a repeat would type into
/// another program, or the lane is frozen.
fn repeat_press(code: KeyCode, ours: bool, frozen: bool) -> Option<Input> {
    let scan = keys::scan(code).filter(|_| ours && !frozen)?;
    Some(Input::Scan {
        code: scan.code,
        extended: scan.extended,
        down: true,
    })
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
        let point = Point::new;
        let cases = [
            // (position, held, pressing, covered, expected)
            (point(-40, 10), Buttons::LEFT, false, true, Some((100, 60))),
            (
                point(250, 130),
                Buttons::LEFT,
                false,
                false,
                Some((299, 149)),
            ),
            (point(20, 20), Buttons::NONE, false, true, None),
            (point(20, 20), Buttons::NONE, false, false, Some((120, 70))),
            (point(20, 20), Buttons::NONE, true, true, Some((120, 70))),
        ];
        for (position, held, pressing, covered, expected) in cases {
            let got = aim(bounds, position, held, pressing, |_, _| !covered);
            assert_eq!(got, expected, "{position:?} held {held:?}");
        }
    }

    /// A held key repeats while the unit's window has the keyboard, and
    /// stops once another window is in front or the lane froze.
    #[test]
    fn key_repeat_stops_when_the_app_loses_the_foreground() {
        let a = keys::letter(b'a').expect("A");
        assert!(matches!(
            repeat_press(a, true, false),
            Some(Input::Scan {
                code: 0x1e,
                down: true,
                ..
            })
        ));
        assert_eq!(repeat_press(a, false, false), None);
        assert_eq!(repeat_press(a, true, true), None);
    }
}
