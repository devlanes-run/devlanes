//! A Wayland client of the test's own, written against the protocol, for
//! what the fixture app's toolkit cannot reach: an xdg popup, the data
//! device and a client that stops reading, as a frozen one does.
//!
//! Its events are read on a thread of its own until it is paused; requests
//! go out from the test's thread, since proxies are thread-safe.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use devlanes_gui_host::pattern::draw_grid;
use devlanes_gui_proto::Size;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};

/// The size a window takes when the compositor leaves it to the client.
const DEFAULT: (i32, i32) = (200, 150);

/// What the client saw, shared with its reading thread.
#[derive(Debug, Default)]
pub struct Seen {
    /// The serial of the last keyboard enter, for setting the selection.
    pub keyboard_serial: Option<u32>,
    /// The selection on offer and its types, once a selection came.
    pub selection: Option<(wl_data_offer::WlDataOffer, Vec<String>)>,
    /// Selections offered so far, not counting cleared ones.
    pub selections: usize,
    /// Types of offers still being described, by offer.
    offers: HashMap<u32, Vec<String>>,
    /// The text the client offers as its selection.
    pub offering: Option<String>,
    /// Popups waiting for their first configure: their xdg surface id,
    /// surface and size.
    popups: Vec<(u32, wl_surface::WlSurface, (i32, i32))>,
    /// Where presses landed, in the coordinates of the surface they hit.
    pub pressed: Vec<(f64, f64)>,
    /// Where the pointer is on the surface it is over.
    pointer: (f64, f64),
    /// The serial of the last button press, for a popup's grab.
    button_serial: Option<u32>,
    /// The surface that has the keyboard, by protocol id.
    pub keyboard_focus: Option<u32>,
    /// Keys pressed, with the surface that had the keyboard then.
    pub keys: Vec<(Option<u32>, u32)>,
    /// Popups the compositor dismissed.
    pub popups_done: usize,
    /// Frame callbacks answered.
    pub frames: usize,
    /// The client read a press and has not drawn since, as a toolkit that
    /// moves focus on its next frame is then still on the old field.
    focusing: bool,
    /// For each key press: whether the client had drawn since the last
    /// press it read when the key came.
    pub keys_after_draw: Vec<bool>,
}

/// One surface the client shows: the size of its window geometry, and the
/// shadow it draws around that, as GTK does.
struct Shown {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    size: (i32, i32),
    shadow: i32,
}

/// The client's dispatch state.
struct State {
    seen: Arc<Mutex<Seen>>,
    shm: wl_shm::WlShm,
    /// The main window's xdg surface id.
    main: u32,
    shown: HashMap<u32, Shown>,
}

/// A running client with one main window.
pub struct RawClient {
    conn: Connection,
    qh: QueueHandle<State>,
    seen: Arc<Mutex<Seen>>,
    paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    compositor: wl_compositor::WlCompositor,
    wm_base: xdg_wm_base::XdgWmBase,
    data_device_manager: wl_data_device_manager::WlDataDeviceManager,
    data_device: wl_data_device::WlDataDevice,
    seat: wl_seat::WlSeat,
    main: wl_surface::WlSurface,
    main_xdg: xdg_surface::XdgSurface,
}

/// Locks `seen`, also after a panic in the reading thread.
fn lock(seen: &Mutex<Seen>) -> MutexGuard<'_, Seen> {
    seen.lock().unwrap_or_else(|poison| poison.into_inner())
}

impl RawClient {
    /// Connects to the compositor at `socket` and opens a main window
    /// titled `title` that draws the grid, inside a grey shadow `shadow`
    /// pixels wide that is not part of its window geometry.
    pub fn open(socket: &Path, title: &str, shadow: i32) -> Self {
        let stream = UnixStream::connect(socket).expect("connects to the compositor");
        let conn = Connection::from_socket(stream).expect("a Wayland connection");
        let (globals, mut queue) = registry_queue_init::<State>(&conn).expect("the globals");
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor =
            globals.bind(&qh, 4..=6, ()).expect("wl_compositor");
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).expect("wl_shm");
        let wm_base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 2..=6, ()).expect("xdg_wm_base");
        let seat: wl_seat::WlSeat = globals.bind(&qh, 5..=9, ()).expect("wl_seat");
        let data_device_manager: wl_data_device_manager::WlDataDeviceManager = globals
            .bind(&qh, 3..=3, ())
            .expect("wl_data_device_manager");
        let data_device = data_device_manager.get_data_device(&seat, &qh, ());
        let seen = Arc::new(Mutex::new(Seen::default()));
        let surface = compositor.create_surface(&qh, ());
        let main_xdg = wm_base.get_xdg_surface(&surface, &qh, ());
        let mut state = State {
            seen: seen.clone(),
            shm,
            main: main_xdg.id().protocol_id(),
            shown: HashMap::new(),
        };
        let toplevel = main_xdg.get_toplevel(&qh, ());
        toplevel.set_title(title.to_owned());
        toplevel.set_app_id("run.devlanes.raw".to_owned());
        state.shown.insert(
            main_xdg.id().protocol_id(),
            Shown {
                surface: surface.clone(),
                xdg: main_xdg.clone(),
                size: DEFAULT,
                shadow,
            },
        );
        surface.commit();
        queue.roundtrip(&mut state).expect("the first configure");
        let paused = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (paused, stop, conn) = (paused.clone(), stop.clone(), conn.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    if paused.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    if queue.dispatch_pending(&mut state).is_err() || conn.flush().is_err() {
                        return;
                    }
                    let Some(guard) = conn.prepare_read() else {
                        continue;
                    };
                    let fd = guard.connection_fd();
                    let mut fds = [rustix::event::PollFd::new(
                        &fd,
                        rustix::event::PollFlags::IN,
                    )];
                    let timeout = rustix::time::Timespec {
                        tv_sec: 0,
                        tv_nsec: 20_000_000,
                    };
                    if rustix::event::poll(&mut fds, Some(&timeout)).unwrap_or(0) > 0 {
                        // A closed connection ends the thread at the next dispatch.
                        let _ = guard.read();
                    }
                }
            })
        };
        Self {
            conn,
            qh,
            seen,
            paused,
            stop,
            thread: Some(thread),
            compositor,
            wm_base,
            data_device_manager,
            data_device,
            seat,
            main: surface,
            main_xdg,
        }
    }

    /// What the client saw so far.
    pub fn seen(&self) -> MutexGuard<'_, Seen> {
        lock(&self.seen)
    }

    /// Opens a popup of the main window of `size` at `offset` from it, which
    /// takes the keyboard with a grab when `grab` (as a menu does, after the
    /// press that opened it), and returns its surface's protocol id.
    pub fn popup(&self, offset: (i32, i32), size: (i32, i32), grab: bool) -> u32 {
        let surface = self.compositor.create_surface(&self.qh, ());
        let xdg = self.wm_base.get_xdg_surface(&surface, &self.qh, ());
        let positioner = self.wm_base.create_positioner(&self.qh, ());
        positioner.set_size(size.0, size.1);
        positioner.set_anchor_rect(offset.0, offset.1, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::TopLeft);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        // The reading thread draws it at its first configure.
        lock(&self.seen)
            .popups
            .push((xdg.id().protocol_id(), surface.clone(), size));
        let popup = xdg.get_popup(Some(&self.main_xdg), &positioner, &self.qh, ());
        if grab {
            let serial = lock(&self.seen)
                .button_serial
                .expect("a press before a grabbing popup");
            popup.grab(&self.seat, serial);
        }
        surface.commit();
        let _ = self.conn.flush();
        surface.id().protocol_id()
    }

    /// The main surface's protocol id.
    pub fn main_surface(&self) -> u32 {
        self.main.id().protocol_id()
    }

    /// Asks for a frame callback on the main surface and commits; the
    /// callback's answer counts in [`Seen::frames`].
    pub fn frame(&self) {
        let _callback = self.main.frame(&self.qh, Arc::clone(&self.seen));
        self.main.commit();
        let _ = self.conn.flush();
    }

    /// The text of the selection on offer, read through a pipe.
    pub fn paste(&self) -> Option<String> {
        let (offer, types) = lock(&self.seen).selection.clone()?;
        let mime = types.iter().find(|t| t.starts_with("text/plain"))?.clone();
        let (mut reader, writer) = std::io::pipe().expect("a pipe");
        offer.receive(mime, writer.as_fd());
        drop(writer);
        let _ = self.conn.flush();
        let mut text = String::new();
        reader.read_to_string(&mut text).ok()?;
        Some(text)
    }

    /// Offers `text` as the selection, with the serial of the keyboard focus.
    pub fn copy(&self, text: &str) {
        let serial = lock(&self.seen)
            .keyboard_serial
            .expect("the client has the keyboard");
        lock(&self.seen).offering = Some(text.to_owned());
        let source = self.data_device_manager.create_data_source(&self.qh, ());
        source.offer("text/plain;charset=utf-8".to_owned());
        self.data_device.set_selection(Some(&source), serial);
        let _ = self.conn.flush();
    }

    /// Waits until the compositor has sent events the paused client has not
    /// read yet.
    pub fn wait_unread(&self) {
        let backend = self.conn.backend();
        let fd = backend.poll_fd();
        let mut fds = [rustix::event::PollFd::new(
            &fd,
            rustix::event::PollFlags::IN,
        )];
        let timeout = rustix::time::Timespec {
            tv_sec: 10,
            tv_nsec: 0,
        };
        let ready = rustix::event::poll(&mut fds, Some(&timeout)).unwrap_or(0);
        assert!(ready > 0, "the compositor sent nothing in 10 s");
    }

    /// Stops reading the connection (`true`), as a stopped process does, or
    /// reads it again.
    pub fn pause(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    /// Waits until `check` holds for what the client saw.
    pub fn wait(&self, what: &str, mut check: impl FnMut(&Seen) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !check(&lock(&self.seen)) {
            assert!(Instant::now() < deadline, "the client never saw {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A round trip to the compositor: everything it sent before this
    /// answer has been read once it returns.
    pub fn round_trip(&self) {
        let done = Arc::new(AtomicBool::new(false));
        let callback = self.conn.display().sync(&self.qh, done.clone());
        let _ = self.conn.flush();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "no answer to a round trip");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(callback);
    }
}

impl Drop for RawClient {
    /// Stops the reading thread, which closes the connection.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl State {
    /// Draws the grid over the window geometry of `shown`, its shadow grey
    /// around it, into a new buffer, and commits.
    fn draw(&self, qh: &QueueHandle<State>, shown: &Shown) {
        // A picture drawn after the events read so far, a press included.
        lock(&self.seen).focusing = false;
        let (inner_w, inner_h) = (shown.size.0.max(1), shown.size.1.max(1));
        let shadow = shown.shadow;
        let (width, height) = (inner_w + 2 * shadow, inner_h + 2 * shadow);
        let grid = draw_grid(Size::new(inner_w as u32, inner_h as u32));
        let mut pixels = vec![0x80u8; (width * height * 4) as usize];
        for row in 0..inner_h {
            let from = (row * inner_w * 4) as usize;
            let to = (((row + shadow) * width + shadow) * 4) as usize;
            pixels[to..to + (inner_w * 4) as usize]
                .copy_from_slice(&grid[from..from + (inner_w * 4) as usize]);
        }
        let fd =
            rustix::fs::memfd_create("acme-raw", rustix::fs::MemfdFlags::CLOEXEC).expect("memfd");
        let mut file = std::fs::File::from(fd);
        file.write_all(&pixels).expect("writes the pixels");
        let pool = self
            .shm
            .create_pool(file.as_fd(), pixels.len() as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            wl_shm::Format::Argb8888,
            qh,
            (),
        );
        pool.destroy();
        if shadow > 0 {
            shown
                .xdg
                .set_window_geometry(shadow, shadow, inner_w, inner_h);
        }
        shown.surface.attach(Some(&buffer), 0, 0);
        shown.surface.damage_buffer(0, 0, width, height);
        shown.surface.commit();
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    /// Acknowledges a configure and draws at the size it gave.
    fn event(
        state: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            let id = xdg.id().protocol_id();
            let pending = {
                let mut seen = lock(&state.seen);
                seen.popups
                    .iter()
                    .position(|(at, _, _)| *at == id)
                    .map(|at| seen.popups.remove(at))
            };
            if let Some((_, surface, size)) = pending {
                let xdg = xdg.clone();
                state.shown.insert(
                    id,
                    Shown {
                        surface,
                        xdg,
                        size,
                        shadow: 0,
                    },
                );
            }
            if let Some(shown) = state.shown.get(&id) {
                state.draw(qh, shown);
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    /// Takes the size the compositor asks for, 0 leaving it to the client.
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event
            && width > 0
            && height > 0
            && let Some(shown) = state.shown.get_mut(&state.main)
        {
            shown.size = (width, height);
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    /// Answers pings.
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    /// Takes the keyboard, whose enter serial sets the selection.
    fn event(
        _: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            if capabilities.contains(wl_seat::Capability::Keyboard) {
                seat.get_keyboard(qh, ());
            }
            if capabilities.contains(wl_seat::Capability::Pointer) {
                seat.get_pointer(qh, ());
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    /// Records the enter serial, which surface has the keyboard, and the
    /// keys pressed.
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut seen = lock(&state.seen);
        match event {
            wl_keyboard::Event::Enter {
                serial, surface, ..
            } => {
                seen.keyboard_serial = Some(serial);
                seen.keyboard_focus = Some(surface.id().protocol_id());
            }
            wl_keyboard::Event::Leave { .. } => seen.keyboard_focus = None,
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                let focus = seen.keyboard_focus;
                seen.keys.push((focus, key));
                let drawn = !seen.focusing;
                seen.keys_after_draw.push(drawn);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    /// Records where presses land, in surface coordinates.
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut seen = lock(&state.seen);
        match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            }
            | wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => seen.pointer = (surface_x, surface_y),
            wl_pointer::Event::Button {
                serial,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                let at = seen.pointer;
                seen.pressed.push(at);
                seen.button_serial = Some(serial);
                seen.focusing = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    /// Keeps the selection on offer.
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Selection { id } = event {
            let mut seen = lock(&state.seen);
            seen.selections += usize::from(id.is_some());
            seen.selection = id.map(|offer| {
                let types = seen
                    .offers
                    .remove(&offer.id().protocol_id())
                    .unwrap_or_default();
                (offer, types)
            });
        }
    }

    wayland_client::event_created_child!(State, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for State {
    /// Collects the offer's types.
    fn event(
        state: &mut Self,
        offer: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            lock(&state.seen)
                .offers
                .entry(offer.id().protocol_id())
                .or_default()
                .push(mime_type);
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for State {
    /// Writes the offered text when the compositor reads it.
    fn event(
        state: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_source::Event::Send { fd, .. } = event {
            let text = lock(&state.seen).offering.clone().unwrap_or_default();
            let mut file = std::fs::File::from(fd);
            let _ = file.write_all(text.as_bytes());
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for State {
    /// A round trip's answer.
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            done.store(true, Ordering::SeqCst);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Arc<Mutex<Seen>>> for State {
    /// A frame callback's answer.
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        seen: &Arc<Mutex<Seen>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            lock(seen).frames += 1;
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, ()> for State {
    /// Counts popups the compositor dismissed.
    fn event(
        state: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::PopupDone = event {
            lock(&state.seen).popups_done += 1;
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    /// Globals are bound once at the start.
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(State: ignore xdg_positioner::XdgPositioner);
