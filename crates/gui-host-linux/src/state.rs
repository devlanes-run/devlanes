//! The compositor's state and the Wayland protocols it implements.
//!
//! Offered: `wl_compositor`, `wl_subcompositor`, `wl_shm`, `wl_seat` with a
//! pointer and a keyboard, `wl_data_device_manager` for clipboard text,
//! `wl_output` with xdg-output, xdg-shell with popups, the cursor-shape
//! protocol and, with Xwayland, xwayland-shell. Not offered: xdg-decoration,
//! so every toolkit draws its own frame and asks the compositor to start a
//! move or resize, which the host forwards to viewers as a notice; and
//! linux-dmabuf, since there is no GPU to share buffers with.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use devlanes_gui_codec::Frame;
use devlanes_gui_host::{CapturedFrame, Command, Event, EventSink, Rect};
use devlanes_gui_proto::{Buttons, Point, Size, WindowId, X11Problem};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
use smithay::desktop::utils::{send_frames_surface_tree, under_from_surface_tree};
use smithay::desktop::{PopupManager, Space, Window, WindowSurfaceType};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatState};
use smithay::output::Output;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{Logical, Rectangle, Serial, Transform};
use smithay::wayland::compositor::{CompositorClientState, CompositorState};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::xwayland_shell::XWaylandShellState;
use smithay::xwayland::X11Wm;

use crate::typing::Typist;
use crate::windows::{Shell, Target, Tracked};

/// How long keyboard input waits after a button press for the pressed
/// app's next commit: toolkits such as egui move focus to a text field one
/// frame after the click, and drop keys that come in that frame.
pub(crate) const PRESS_SETTLE: Duration = Duration::from_millis(150);

/// Input after a press waits until the pressed app has drawn after it, or
/// [`PRESS_SETTLE`] passed.
///
/// A commit releases it only when the app made it after it read the press:
/// a commit already on its way when the press went out (a picture the app
/// was drawing for earlier input) says nothing about the press, and a
/// toolkit that drops keys until its next frame would drop the text sent
/// behind it. For an xdg window the press is followed by a configure, which
/// the app acknowledges only after it read the press (events reach it in
/// order); a commit after that acknowledgement is a picture of the app that
/// saw the press. Other surfaces (X11 windows, popups) are released by the
/// client's next commit.
#[derive(Debug)]
pub(crate) struct Settle {
    /// The client the press went to.
    pub client: Option<ClientId>,
    /// When the input goes on anyway.
    pub until: Instant,
    /// The xdg window and the configure sent after the press, whose
    /// acknowledgement a releasing commit must follow.
    pub after: Option<(WlSurface, Serial)>,
}

/// How long a frame request waits for the app to draw after input or a
/// configure went to it, before the current picture answers it.
const INPUT_SETTLE: Duration = Duration::from_millis(250);

/// The frame callback period of a window nobody watches.
const IDLE_FRAME: Duration = Duration::from_secs(1);

/// How long after input or a configure a window gets every frame callback,
/// watched or not, so a tool's input shows in time.
const IDLE_AFTER: Duration = Duration::from_secs(2);

/// How long a resize waits for the app before it is answered anyway.
pub(crate) const RESIZE_WAIT: Duration = Duration::from_secs(1);

/// The largest side a window is drawn at; larger windows send no frames.
const MAX_SIDE: i32 = devlanes_gui_proto::MAX_DIMENSION as i32;

/// Per-client data of a Wayland client.
#[derive(Debug, Default)]
pub(crate) struct ClientState {
    /// The compositor protocol's per-client state.
    pub compositor: CompositorClientState,
}

impl ClientData for ClientState {
    /// Nothing to set up.
    fn initialized(&self, _client_id: ClientId) {}
    /// The client's windows go with their surfaces.
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// Xwayland's state as the host knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum X11 {
    /// Starting, or starting again after it exited.
    Starting,
    /// Running on display `:N`.
    Ready(u32),
    /// Not running, and why.
    Absent(X11Problem),
    /// Not started: the host was asked to run without it, as tests that
    /// need no X11 do.
    Off,
}

/// The cursor the pointer's app shows.
#[derive(Debug, Default)]
pub(crate) struct CursorState {
    /// What the app set.
    pub status: Option<CursorImageStatus>,
    /// It changed or its surface committed since it was last sent.
    pub dirty: bool,
}

/// Everything the compositor's thread owns besides the display.
pub(crate) struct State {
    pub dh: DisplayHandle,
    pub handle: LoopHandle<'static, State>,
    pub sink: EventSink,
    pub epoch: Instant,
    pub compositor: CompositorState,
    pub xdg_shell: XdgShellState,
    pub shm: ShmState,
    /// Held for its global, which nothing reads afterwards.
    pub _output_manager: OutputManagerState,
    pub seat_state: SeatState<State>,
    pub data_device: DataDeviceState,
    pub xwayland_shell: XWaylandShellState,
    /// Held for its global, which nothing reads afterwards.
    pub _cursor_shape: CursorShapeManagerState,
    pub seat: Seat<State>,
    pub output: Output,
    pub space: Space<Window>,
    pub popups: PopupManager,
    pub renderer: PixmanRenderer,
    pub windows: Vec<Tracked>,
    pub next_id: u32,
    pub xwm: Option<X11Wm>,
    pub x11: X11,
    /// Xwayland's process and restarts.
    pub xwayland: crate::xwayland::Server,
    /// The ready line told the unit X11 apps start, so losing them is news.
    pub x11_announced: bool,
    pub typist: Typist,
    /// The buttons the pointer holds.
    pub buttons: Buttons,
    /// The window and position of the last pointer event, for grab points.
    pub pointer_at: Option<(WindowId, Point)>,
    /// The lane is frozen: its processes are stopped.
    pub frozen: bool,
    /// Commands for frozen clients, applied on thaw.
    pub frozen_queue: Vec<Command>,
    /// Commands from the host not handled yet.
    pub inbox: VecDeque<Command>,
    /// Commands that wait for the pressed app to settle.
    pub deferred: VecDeque<Command>,
    /// The press input waits behind: see [`Settle`].
    pub settle: Option<Settle>,
    pub cursor: CursorState,
    /// The last configure each toplevel acknowledged.
    pub acked: HashMap<WlSurface, Serial>,
    /// The loop ends after this iteration.
    pub stopping: bool,
    /// A long text gave way: the rest of it, and every command behind it,
    /// waits until this time (the next turn, or the spare keys an X11 app
    /// may still be reading).
    pub yielded: Option<Instant>,
    /// Where clipboard threads hand the text they read to the loop.
    pub clipboard: smithay::reexports::calloop::channel::Sender<String>,
    /// The types of a Wayland app's clipboard while it is the seat's, for
    /// offering it to an Xwayland that comes up later.
    pub wayland_selection: Option<Vec<String>>,
}

impl std::fmt::Debug for State {
    /// The windows and the mode.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("windows", &self.windows)
            .field("frozen", &self.frozen)
            .field("x11", &self.x11)
            .finish_non_exhaustive()
    }
}

/// The parts [`State::new`] needs from the loop being built.
pub(crate) struct Parts {
    pub dh: DisplayHandle,
    pub handle: LoopHandle<'static, State>,
    pub sink: EventSink,
    pub output: Output,
    pub renderer: PixmanRenderer,
    pub typist: Typist,
    pub clipboard: smithay::reexports::calloop::channel::Sender<String>,
}

impl State {
    /// The protocols' globals on `parts.dh` and an empty desktop.
    pub(crate) fn new(parts: Parts) -> Result<Self, smithay::input::keyboard::Error> {
        let Parts {
            dh,
            handle,
            sink,
            output,
            renderer,
            typist,
            clipboard,
        } = parts;
        let compositor = CompositorState::new::<Self>(&dh);
        let xdg_shell = XdgShellState::new::<Self>(&dh);
        let shm = ShmState::new::<Self>(&dh, vec![]);
        let output_manager = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let mut seat_state = SeatState::new();
        let data_device = DataDeviceState::new::<Self>(&dh);
        let xwayland_shell = XWaylandShellState::new::<Self>(&dh);
        let cursor_shape = CursorShapeManagerState::new::<Self>(&dh);
        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "seat0");
        // Delay and rate of the key repeat clients run: viewers send no
        // repeats of physical keys.
        seat.add_keyboard(Default::default(), 600, 25)?;
        seat.add_pointer();
        let mut space = Space::default();
        space.map_output(&output, (0, 0));
        let mut state = Self {
            dh,
            handle,
            sink,
            epoch: Instant::now(),
            compositor,
            xdg_shell,
            shm,
            _output_manager: output_manager,
            seat_state,
            data_device,
            xwayland_shell,
            _cursor_shape: cursor_shape,
            seat,
            output,
            space,
            popups: PopupManager::default(),
            renderer,
            windows: Vec::new(),
            next_id: 1,
            xwm: None,
            x11: X11::Starting,
            xwayland: crate::xwayland::Server::default(),
            x11_announced: false,
            typist,
            buttons: Buttons::NONE,
            pointer_at: None,
            frozen: false,
            frozen_queue: Vec::new(),
            inbox: VecDeque::new(),
            deferred: VecDeque::new(),
            settle: None,
            cursor: CursorState::default(),
            acked: HashMap::new(),
            stopping: false,
            yielded: None,
            clipboard,
            wayland_selection: None,
        };
        // The same layout the typing keymaps extend, so keys keep their
        // symbols when a keymap with spare keys replaces it.
        if let Some(keyboard) = state.seat.get_keyboard() {
            keyboard.set_keymap_from_string(&mut state, Typist::base_keymap())?;
        }
        Ok(state)
    }

    /// Milliseconds since the compositor started, for input event times.
    pub(crate) fn now_ms(&self) -> u32 {
        self.epoch.elapsed().as_millis() as u32
    }

    /// Reports `event` to the host; a host that is gone stops the loop.
    pub(crate) fn emit(&mut self, event: Event) {
        if self.sink.send(event).is_err() {
            self.stopping = true;
        }
    }

    /// A new window id; ids are never reused.
    pub(crate) fn fresh_id(&mut self) -> WindowId {
        let id = WindowId(self.next_id);
        self.next_id += 1;
        id
    }

    /// The index of the window whose main surface is `surface`.
    pub(crate) fn index_of_surface(&self, surface: &WlSurface) -> Option<usize> {
        self.windows
            .iter()
            .position(|w| w.surface().as_ref() == Some(surface))
    }

    /// The index of window `id`.
    pub(crate) fn index_of(&self, id: WindowId) -> Option<usize> {
        self.windows.iter().position(|w| w.id == id)
    }

    /// Starts tracking a window.
    pub(crate) fn track(&mut self, shell: Shell, parent: Option<WindowId>) {
        let id = self.fresh_id();
        self.windows.push(Tracked::new(id, shell, parent));
    }

    /// Stops tracking the window at `index`, telling the host if it knew it.
    pub(crate) fn untrack(&mut self, index: usize) {
        let window = self.windows.remove(index);
        if window.announced.is_some() {
            self.answer_resizes_of(&window);
            self.emit(Event::WindowRemoved(window.id));
        }
    }

    /// Answers every resize still pending on `window`, which is going.
    pub(crate) fn answer_resizes_of(&mut self, window: &Tracked) {
        for resize in &window.resizes {
            self.emit(Event::Resized {
                window: window.id,
                answers: Some(resize.id),
            });
        }
    }

    /// The parent window id of a toplevel: its xdg parent or X11
    /// transient-for, when that is a window the host knows.
    pub(crate) fn toplevel_parent(&self, window: &Tracked) -> Option<WindowId> {
        let Shell::Toplevel(inner) = &window.shell else {
            return None;
        };
        if let Some(toplevel) = inner.toplevel() {
            let parent = toplevel.parent()?;
            return self
                .windows
                .iter()
                .find(|w| w.surface().as_ref() == Some(&parent))
                .map(|w| w.id);
        }
        let x11 = inner.x11_surface()?;
        let parent = x11.is_transient_for()?;
        self.windows
            .iter()
            .find(|w| match &w.shell {
                Shell::Toplevel(other) => other
                    .x11_surface()
                    .is_some_and(|other| other.window_id() == parent),
                _ => false,
            })
            .map(|w| w.id)
    }

    /// Brings what the host knows of window `index` up to date after a
    /// commit or a property change: announces it once it has a picture,
    /// reports changes and the size changes it applied, and removes it when
    /// it unmapped.
    pub(crate) fn refresh(&mut self, index: usize) {
        let mapped = self.windows[index].mapped();
        if !mapped {
            if self.windows[index].announced.is_some() {
                let id = self.windows[index].id;
                let window = &mut self.windows[index];
                let resizes = std::mem::take(&mut window.resizes);
                window.announced = None;
                window.target = None;
                // Mapped again, it is a new window with a new id.
                let fresh = self.fresh_id();
                self.windows[index].id = fresh;
                for resize in resizes {
                    self.emit(Event::Resized {
                        window: id,
                        answers: Some(resize.id),
                    });
                }
                self.emit(Event::WindowRemoved(id));
            }
            return;
        }
        let parent = self.toplevel_parent(&self.windows[index]);
        let info = self.windows[index].info(parent);
        let previous = self.windows[index].announced.replace(info.clone());
        let id = info.id;
        match previous {
            None => {
                self.emit(Event::WindowAdded(info));
                if !self.windows[index].is_popup() && parent.is_none() {
                    // A new main window takes focus, as on a desktop.
                    self.focus(Some(index));
                }
            }
            Some(previous) if previous != info => {
                let resized = previous.size != info.size;
                self.emit(Event::WindowChanged(info));
                if resized && self.windows[index].resizes.is_empty() {
                    self.emit(Event::Resized {
                        window: id,
                        answers: None,
                    });
                }
            }
            Some(_) => {}
        }
        self.answer_applied_resizes(index);
    }

    /// Answers the resizes of window `index` the app has applied: xdg ones
    /// whose configure it acknowledged, X11 ones it committed after the X
    /// server reported them configured.
    pub(crate) fn answer_applied_resizes(&mut self, index: usize) {
        let acked = self.windows[index]
            .surface()
            .and_then(|surface| self.acked.get(&surface).copied());
        let window = &mut self.windows[index];
        let id = window.id;
        let (done, waiting): (Vec<_>, Vec<_>) =
            window
                .resizes
                .drain(..)
                .partition(|resize| match resize.serial {
                    None => resize.drawn,
                    Some(serial) => acked.is_some_and(|acked| acked >= serial),
                });
        window.resizes = waiting;
        for resize in done {
            self.emit(Event::Resized {
                window: id,
                answers: Some(resize.id),
            });
        }
    }

    /// Called for every commit, with the root of the committed surface tree.
    pub(crate) fn committed(&mut self, root: &WlSurface) {
        let client = root.client().map(|c| c.id());
        // The pointer's cursor surface changing is no sign the app took the click.
        let cursor = self.cursor_surface().as_ref() == Some(root);
        if let Some(settle) = &self.settle
            && settle.client.is_some()
            && settle.client == client
            && !cursor
        {
            // An xdg window's commit counts once it acknowledged the
            // configure sent after the press.
            let after_press = match &settle.after {
                Some((surface, sent)) => self.acked.get(surface).is_some_and(|acked| acked >= sent),
                None => true,
            };
            if after_press {
                self.settle = None;
            }
        }
        if let Some(index) = self.index_of_surface(root) {
            self.windows[index].dirty = true;
            for resize in &mut self.windows[index].resizes {
                resize.drawn |= resize.notified;
            }
            self.refresh(index);
        }
        if cursor {
            self.cursor.dirty = true;
        }
    }

    /// Handles the host's queued commands in order, merging runs of pointer
    /// motion with the same buttons into their last position.
    pub(crate) fn drain_inbox(&mut self) {
        while let Some(command) = self.inbox.pop_front() {
            if let Command::Pointer(pointer) = &command
                && let Some(Command::Pointer(next)) = self.inbox.front()
                && next.buttons == pointer.buttons
                && next.window == pointer.window
            {
                continue;
            }
            self.command(command);
        }
    }

    /// Handles one command: state changes at once, input in order behind a
    /// settling press, and nothing for frozen clients until thaw.
    pub(crate) fn command(&mut self, command: Command) {
        match command {
            Command::Watch { window, watched } => {
                if let Some(index) = self.index_of(window) {
                    self.windows[index].watched = watched;
                    self.windows[index].dirty |= watched;
                }
            }
            Command::Frozen => self.frozen = true,
            Command::Thawed => self.thaw(),
            Command::UnitIdentity { .. } | Command::UnitExited { .. } => {}
            other => {
                if self.settle.is_some() || !self.deferred.is_empty() {
                    self.deferred.push_back(other);
                } else {
                    self.dispatch(other);
                }
            }
        }
    }

    /// Applies `command`, or keeps it for thaw when it would reach a
    /// stopped client.
    pub(crate) fn dispatch(&mut self, command: Command) {
        if self.frozen {
            self.keep_for_thaw(command);
            return;
        }
        match command {
            Command::Pointer(pointer) => self.pointer(pointer),
            Command::PointerLeft { window } => self.pointer_left(window),
            Command::Wheel(wheel) => self.wheel(wheel),
            Command::Key(key) => self.key(key.window, key.code, key.down),
            Command::Text { window, text } => self.text(window, &text),
            Command::Resize { window, size, id } => self.resize(window, size, id),
            Command::Close { window } => self.close(window),
            Command::Focus { window, focused } => self.focus_command(window, focused),
            Command::Clipboard { text } => self.set_clipboard(text),
            Command::RequestFrame { window, request } => self.request_frame(window, request),
            // Commands added to the host later; this backend has nothing for them.
            _ => {}
        }
    }

    /// Keeps what a frozen lane must still get once it thaws, and only that,
    /// so the queue is bounded by what is held: releases of the keys and
    /// buttons the app has down, the newest clipboard text, one focus change
    /// and one close request per window. A resize is answered at once with
    /// the size kept, and a frame request with what the window shows, since
    /// a stopped app can do neither. Presses, motion, scrolls and text are
    /// dropped, as the host core drops them for a frozen window anyway.
    pub(crate) fn keep_for_thaw(&mut self, command: Command) {
        let held_keys: HashSet<u32> = self
            .seat
            .get_keyboard()
            .map(|keyboard| {
                keyboard
                    .pressed_keys()
                    .iter()
                    .map(|code| code.raw())
                    .collect()
            })
            .unwrap_or_default();
        match queue_for_thaw(&mut self.frozen_queue, command, &held_keys, self.buttons) {
            Some(Command::RequestFrame { window, request }) => self.answer_now(window, request),
            Some(Command::Resize { window, id, .. }) => self.emit(Event::Resized {
                window,
                answers: Some(id),
            }),
            _ => {}
        }
    }

    /// Thaws the lane: what waited goes out, frame callbacks resume, and
    /// every watched window is drawn again so viewers get a fresh frame.
    pub(crate) fn thaw(&mut self) {
        if !self.frozen {
            return;
        }
        self.frozen = false;
        let waiting = std::mem::take(&mut self.frozen_queue);
        for command in waiting {
            self.command(command);
        }
        for window in &mut self.windows {
            window.dirty = true;
            window.target = None;
        }
    }

    /// Runs the commands that waited for a settling press, until another
    /// press makes the rest wait again.
    pub(crate) fn run_deferred(&mut self) {
        while self.settle.is_none() && self.yielded.is_none() {
            let Some(command) = self.deferred.pop_front() else {
                break;
            };
            self.dispatch(command);
        }
    }

    /// The frame timer: frame callbacks, answers that are due and the
    /// pictures of watched windows that changed.
    pub(crate) fn tick(&mut self) {
        let now = Instant::now();
        if self
            .settle
            .as_ref()
            .is_some_and(|settle| now >= settle.until)
        {
            self.settle = None;
        }
        // A long text that gave way goes on, on the next turn or once the
        // keys it waits for are free.
        if self.yielded.is_some_and(|until| now >= until) {
            self.yielded = None;
        }
        self.run_deferred();
        self.check_xwayland_timeout();
        self.space.refresh();
        self.popups.cleanup();
        if !self.frozen {
            self.send_frame_callbacks(now);
        }
        // Resizes the app never applied.
        for index in 0..self.windows.len() {
            let id = self.windows[index].id;
            let (late, waiting): (Vec<_>, Vec<_>) = self.windows[index]
                .resizes
                .drain(..)
                .partition(|resize| now >= resize.deadline);
            self.windows[index].resizes = waiting;
            for resize in late {
                self.emit(Event::Resized {
                    window: id,
                    answers: Some(resize.id),
                });
            }
        }
        for index in 0..self.windows.len() {
            let window = &self.windows[index];
            if window.announced.is_none() {
                continue;
            }
            let due = window
                .requests
                .iter()
                .filter(|(_, deadline)| window.dirty || now >= *deadline)
                .map(|(request, _)| *request)
                .max();
            if due.is_some() || (window.dirty && window.watched) {
                self.windows[index]
                    .requests
                    .retain(|(request, _)| Some(*request) > due);
                self.capture(index, due);
            }
        }
        if self.cursor.dirty {
            self.cursor.dirty = false;
            self.send_cursor();
        }
    }

    /// Frame callbacks, as a display's refresh would send them: every tick
    /// to a window someone watches, one with a frame request waiting, or one
    /// input or a configure went to lately; about once a second to the rest,
    /// so an animation nobody sees costs little and an app that waits for a
    /// callback before it handles input still gets one.
    pub(crate) fn send_frame_callbacks(&mut self, now: Instant) {
        let time = self.epoch.elapsed();
        let output = self.output.clone();
        for window in &mut self.windows {
            let Some(surface) = window.surface() else {
                continue;
            };
            let busy = window.watched
                || !window.requests.is_empty()
                || window
                    .touched
                    .is_some_and(|at| now.duration_since(at) < IDLE_AFTER);
            let due = window
                .last_callbacks
                .is_none_or(|at| now.duration_since(at) >= IDLE_FRAME);
            if !busy && !due {
                continue;
            }
            window.last_callbacks = Some(now);
            send_frames_surface_tree(&surface, &output, time, Some(Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
        if let Some(CursorImageStatus::Surface(surface)) = &self.cursor.status {
            send_frames_surface_tree(surface, &output, time, Some(Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
    }

    /// Draws window `index` and sends the frame when it changed, or always
    /// when it answers `request`.
    pub(crate) fn capture(&mut self, index: usize, request: Option<u64>) {
        let window = &mut self.windows[index];
        window.dirty = false;
        let Some(surface) = window.surface() else {
            return;
        };
        let geometry = window.geometry();
        let size = geometry.size.to_physical(1);
        if size.w <= 0 || size.h <= 0 || size.w > MAX_SIDE || size.h > MAX_SIDE {
            return;
        }
        if window
            .target
            .as_ref()
            .is_none_or(|target| target.size != size)
        {
            let image = match self
                .renderer
                .create_buffer(Fourcc::Argb8888, (size.w, size.h).into())
            {
                Ok(image) => image,
                Err(error) => {
                    tracing::warn!(?error, "cannot make an image for a window");
                    return;
                }
            };
            window.target = Some(Target {
                image,
                tracker: OutputDamageTracker::new(size, 1.0, Transform::Normal),
                size,
                age: 0,
            });
        }
        let id = window.id;
        let Some(target) = window.target.as_mut() else {
            return;
        };
        let location = smithay::utils::Point::<i32, smithay::utils::Physical>::from((
            -geometry.loc.x,
            -geometry.loc.y,
        ));
        let elements: Vec<WaylandSurfaceRenderElement<PixmanRenderer>> =
            render_elements_from_surface_tree(
                &mut self.renderer,
                &surface,
                location,
                1.0,
                1.0,
                Kind::Unspecified,
            );
        let age = target.age;
        let Ok(mut framebuffer) = self.renderer.bind(&mut target.image) else {
            return;
        };
        let damage = match target.tracker.render_output(
            &mut self.renderer,
            &mut framebuffer,
            age,
            &elements,
            [0.0, 0.0, 0.0, 0.0],
        ) {
            Ok(result) => result.damage.cloned().unwrap_or_default(),
            Err(error) => {
                tracing::warn!(?error, "drawing a window failed");
                return;
            }
        };
        if damage.is_empty() && request.is_none() && age > 0 {
            return;
        }
        // Pixman's own copy is the safe way to the pixels: reading the
        // image's memory directly takes a raw pointer.
        let region = Rectangle::from_size((size.w, size.h).into());
        let copying = Instant::now();
        let pixels = match self
            .renderer
            .copy_framebuffer(&framebuffer, region, Fourcc::Argb8888)
            .and_then(|mapping| self.renderer.map_texture(&mapping).map(<[u8]>::to_vec))
        {
            Ok(pixels) => pixels,
            Err(error) => {
                tracing::warn!(?error, "reading a window's pixels failed");
                return;
            }
        };
        drop(framebuffer);
        // The copy is the capture's cost the window's size sets; trace level
        // keeps it out of the logs unless asked for.
        tracing::trace!(
            width = size.w,
            height = size.h,
            micros = copying.elapsed().as_micros() as u64,
            "copied a window's pixels"
        );
        target.age = 1;
        // A8R8G8B8 in native byte order is B, G, R, A in memory, which is
        // the frame's layout on every little-endian machine Linux runs on.
        let Ok(frame) = Frame::packed(size.w as u32, size.h as u32, pixels) else {
            return;
        };
        let damage = damage
            .iter()
            .map(|rect| Rect {
                origin: Point::new(rect.loc.x, rect.loc.y),
                size: Size::new(rect.size.w.max(0) as u32, rect.size.h.max(0) as u32),
            })
            .collect();
        let frame = frame.with_timestamp(self.epoch.elapsed());
        self.emit(Event::Frame(CapturedFrame {
            window: id,
            frame,
            damage: if age == 0 { Vec::new() } else { damage },
            answers: request,
        }));
    }

    /// Answers a frame request at the app's next commit, or with what it
    /// shows once input sent to it had [`INPUT_SETTLE`] to show; at the next
    /// tick when nothing went to it lately. A window that is gone is ignored.
    pub(crate) fn request_frame(&mut self, window: WindowId, request: u64) {
        let Some(index) = self.index_of(window) else {
            return;
        };
        let now = Instant::now();
        let deadline = self.windows[index]
            .touched
            .map_or(now, |touched| (touched + INPUT_SETTLE).max(now));
        self.windows[index].requests.push((request, deadline));
    }

    /// Answers `request` for `window` at the next tick with what it shows.
    pub(crate) fn answer_now(&mut self, window: WindowId, request: u64) {
        if let Some(index) = self.index_of(window) {
            self.windows[index].requests.push((request, Instant::now()));
        }
    }

    /// Marks window `index` and its popups' parent as having had input now.
    pub(crate) fn touch(&mut self, index: usize) {
        let now = Instant::now();
        self.windows[index].touched = Some(now);
        if let Some(parent) = self.windows[index].parent
            && let Some(parent) = self.index_of(parent)
        {
            self.windows[parent].touched = Some(now);
        }
    }

    /// The window geometry's top-left corner of window `index` in the
    /// compositor's coordinates: main windows all sit at the origin, and a
    /// popup at its parent's corner plus its offset.
    pub(crate) fn origin(&self, index: usize) -> smithay::utils::Point<i32, Logical> {
        let window = &self.windows[index];
        match &window.shell {
            Shell::Toplevel(_) => (0, 0).into(),
            // X11 windows are placed on the X screen already.
            Shell::X11Popup(x11) => x11.geometry().loc,
            Shell::Popup(_) => {
                let parent = window
                    .parent
                    .and_then(|parent| self.index_of(parent))
                    .filter(|parent| *parent != index)
                    .map(|parent| self.origin(parent))
                    .unwrap_or_default();
                parent + window.offset()
            }
        }
    }

    /// The surface under `position` (window pixels) of window `index`, with
    /// that surface's origin in the compositor's coordinates. Popups are
    /// windows of their own, so a main window's popups are not searched.
    pub(crate) fn under(
        &self,
        index: usize,
        position: Point,
    ) -> Option<(WlSurface, smithay::utils::Point<f64, Logical>)> {
        let window = &self.windows[index];
        let geometry = window.geometry();
        let surface_origin = self.origin(index) - geometry.loc;
        let local = smithay::utils::Point::<f64, Logical>::from((
            f64::from(position.x + geometry.loc.x),
            f64::from(position.y + geometry.loc.y),
        ));
        let found = match &window.shell {
            Shell::Toplevel(inner) => inner.surface_under(
                local,
                WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
            ),
            Shell::Popup(_) | Shell::X11Popup(_) => {
                let root = window.surface()?;
                under_from_surface_tree(
                    &root,
                    local,
                    (0, 0),
                    WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
                )
            }
        }?;
        Some((found.0, (surface_origin + found.1).to_f64()))
    }
}

/// Adds `command` to `queue`, the commands a frozen lane gets on thaw, as
/// [`State::keep_for_thaw`] says: `held_keys` are the xkb codes the seat has
/// down and `buttons` the pointer's buttons. Returns the command when it is
/// to be answered now instead.
fn queue_for_thaw(
    queue: &mut Vec<Command>,
    command: Command,
    held_keys: &HashSet<u32>,
    buttons: Buttons,
) -> Option<Command> {
    match command {
        Command::RequestFrame { .. } | Command::Resize { .. } => return Some(command),
        Command::Key(key) if !key.down => {
            let held = crate::keys::evdev(key.code)
                .is_some_and(|evdev| held_keys.contains(&(evdev + crate::keys::XKB_OFFSET)));
            let queued = queue
                .iter()
                .any(|c| matches!(c, Command::Key(other) if other.code == key.code));
            if held && !queued {
                queue.push(Command::Key(key));
            }
        }
        Command::Pointer(pointer) => {
            // The buttons as the app will have them once the queue ran.
            let after = queue
                .iter()
                .rev()
                .find_map(|c| match c {
                    Command::Pointer(p) => Some(p.buttons),
                    _ => None,
                })
                .unwrap_or(buttons);
            if !after.pressed_since(pointer.buttons).is_empty() {
                queue.push(Command::Pointer(devlanes_gui_proto::Pointer {
                    buttons: Buttons(after.0 & pointer.buttons.0),
                    ..pointer
                }));
            }
        }
        Command::Clipboard { text } => {
            queue.retain(|c| !matches!(c, Command::Clipboard { .. }));
            queue.push(Command::Clipboard { text });
        }
        Command::Focus { window, focused } => {
            queue.retain(|c| !matches!(c, Command::Focus { window: w, .. } if *w == window));
            queue.push(Command::Focus { window, focused });
        }
        Command::Close { window }
            if !queue
                .iter()
                .any(|c| matches!(c, Command::Close { window: w } if *w == window)) =>
        {
            queue.push(Command::Close { window });
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use devlanes_gui_proto::{Key, Pointer, keys};

    use super::*;

    /// Whatever a frozen lane is sent, the queue for its thaw holds no more
    /// than the releases of what is held, the newest clipboard text, and one
    /// focus change and close request per window.
    #[test]
    fn the_thaw_queue_stays_bounded() {
        let window = WindowId(1);
        let letter = keys::letter(b'a').expect("a letter key");
        let held =
            HashSet::from([crate::keys::evdev(letter).expect("evdev") + crate::keys::XKB_OFFSET]);
        let mut queue = Vec::new();
        let pointer = |buttons| {
            Command::Pointer(Pointer {
                window,
                position: Point::new(1, 1),
                buttons,
                screen_delta: None,
            })
        };
        for i in 0..1000 {
            let sent = [
                Command::Key(Key {
                    window,
                    code: letter,
                    down: false,
                }),
                Command::Key(Key {
                    window,
                    code: keys::SPACE,
                    down: false,
                }),
                Command::Key(Key {
                    window,
                    code: keys::SPACE,
                    down: true,
                }),
                pointer(Buttons::NONE),
                pointer(Buttons::RIGHT),
                Command::Clipboard {
                    text: format!("acme {i}"),
                },
                Command::Focus {
                    window,
                    focused: i % 2 == 0,
                },
                Command::Close { window },
                Command::Text {
                    window,
                    text: "acme".into(),
                },
            ];
            for command in sent {
                assert!(queue_for_thaw(&mut queue, command, &held, Buttons::LEFT).is_none());
            }
        }
        // The held letter's release, the left button's, the newest text,
        // one focus change and one close.
        assert_eq!(queue.len(), 5, "{queue:?}");
        assert!(
            queue
                .iter()
                .any(|c| matches!(c, Command::Clipboard { text } if text == "acme 999"))
        );
        assert!(
            queue
                .iter()
                .any(|c| matches!(c, Command::Pointer(p) if p.buttons == Buttons::NONE))
        );
        let answered = queue_for_thaw(
            &mut queue,
            Command::RequestFrame { window, request: 1 },
            &held,
            Buttons::LEFT,
        );
        assert!(answered.is_some(), "a frame request is answered at once");
    }
}
