//! Smithay's handler traits for [`State`]: what the compositor does when a
//! client or Xwayland asks for something.

use std::os::fd::OwnedFd;

use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::desktop::{PopupKind, Window, find_popup_root_surface, get_popup_toplevel_coords};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::{wl_buffer, wl_seat, wl_surface::WlSurface};
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Logical, Rectangle, Serial};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, get_parent, is_sync_subsurface,
};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
    clear_data_device_selection, current_data_device_selection_userdata,
    request_data_device_client_selection, set_data_device_focus, set_data_device_selection,
};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};
use smithay::wayland::shell::xdg::{
    Configure, PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::tablet_manager::TabletSeatHandler;
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::xwm::{Reorder, ResizeEdge as X11ResizeEdge, XwmId};
use smithay::xwayland::{X11Surface, X11Wm, XWaylandClientData, XwmHandler};
use smithay::{
    delegate_compositor, delegate_cursor_shape, delegate_data_device, delegate_output,
    delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xwayland_shell,
};

use crate::clipboard::{self, Selection};
use crate::focus::KeyboardFocus;
use crate::state::{ClientState, State};
use crate::windows::Shell;

impl CompositorHandler for State {
    /// The protocol's state.
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    /// A client's state, Xwayland's included.
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(state) = client.get_data::<XWaylandClientData>() {
            return &state.compositor_state;
        }
        match client.get_data::<ClientState>() {
            Some(state) => &state.compositor,
            // Every client is inserted with one of the two.
            None => unreachable!("a Wayland client without client data"),
        }
    }

    /// Takes the new buffer, answers a first commit with its configure, and
    /// marks the surface's window as changed.
    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            let window = self
                .space
                .elements()
                .find(|w| w.wl_surface().as_deref() == Some(&root))
                .cloned();
            if let Some(window) = window {
                window.on_commit();
                if let Some(toplevel) = window.toplevel()
                    && !toplevel.is_initial_configure_sent()
                {
                    toplevel.send_configure();
                }
            }
            self.popups.commit(surface);
            if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface)
                && !popup.is_initial_configure_sent()
                && let Err(error) = popup.send_configure()
            {
                tracing::debug!(%error, "a popup's first configure failed");
            }
            self.committed(&root);
        }
    }
}

impl BufferHandler for State {
    /// Buffers are imported at commit and need nothing when they go.
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for State {
    /// The protocol's state.
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

delegate_compositor!(State);
delegate_shm!(State);

impl State {
    /// Positions `popup` inside the output or its main window, whichever
    /// reaches further: each window is streamed by itself, so a window larger
    /// than the output keeps its menus over it instead of pushed onto the
    /// output's part.
    fn unconstrain(&self, popup: &PopupSurface) {
        let kind = PopupKind::Xdg(popup.clone());
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.wl_surface().as_deref() == Some(&root))
        else {
            return;
        };
        let Some(output) = self.space.output_geometry(&self.output) else {
            return;
        };
        let parent = get_popup_toplevel_coords(&kind);
        let mut target = output;
        target.loc -= parent;
        target.loc -= self
            .space
            .element_geometry(window)
            .map(|g| g.loc)
            .unwrap_or_default();
        let mut own = Rectangle::from_size(window.geometry().size);
        own.loc -= parent;
        let target = target.merge(own);
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

impl XdgShellHandler for State {
    /// The protocol's state.
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    /// A main window or dialog: tracked now, announced once it has a picture.
    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window = Window::new_wayland_window(surface);
        self.space.map_element(window.clone(), (0, 0), false);
        self.track(Shell::Toplevel(window), None);
    }

    /// A menu or dropdown: a window of its own whose parent is the window
    /// of its parent surface.
    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain(&surface);
        let parent = surface
            .get_parent_surface()
            .and_then(|parent| self.index_of_surface(&parent))
            .map(|index| self.windows[index].id);
        if let Err(error) = self.popups.track_popup(PopupKind::Xdg(surface.clone())) {
            tracing::debug!(?error, "a popup went before it was tracked");
            return;
        }
        self.track(Shell::Popup(surface), parent);
    }

    /// The app asked to be moved: the viewer moves its local window.
    fn move_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, _serial: Serial) {
        self.move_resize(surface.wl_surface(), None);
    }

    /// The app asked to be resized from an edge: the viewer resizes its
    /// local window, and the size it ends at comes back as a resize.
    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        _serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        if let Some(edge) = State::xdg_edge(edges) {
            self.move_resize(surface.wl_surface(), Some(edge));
        }
    }

    /// A popup wants the keyboard while it is open.
    fn grab(&mut self, surface: PopupSurface, _seat: wl_seat::WlSeat, serial: Serial) {
        if let Some(keyboard) = self.seat.get_keyboard() {
            let focus = KeyboardFocus::Wayland(surface.wl_surface().clone());
            keyboard.set_focus(self, Some(focus), serial);
        }
    }

    /// Places a popup again where the app now wants it.
    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain(&surface);
        surface.send_repositioned(token);
    }

    /// Records which configure the app acknowledged, so a resize is answered
    /// once a commit applies it.
    fn ack_configure(&mut self, surface: WlSurface, configure: Configure) {
        if let Configure::Toplevel(configure) = configure {
            self.acked.insert(surface, configure.serial);
        }
    }

    /// The window and its pending answers go.
    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel() == Some(&surface))
            .cloned();
        if let Some(window) = window {
            self.space.unmap_elem(&window);
        }
        self.acked.remove(surface.wl_surface());
        if let Some(index) = self.index_of_surface(surface.wl_surface()) {
            self.untrack(index);
        }
    }

    /// The popup goes, and a main window it held the keyboard for gets it back.
    fn popup_destroyed(&mut self, surface: PopupSurface) {
        let Some(index) = self.index_of_surface(surface.wl_surface()) else {
            return;
        };
        let parent = self.windows[index].parent;
        self.untrack(index);
        let had_keyboard = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus())
            .is_some_and(|focus| focus.is(surface.wl_surface()));
        if had_keyboard {
            let parent = parent.and_then(|parent| self.index_of(parent));
            self.focus(parent);
        }
    }

    /// Titles go to the viewers.
    fn title_changed(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self.index_of_surface(surface.wl_surface()) {
            self.refresh(index);
        }
    }

    /// App ids go to the viewers.
    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self.index_of_surface(surface.wl_surface()) {
            self.refresh(index);
        }
    }

    /// A dialog's parent goes to the viewers.
    fn parent_changed(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self.index_of_surface(surface.wl_surface()) {
            self.refresh(index);
        }
    }
}

delegate_xdg_shell!(State);

impl SeatHandler for State {
    type KeyboardFocus = KeyboardFocus;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    /// The seat's state.
    fn seat_state(&mut self) -> &mut SeatState<State> {
        &mut self.seat_state
    }

    /// The app's cursor, for the viewers.
    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.set_cursor(image);
    }

    /// The clipboard follows the keyboard, as Wayland wants.
    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&KeyboardFocus>) {
        let client = focused
            .and_then(|focus| focus.wl_surface())
            .and_then(|surface| self.dh.get_client(surface.id()).ok());
        set_data_device_focus(&self.dh, seat, client);
    }
}

impl TabletSeatHandler for State {}

delegate_seat!(State);
delegate_cursor_shape!(State);

impl SelectionHandler for State {
    type SelectionUserData = Selection;

    /// A Wayland app copied text: viewers get it, and so do X11 apps.
    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        seat: Seat<Self>,
    ) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        let mimes = source.map(|source| source.mime_types());
        // Kept for an Xwayland that comes up (again) later.
        self.wayland_selection = mimes.clone();
        if let Some(xwm) = self.xwm.as_mut() {
            crate::xwayland::offer_selection(xwm, mimes.clone());
        }
        let Some(mime) = mimes.as_deref().and_then(clipboard::text_type) else {
            return;
        };
        // The seat takes the new selection after this call returns, so it is
        // read on the loop's next turn; asked now, the old one would answer.
        self.handle.insert_idle(move |state| {
            let (fd, reader) = match clipboard::pipe() {
                Ok(pipe) => pipe,
                Err(error) => {
                    tracing::warn!(%error, "cannot read an app's clipboard");
                    return;
                }
            };
            match request_data_device_client_selection(&seat, mime, fd) {
                Ok(()) => clipboard::report(reader, state.clipboard.clone()),
                Err(error) => tracing::debug!(?error, "cannot read an app's clipboard"),
            }
        });
    }

    /// A Wayland app pastes what the compositor offered: a viewer's text,
    /// or an X11 app's, which Xwayland's window manager hands over.
    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        user_data: &Selection,
    ) {
        match user_data {
            Selection::Host(text) => clipboard::write_from(text.clone(), fd),
            Selection::X11 => {
                let handle = self.handle.clone();
                if let Some(xwm) = self.xwm.as_mut()
                    && let Err(error) = xwm.send_selection(ty, mime_type, fd, handle)
                {
                    tracing::debug!(?error, "cannot read an X11 app's clipboard");
                }
            }
        }
    }
}

impl DataDeviceHandler for State {
    /// The protocol's state.
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}

impl ClientDndGrabHandler for State {}
impl ServerDndGrabHandler for State {}

delegate_data_device!(State);

impl OutputHandler for State {}
delegate_output!(State);

impl XWaylandShellHandler for State {
    /// The protocol's state.
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell
    }

    /// An X11 window got its surface, so it can be drawn and announced.
    fn surface_associated(&mut self, _xwm: XwmId, _surface: WlSurface, window: X11Surface) {
        if let Some(index) = self.windows.iter().position(|w| match &w.shell {
            Shell::Toplevel(inner) => inner.x11_surface() == Some(&window),
            Shell::X11Popup(x11) => x11 == &window,
            Shell::Popup(_) => false,
        }) {
            self.windows[index].dirty = true;
            self.refresh(index);
        }
    }
}

delegate_xwayland_shell!(State);

impl State {
    /// The index of the window of `x11`.
    fn index_of_x11(&self, x11: &X11Surface) -> Option<usize> {
        self.windows.iter().position(|w| match &w.shell {
            Shell::Toplevel(inner) => inner.x11_surface() == Some(x11),
            Shell::X11Popup(other) => other == x11,
            Shell::Popup(_) => false,
        })
    }
}

impl XwmHandler for State {
    /// The window manager; only called while it runs.
    fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm {
        // The running one, or one whose server exited and that Smithay still
        // finishes a transfer with; window managers are retired, never dropped.
        let running = self.xwm.as_ref().is_some_and(|wm| wm.id() == xwm);
        if running && let Some(wm) = self.xwm.as_mut() {
            return wm;
        }
        match self.xwayland.retired.iter_mut().find(|wm| wm.id() == xwm) {
            Some(wm) => wm,
            None => unreachable!("an X11 window manager event for one never started"),
        }
    }

    /// Xwayland exited: its windows go and it starts again.
    fn disconnected(&mut self, xwm: XwmId) {
        if self.xwm.as_ref().is_some_and(|wm| wm.id() == xwm) {
            self.xwayland_exited();
        }
    }

    /// Nothing until it asks to be mapped.
    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
    /// Nothing until it is mapped.
    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    /// Maps the window at the origin of the X screen, at the size it asked.
    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Err(error) = window.set_mapped(true) {
            tracing::debug!(?error, "mapping an X11 window failed");
            return;
        }
        let geometry = Rectangle::new((0, 0).into(), window.geometry().size);
        if let Err(error) = window.configure(geometry) {
            tracing::debug!(?error, "placing an X11 window failed");
        }
        let element = Window::new_x11_window(window);
        self.space.map_element(element.clone(), (0, 0), false);
        self.track(Shell::Toplevel(element), None);
    }

    /// A menu, tooltip or dropdown: a popup of the X11 window it belongs to.
    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let parent = self.x11_popup_parent(&window);
        self.track(Shell::X11Popup(window), parent);
    }

    /// The window goes away.
    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let element = self
            .space
            .elements()
            .find(|e| e.x11_surface() == Some(&window))
            .cloned();
        if let Some(element) = element {
            self.space.unmap_elem(&element);
        }
        if !window.is_override_redirect()
            && let Err(error) = window.set_mapped(false)
        {
            tracing::debug!(?error, "unmapping an X11 window failed");
        }
        if let Some(index) = self.index_of_x11(&window) {
            self.untrack(index);
        }
    }

    /// The window is gone for good.
    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(index) = self.index_of_x11(&window) {
            self.untrack(index);
        }
    }

    /// The app wants another size; main windows stay at the origin.
    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let mut geometry = window.geometry();
        if window.is_override_redirect() {
            geometry.loc.x = x.unwrap_or(geometry.loc.x);
            geometry.loc.y = y.unwrap_or(geometry.loc.y);
        }
        if let Some(w) = w {
            geometry.size.w = w as i32;
        }
        if let Some(h) = h {
            geometry.size.h = h as i32;
        }
        if let Err(error) = window.configure(geometry) {
            tracing::debug!(?error, "configuring an X11 window failed");
        }
    }

    /// A popup moved or a window changed size: the viewers hear of it, and
    /// the resizes sent before are answered with the app's next commit.
    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        if let Some(index) = self.index_of_x11(&window) {
            for resize in &mut self.windows[index].resizes {
                resize.notified = true;
            }
            self.refresh(index);
        }
    }

    /// Titles and the like go to the viewers.
    fn property_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _property: smithay::xwayland::xwm::WmWindowProperty,
    ) {
        if let Some(index) = self.index_of_x11(&window) {
            self.refresh(index);
        }
    }

    /// An X11 app that draws its own frame asked to be resized.
    fn resize_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _button: u32,
        edge: X11ResizeEdge,
    ) {
        if let Some(surface) = window.wl_surface() {
            self.move_resize(&surface, Some(State::x11_edge(edge)));
        }
    }

    /// An X11 app that draws its own frame asked to be moved.
    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        if let Some(surface) = window.wl_surface() {
            self.move_resize(&surface, None);
        }
    }

    /// Any X11 app of the unit may read the clipboard, as on an X server of
    /// its own; the primary selection is not bridged. Smithay's default
    /// refuses every request, which an X11 app sees as an empty clipboard.
    fn allow_selection_access(&mut self, _xwm: XwmId, selection: SelectionTarget) -> bool {
        selection == SelectionTarget::Clipboard
    }

    /// An X11 app copied text: Wayland apps and viewers get it.
    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if selection != SelectionTarget::Clipboard {
            return;
        }
        let mime = clipboard::text_type(&mime_types);
        self.wayland_selection = None;
        set_data_device_selection(&self.dh, &self.seat, mime_types, Selection::X11);
        let Some(mime) = mime else {
            return;
        };
        let (fd, reader) = match clipboard::pipe() {
            Ok(pipe) => pipe,
            Err(error) => {
                tracing::warn!(%error, "cannot read an X11 app's clipboard");
                return;
            }
        };
        let handle = self.handle.clone();
        let Some(xwm) = self.xwm.as_mut() else {
            return;
        };
        match xwm.send_selection(selection, mime, fd, handle) {
            Ok(()) => clipboard::report(reader, self.clipboard.clone()),
            Err(error) => tracing::debug!(?error, "cannot read an X11 app's clipboard"),
        }
    }

    /// An X11 app pastes: a viewer's text, or a Wayland app's.
    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        if selection != SelectionTarget::Clipboard {
            return;
        }
        let ours = current_data_device_selection_userdata(&self.seat).map(|data| data.clone());
        match ours {
            Some(Selection::Host(text)) => clipboard::write_from(text, fd),
            // An X11 app's own selection is served by Xwayland itself.
            Some(Selection::X11) => {}
            None => {
                if let Err(error) = request_data_device_client_selection(&self.seat, mime_type, fd)
                {
                    tracing::debug!(
                        ?error,
                        "cannot hand a Wayland app's clipboard to an X11 app"
                    );
                }
            }
        }
    }

    /// The X11 app that owned the clipboard gave it up.
    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        if selection != SelectionTarget::Clipboard {
            return;
        }
        let ours = current_data_device_selection_userdata(&self.seat).map(|data| data.clone());
        if matches!(ours, Some(Selection::X11)) {
            clear_data_device_selection(&self.dh, &self.seat);
        }
    }
}

impl State {
    /// The main window an X11 popup belongs to: the one it is transient
    /// for, else the X11 window with the keyboard, else the newest X11 one.
    /// X11 menus rarely say whose they are.
    fn x11_popup_parent(&self, popup: &X11Surface) -> Option<devlanes_gui_proto::WindowId> {
        let x11_main = |w: &&crate::windows::Tracked| match &w.shell {
            Shell::Toplevel(inner) => inner.x11_surface().is_some(),
            _ => false,
        };
        if let Some(parent) = popup.is_transient_for()
            && let Some(window) = self.windows.iter().find(|w| match &w.shell {
                Shell::Toplevel(inner) => inner
                    .x11_surface()
                    .is_some_and(|x11| x11.window_id() == parent),
                _ => false,
            })
        {
            return Some(window.id);
        }
        let focused = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus());
        self.windows
            .iter()
            .filter(x11_main)
            .find(|w| w.has_keyboard(focused.as_ref()))
            .or_else(|| self.windows.iter().rev().find(x11_main))
            .map(|w| w.id)
    }
}
