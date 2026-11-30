//! Input, resizes, focus, the clipboard and the cursor, as the compositor
//! delivers them: through the seat, as ordinary Wayland events. Nothing is
//! injected anywhere else.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use devlanes_gui_host::{Command, Event};
use devlanes_gui_proto::{
    Cursor, CursorImage, CursorShape, Edge, KeyCode, MoveResize, Point, Pointer, Size, Wheel,
    WheelUnit, WindowId,
};
use smithay::backend::allocator::Fourcc;
use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
use smithay::desktop::utils::bbox_from_surface_tree;
use smithay::input::keyboard::{FilterResult, KeyboardTarget, Keycode};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, CursorImageSurfaceData, MotionEvent,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Rectangle, SERIAL_COUNTER, Transform};
use smithay::wayland::compositor::with_states;
use smithay::wayland::selection::data_device::set_data_device_selection;
use smithay::xwayland::xwm::ResizeEdge as X11ResizeEdge;

use crate::clipboard::{Selection, TEXT_TYPES};
use crate::keys::{self, XKB_OFFSET};
use crate::state::{PRESS_SETTLE, RESIZE_WAIT, State};
use crate::windows::{PendingResize, Shell};

/// The pixels a notched wheel's line scrolls, as libinput reports it.
const LINE_PIXELS: f64 = 15.0;

/// The largest cursor picture sent.
const MAX_CURSOR: i32 = devlanes_gui_proto::MAX_CURSOR_SIDE as i32;

impl State {
    /// Moves the pointer to `pointer.position` in its window and presses
    /// and releases what changed. A press focuses its window, dismisses
    /// popups outside it, and makes the input after it wait until the app
    /// drew once ([`PRESS_SETTLE`] at most).
    pub(crate) fn pointer(&mut self, pointer: Pointer) {
        let Some(handle) = self.seat.get_pointer() else {
            return;
        };
        let index = self.index_of(pointer.window);
        let location = match index {
            Some(index) => {
                self.touch(index);
                let at = smithay::utils::Point::<i32, smithay::utils::Logical>::from((
                    pointer.position.x,
                    pointer.position.y,
                ));
                (self.origin(index) + at).to_f64()
            }
            // A release can name a window that is gone; it still ends the press.
            None => handle.current_location(),
        };
        let under = index.and_then(|index| self.under(index, pointer.position));
        self.pointer_at = Some((pointer.window, pointer.position));
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.now_ms();
        handle.motion(
            self,
            under.clone(),
            &MotionEvent {
                location,
                serial,
                time,
            },
        );
        let pressed = pointer.buttons.pressed_since(self.buttons);
        let released = self.buttons.pressed_since(pointer.buttons);
        let press_in = index.filter(|_| !pressed.is_empty());
        if let Some(index) = press_in {
            self.pressed(index);
        }
        for (button, code) in keys::BUTTONS {
            let state = if pressed.contains(button) {
                ButtonState::Pressed
            } else if released.contains(button) {
                ButtonState::Released
            } else {
                continue;
            };
            handle.button(
                self,
                &ButtonEvent {
                    button: code,
                    state,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
        }
        self.buttons = pointer.buttons;
        handle.frame(self);
        if let Some(index) = press_in {
            let client = under
                .as_ref()
                .and_then(|(surface, _)| surface.client())
                .map(|client| client.id());
            // After the press's events, so the app acknowledges it only once
            // it read the press: see `Settle`.
            let after = match &self.windows[index].shell {
                Shell::Toplevel(window) => window
                    .toplevel()
                    .map(|toplevel| (toplevel.wl_surface().clone(), toplevel.send_configure())),
                _ => None,
            };
            self.settle = Some(crate::state::Settle {
                client,
                until: Instant::now() + PRESS_SETTLE,
                after,
            });
        }
    }

    /// A press in window `index`: popups that are neither it nor one of its
    /// parents close, as a click outside a menu closes it on a desktop, and
    /// a main window takes the keyboard.
    fn pressed(&mut self, index: usize) {
        let mut keep = HashSet::new();
        let mut at = Some(self.windows[index].id);
        while let Some(id) = at {
            if !keep.insert(id) {
                break;
            }
            at = self.index_of(id).and_then(|i| self.windows[i].parent);
        }
        // Newest first, so a submenu closes before its menu.
        let mut dismiss: Vec<_> = self
            .windows
            .iter()
            .filter(|w| !keep.contains(&w.id))
            .filter_map(|w| match &w.shell {
                Shell::Popup(popup) => Some((w.id, popup.clone())),
                _ => None,
            })
            .collect();
        dismiss.sort_by_key(|(id, _)| std::cmp::Reverse(id.0));
        for (_, popup) in dismiss {
            popup.send_popup_done();
        }
        if !self.windows[index].is_popup() {
            self.focus(Some(index));
        }
    }

    /// The pointer left `window` with no button held.
    pub(crate) fn pointer_left(&mut self, window: WindowId) {
        let Some(handle) = self.seat.get_pointer() else {
            return;
        };
        if self.pointer_at.is_some_and(|(at, _)| at != window) {
            return;
        }
        let location = handle.current_location();
        handle.motion(
            self,
            None,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time: self.now_ms(),
            },
        );
        handle.frame(self);
    }

    /// Scrolls at the wheel's position: lines as a notched wheel, pixels as
    /// a touchpad.
    pub(crate) fn wheel(&mut self, wheel: Wheel) {
        self.pointer(Pointer {
            window: wheel.window,
            position: wheel.position,
            buttons: self.buttons,
            screen_delta: None,
        });
        let Some(handle) = self.seat.get_pointer() else {
            return;
        };
        let mut frame = AxisFrame::new(self.now_ms());
        for (axis, delta) in [
            (Axis::Horizontal, f64::from(wheel.delta_x)),
            (Axis::Vertical, f64::from(wheel.delta_y)),
        ] {
            if delta == 0.0 {
                continue;
            }
            frame = match wheel.unit {
                WheelUnit::Lines => frame
                    .source(AxisSource::Wheel)
                    .value(axis, delta * LINE_PIXELS)
                    .v120(axis, (delta * 120.0).round() as i32),
                WheelUnit::Pixels => frame.source(AxisSource::Finger).value(axis, delta),
            };
        }
        handle.axis(self, frame);
        handle.frame(self);
    }

    /// Gives the keyboard to `window` when it is a main window that does not
    /// have it, as the window a viewer types into. A menu of that window that
    /// holds the keyboard keeps it: viewers send keys with the id of their
    /// focused local window, which is the menu's main window.
    fn keyboard_to(&mut self, window: WindowId) {
        let Some(index) = self.index_of(window) else {
            return;
        };
        self.touch(index);
        if self.windows[index].is_popup() || self.menu_of_has_keyboard(window) {
            return;
        }
        let focused = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus());
        if !self.windows[index].has_keyboard(focused.as_ref()) {
            self.focus(Some(index));
        }
    }

    /// Whether the keyboard is held by a popup whose chain of parents reaches
    /// `window`.
    fn menu_of_has_keyboard(&self, window: WindowId) -> bool {
        let focused = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus());
        let Some(holder) = self
            .windows
            .iter()
            .find(|w| w.is_popup() && w.has_keyboard(focused.as_ref()))
        else {
            return false;
        };
        let mut at = holder.parent;
        let mut steps = 0;
        while let Some(id) = at {
            if id == window {
                return true;
            }
            steps += 1;
            if steps > self.windows.len() {
                return false;
            }
            at = self.index_of(id).and_then(|i| self.windows[i].parent);
        }
        false
    }

    /// A physical key down or up, through the seat's US keymap.
    pub(crate) fn key(&mut self, window: WindowId, code: KeyCode, down: bool) {
        let Some(evdev) = keys::evdev(code) else {
            tracing::debug!(?code, "a key without a Linux code");
            return;
        };
        if down {
            self.keyboard_to(window);
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let state = if down {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let time = self.now_ms();
        keyboard.input::<(), _>(
            self,
            Keycode::new(evdev + XKB_OFFSET),
            state,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }

    /// Types `text` exactly as given, whatever the viewer holds: see
    /// [`crate::typing`]. One keymap goes out per loop turn: what needs
    /// another waits at the head of the deferred commands for the next turn,
    /// or until the spare keys an X11 app may still be reading are free, so
    /// a long text never holds up the loop and keeps its place in order.
    pub(crate) fn text(&mut self, window: WindowId, text: &str) {
        self.keyboard_to(window);
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let Some(focus) = keyboard.current_focus() else {
            return;
        };
        let held: HashSet<u32> = keyboard
            .pressed_keys()
            .iter()
            .map(|code| code.raw())
            .collect();
        let mut told = keyboard.modifier_state();
        let to_x11 = matches!(focus, crate::focus::KeyboardFocus::X11(_));
        let mut rest = text;
        let mut keymaps = 0;
        while !rest.is_empty() {
            let now = Instant::now();
            let snapshot = self.typist.snapshot();
            let step = self.typist.plan(rest, &held, now, to_x11);
            if step.keymap.is_some() && keymaps > 0 {
                self.typist.restore(snapshot);
                self.deferred.push_front(Command::Text {
                    window,
                    text: rest.to_owned(),
                });
                self.yielded = Some(now);
                break;
            }
            if let Some(keymap) = step.keymap {
                if let Err(error) = keyboard.set_keymap_from_string(self, keymap) {
                    tracing::warn!(?error, "a keymap for typed text does not compile");
                    self.typist.restore(snapshot);
                    rest = &rest[step.consumed..];
                    continue;
                }
                keymaps += 1;
                // The new keymap went out with the modifiers the viewer holds.
                told = keyboard.modifier_state();
            }
            rest = &rest[step.consumed..];
            for tap in step.taps {
                let wanted = self.typist.modifiers(tap);
                if wanted.serialized != told.serialized {
                    focus.modifiers(
                        &self.seat.clone(),
                        self,
                        wanted,
                        SERIAL_COUNTER.next_serial(),
                    );
                    told = wanted;
                }
                let time = self.now_ms();
                for state in [KeyState::Pressed, KeyState::Released] {
                    keyboard.input::<(), _>(
                        self,
                        Keycode::new(tap.code),
                        state,
                        SERIAL_COUNTER.next_serial(),
                        time,
                        |_, _, _| FilterResult::Forward,
                    );
                }
            }
            // The next characters need a spare key an X11 app may still read
            // with its old character: they wait until it is free.
            if let Some(until) = step.wait_until
                && !rest.is_empty()
            {
                self.deferred.push_front(Command::Text {
                    window,
                    text: rest.to_owned(),
                });
                self.yielded = Some(until);
                break;
            }
        }
        let held_mods = keyboard.modifier_state();
        if told.serialized != held_mods.serialized {
            focus.modifiers(
                &self.seat.clone(),
                self,
                held_mods,
                SERIAL_COUNTER.next_serial(),
            );
        }
    }

    /// Asks the app for `size`, answered with one `Resized` once it applied
    /// it, at once when nothing changes, and after [`RESIZE_WAIT`] at the
    /// latest.
    pub(crate) fn resize(&mut self, window: WindowId, size: Size, id: u64) {
        let Some(index) = self.index_of(window) else {
            self.emit(Event::Resized {
                window,
                answers: Some(id),
            });
            return;
        };
        self.touch(index);
        let wanted = smithay::utils::Size::from((size.width as i32, size.height as i32));
        let serial = match &self.windows[index].shell {
            Shell::Toplevel(inner) => match (inner.toplevel(), inner.x11_surface()) {
                (Some(toplevel), _) => {
                    toplevel.with_pending_state(|state| state.size = Some(wanted));
                    // Nothing to send when the size is the one it has.
                    toplevel.send_pending_configure().map(Some)
                }
                (None, Some(x11)) => {
                    let at = x11.geometry().loc;
                    match x11.configure(Rectangle::new(at, wanted)) {
                        Ok(()) => Some(None),
                        Err(_) => None,
                    }
                }
                (None, None) => None,
            },
            // Popups take the size their app gives them.
            Shell::Popup(_) | Shell::X11Popup(_) => None,
        };
        match serial {
            Some(serial) => self.windows[index].resizes.push(PendingResize {
                id,
                serial,
                notified: false,
                drawn: false,
                deadline: Instant::now() + RESIZE_WAIT,
            }),
            None => self.emit(Event::Resized {
                window,
                answers: Some(id),
            }),
        }
    }

    /// Asks the app to close `window`; a popup is dismissed.
    pub(crate) fn close(&mut self, window: WindowId) {
        let Some(index) = self.index_of(window) else {
            return;
        };
        match &self.windows[index].shell {
            Shell::Toplevel(inner) => {
                if let Some(toplevel) = inner.toplevel() {
                    toplevel.send_close();
                } else if let Some(x11) = inner.x11_surface()
                    && let Err(error) = x11.close()
                {
                    tracing::debug!(%error, "closing an X11 window failed");
                }
            }
            Shell::Popup(popup) => popup.send_popup_done(),
            Shell::X11Popup(_) => {}
        }
    }

    /// A viewer's window of `window` gained or lost focus.
    pub(crate) fn focus_command(&mut self, window: WindowId, focused: bool) {
        let Some(index) = self.index_of(window) else {
            return;
        };
        if self.windows[index].is_popup() {
            return;
        }
        if focused {
            if !self.menu_of_has_keyboard(window) {
                self.focus(Some(index));
            }
            return;
        }
        let current = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus());
        if self.windows[index].has_keyboard(current.as_ref()) {
            self.focus(None);
        }
    }

    /// Gives the keyboard to the main window at `index`, or to nobody, and
    /// marks only that window active.
    pub(crate) fn focus(&mut self, index: Option<usize>) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let target = index.and_then(|index| self.windows[index].keyboard_target());
        for (at, window) in self.windows.iter().enumerate() {
            let Shell::Toplevel(inner) = &window.shell else {
                continue;
            };
            let active = Some(at) == index;
            if inner.set_activated(active)
                && let Some(toplevel) = inner.toplevel()
            {
                toplevel.send_pending_configure();
            }
            if let Some(x11) = inner.x11_surface() {
                // Only matters to the X server's idea of focus; harmless when it fails.
                let _ = x11.set_activated(active);
                if active && let Some(xwm) = self.xwm.as_mut() {
                    let _ = xwm.raise_window(x11);
                }
            }
        }
        keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
    }

    /// Offers `text` as the clipboard to Wayland and X11 apps.
    pub(crate) fn set_clipboard(&mut self, text: String) {
        let mimes: Vec<String> = TEXT_TYPES.iter().map(|mime| (*mime).to_owned()).collect();
        set_data_device_selection(
            &self.dh,
            &self.seat,
            mimes.clone(),
            Selection::Host(Arc::from(text)),
        );
        self.wayland_selection = None;
        if let Some(xwm) = self.xwm.as_mut() {
            crate::xwayland::offer_selection(xwm, Some(mimes));
        }
    }

    /// The app started an interactive move (`edge` none) or resize of the
    /// window whose surface is `surface`, from where the pointer last was.
    pub(crate) fn move_resize(&mut self, surface: &WlSurface, edge: Option<Edge>) {
        let Some(index) = self.index_of_surface(surface) else {
            return;
        };
        let window = self.windows[index].id;
        if self.windows[index].announced.is_none() {
            return;
        }
        let grab = match self.pointer_at {
            Some((at, position)) if at == window => position,
            _ => Point::default(),
        };
        self.emit(Event::MoveResizeStarted(MoveResize { window, edge, grab }));
    }

    /// The surface the app's cursor is drawn from, when it set one.
    pub(crate) fn cursor_surface(&self) -> Option<WlSurface> {
        match &self.cursor.status {
            Some(CursorImageStatus::Surface(surface)) => Some(surface.clone()),
            _ => None,
        }
    }

    /// Records the cursor the app set; it is sent at the next tick.
    pub(crate) fn set_cursor(&mut self, status: CursorImageStatus) {
        self.cursor.status = Some(status);
        self.cursor.dirty = true;
    }

    /// Tells the host the cursor of the window the pointer is over.
    pub(crate) fn send_cursor(&mut self) {
        let Some((window, _)) = self.pointer_at else {
            return;
        };
        let shape = match self.cursor.status.clone() {
            None => return,
            Some(CursorImageStatus::Hidden) => CursorShape::Hidden,
            Some(CursorImageStatus::Named(icon)) => named_cursor(icon),
            Some(CursorImageStatus::Surface(surface)) => match self.cursor_picture(&surface) {
                Some(image) => CursorShape::Image(image),
                None => return,
            },
        };
        self.emit(Event::Cursor(Cursor {
            window,
            shape,
            position: None,
        }));
    }

    /// The picture of a cursor surface, with its hotspot.
    fn cursor_picture(&mut self, surface: &WlSurface) -> Option<CursorImage> {
        let bbox = bbox_from_surface_tree(surface, (0, 0));
        let size = bbox.size;
        if size.w <= 0 || size.h <= 0 || size.w > MAX_CURSOR || size.h > MAX_CURSOR {
            return None;
        }
        let hotspot = with_states(surface, |states| {
            states
                .data_map
                .get::<CursorImageSurfaceData>()
                .and_then(|data| data.lock().ok().map(|data| data.hotspot))
                .unwrap_or_default()
        });
        let physical = size.to_physical(1);
        let mut image = self
            .renderer
            .create_buffer(Fourcc::Argb8888, (size.w, size.h).into())
            .ok()?;
        let elements: Vec<WaylandSurfaceRenderElement<PixmanRenderer>> =
            render_elements_from_surface_tree(
                &mut self.renderer,
                surface,
                smithay::utils::Point::<i32, smithay::utils::Physical>::from((
                    -bbox.loc.x,
                    -bbox.loc.y,
                )),
                1.0,
                1.0,
                Kind::Cursor,
            );
        let mut tracker = OutputDamageTracker::new(physical, 1.0, Transform::Normal);
        let mut framebuffer = self.renderer.bind(&mut image).ok()?;
        tracker
            .render_output(&mut self.renderer, &mut framebuffer, 0, &elements, [0.0; 4])
            .ok()?;
        let mapping = self
            .renderer
            .copy_framebuffer(
                &framebuffer,
                Rectangle::from_size((size.w, size.h).into()),
                Fourcc::Argb8888,
            )
            .ok()?;
        let pixels = self.renderer.map_texture(&mapping).ok()?.to_vec();
        Some(CursorImage {
            size: Size::new(size.w as u32, size.h as u32),
            hotspot: Point::new(hotspot.x - bbox.loc.x, hotspot.y - bbox.loc.y),
            pixels: pixels.into(),
        })
    }

    /// The mapping of Wayland resize edges, `None` for none.
    pub(crate) fn xdg_edge(edge: xdg_toplevel::ResizeEdge) -> Option<Edge> {
        Some(match edge {
            xdg_toplevel::ResizeEdge::Top => Edge::Top,
            xdg_toplevel::ResizeEdge::Bottom => Edge::Bottom,
            xdg_toplevel::ResizeEdge::Left => Edge::Left,
            xdg_toplevel::ResizeEdge::Right => Edge::Right,
            xdg_toplevel::ResizeEdge::TopLeft => Edge::TopLeft,
            xdg_toplevel::ResizeEdge::TopRight => Edge::TopRight,
            xdg_toplevel::ResizeEdge::BottomLeft => Edge::BottomLeft,
            xdg_toplevel::ResizeEdge::BottomRight => Edge::BottomRight,
            _ => return None,
        })
    }

    /// The mapping of X11 resize edges.
    pub(crate) fn x11_edge(edge: X11ResizeEdge) -> Edge {
        match edge {
            X11ResizeEdge::Top => Edge::Top,
            X11ResizeEdge::Bottom => Edge::Bottom,
            X11ResizeEdge::Left => Edge::Left,
            X11ResizeEdge::Right => Edge::Right,
            X11ResizeEdge::TopLeft => Edge::TopLeft,
            X11ResizeEdge::TopRight => Edge::TopRight,
            X11ResizeEdge::BottomLeft => Edge::BottomLeft,
            X11ResizeEdge::BottomRight => Edge::BottomRight,
        }
    }
}

/// The protocol's name for a cursor the app named, the arrow for any the
/// protocol has no name for.
fn named_cursor(icon: CursorIcon) -> CursorShape {
    match icon {
        CursorIcon::Pointer => CursorShape::Pointer,
        CursorIcon::Text | CursorIcon::VerticalText => CursorShape::Text,
        CursorIcon::Crosshair | CursorIcon::Cell => CursorShape::Crosshair,
        CursorIcon::Move | CursorIcon::AllScroll => CursorShape::Move,
        CursorIcon::Grab => CursorShape::Grab,
        CursorIcon::Grabbing => CursorShape::Grabbing,
        CursorIcon::NotAllowed | CursorIcon::NoDrop => CursorShape::NotAllowed,
        CursorIcon::Wait => CursorShape::Wait,
        CursorIcon::Progress => CursorShape::Progress,
        CursorIcon::Help => CursorShape::Help,
        CursorIcon::EwResize | CursorIcon::EResize | CursorIcon::WResize => CursorShape::EwResize,
        CursorIcon::NsResize | CursorIcon::NResize | CursorIcon::SResize => CursorShape::NsResize,
        CursorIcon::NeswResize | CursorIcon::NeResize | CursorIcon::SwResize => {
            CursorShape::NeswResize
        }
        CursorIcon::NwseResize | CursorIcon::NwResize | CursorIcon::SeResize => {
            CursorShape::NwseResize
        }
        CursorIcon::ColResize => CursorShape::ColResize,
        CursorIcon::RowResize => CursorShape::RowResize,
        _ => CursorShape::Default,
    }
}
