//! The windows the host reports, and how each is drawn.
//!
//! A window here is what the protocol calls one: an xdg toplevel or an X11
//! window, and each popup (an xdg popup or an X11 override-redirect window,
//! such as a menu) on its own, so a menu past its parent's edge is whole.
//! Every coordinate is the window geometry's: the rectangle the app calls
//! its window, which leaves out the shadow GTK and Electron draw around it
//! (a positive offset into the surface) and takes in the title bar foot and
//! winit apps draw above their main surface (a negative one).

use std::time::Instant;

use devlanes_gui_proto::{LockState, Point, Size, WindowId, WindowInfo, WindowKind};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::desktop::Window;
use smithay::desktop::utils::bbox_from_surface_tree;
use smithay::reexports::pixman::Image;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Rectangle, Serial};
use smithay::wayland::compositor::with_states;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::xdg::{
    PopupSurface, SurfaceCachedState, XdgPopupSurfaceData, XdgToplevelSurfaceData,
};
use smithay::xwayland::X11Surface;

/// What a window is to the compositor.
#[derive(Debug, Clone)]
pub(crate) enum Shell {
    /// A main window or dialog: an xdg toplevel or a managed X11 window.
    Toplevel(Window),
    /// An xdg popup.
    Popup(PopupSurface),
    /// An X11 override-redirect window: a menu, tooltip or dropdown.
    X11Popup(X11Surface),
}

/// A resize waiting for the app to apply it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PendingResize {
    /// The host's id, echoed in `Resized`.
    pub id: u64,
    /// The configure that carries it; `None` for X11, applied with the first
    /// commit after the X server reports the window configured, which is the
    /// app's picture at the new size.
    pub serial: Option<Serial>,
    /// For X11: the X server reported the window configured since.
    pub notified: bool,
    /// For X11: the window committed after that.
    pub drawn: bool,
    /// When it is answered anyway, for an app that never commits.
    pub deadline: Instant,
}

/// The picture of a window, kept between frames so only damage is drawn.
pub(crate) struct Target {
    /// The window's pixels, A8R8G8B8.
    pub image: Image<'static, 'static>,
    /// What changed since the last draw.
    pub tracker: OutputDamageTracker,
    /// The size it was made for.
    pub size: smithay::utils::Size<i32, Physical>,
    /// The damage tracker's buffer age: 0 for a new image, then 1.
    pub age: usize,
}

impl std::fmt::Debug for Target {
    /// The size.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// One window the host knows.
#[derive(Debug)]
pub(crate) struct Tracked {
    /// Its id now; a window unmapped and mapped again gets a new one.
    pub id: WindowId,
    /// The surface behind it.
    pub shell: Shell,
    /// For a popup, the window it belongs to.
    pub parent: Option<WindowId>,
    /// What the host was last told, once the window has a picture.
    pub announced: Option<WindowInfo>,
    /// Something in it committed since it was last drawn.
    pub dirty: bool,
    /// Someone watches it, so it is drawn as it changes.
    pub watched: bool,
    /// Its picture.
    pub target: Option<Target>,
    /// Resizes the app has not applied yet, oldest first.
    pub resizes: Vec<PendingResize>,
    /// Frame requests and when they are answered at the latest.
    pub requests: Vec<(u64, Instant)>,
    /// When input or a configure last went to it.
    pub touched: Option<Instant>,
    /// When its surfaces last got frame callbacks.
    pub last_callbacks: Option<Instant>,
}

impl Tracked {
    /// A window seen for the first time.
    pub(crate) fn new(id: WindowId, shell: Shell, parent: Option<WindowId>) -> Self {
        Self {
            id,
            shell,
            parent,
            announced: None,
            dirty: true,
            watched: false,
            target: None,
            resizes: Vec::new(),
            requests: Vec::new(),
            touched: None,
            last_callbacks: None,
        }
    }

    /// Its main surface, once it has one (an X11 window gets it a little
    /// after it maps).
    pub(crate) fn surface(&self) -> Option<WlSurface> {
        match &self.shell {
            Shell::Toplevel(window) => window.wl_surface().map(|s| s.into_owned()),
            Shell::Popup(popup) => Some(popup.wl_surface().clone()),
            Shell::X11Popup(x11) => x11.wl_surface(),
        }
    }

    /// What gets the keyboard when it is focused.
    pub(crate) fn keyboard_target(&self) -> Option<crate::focus::KeyboardFocus> {
        match &self.shell {
            Shell::Toplevel(window) => match window.x11_surface() {
                Some(x11) => Some(crate::focus::KeyboardFocus::X11(x11.clone())),
                None => self.surface().map(crate::focus::KeyboardFocus::Wayland),
            },
            Shell::Popup(_) => self.surface().map(crate::focus::KeyboardFocus::Wayland),
            Shell::X11Popup(x11) => Some(crate::focus::KeyboardFocus::X11(x11.clone())),
        }
    }

    /// Whether it holds the keyboard as `focus`.
    pub(crate) fn has_keyboard(&self, focus: Option<&crate::focus::KeyboardFocus>) -> bool {
        match (focus, self.surface()) {
            (Some(focus), Some(surface)) => focus.is(&surface),
            _ => false,
        }
    }

    /// Whether it is a popup.
    pub(crate) fn is_popup(&self) -> bool {
        !matches!(self.shell, Shell::Toplevel(_))
    }

    /// The window geometry in its main surface's coordinates.
    pub(crate) fn geometry(&self) -> Rectangle<i32, Logical> {
        match &self.shell {
            Shell::Toplevel(window) => window.geometry(),
            Shell::Popup(popup) => {
                let set = with_states(popup.wl_surface(), |states| {
                    states
                        .cached_state
                        .get::<SurfaceCachedState>()
                        .current()
                        .geometry
                });
                set.unwrap_or_else(|| bbox_from_surface_tree(popup.wl_surface(), (0, 0)))
            }
            Shell::X11Popup(x11) => Rectangle::from_size(x11.geometry().size),
        }
    }

    /// For a popup, its top-left corner from its parent's: for an xdg popup
    /// what its positioner gave, for an X11 one its place on the X screen,
    /// where every main window sits at the origin.
    pub(crate) fn offset(&self) -> smithay::utils::Point<i32, Logical> {
        match &self.shell {
            Shell::Toplevel(_) => (0, 0).into(),
            Shell::Popup(popup) => with_states(popup.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgPopupSurfaceData>()
                    .and_then(|data| data.lock().ok().map(|data| data.current.geometry.loc))
                    .unwrap_or_default()
            }),
            Shell::X11Popup(x11) => x11.geometry().loc,
        }
    }

    /// Whether it has a picture to show: a buffer and a size.
    pub(crate) fn mapped(&self) -> bool {
        let Some(surface) = self.surface() else {
            return false;
        };
        let has_buffer = with_renderer_surface_state(&surface, |state| state.buffer().is_some())
            .unwrap_or(false);
        let size = self.geometry().size;
        has_buffer && size.w > 0 && size.h > 0
    }

    /// Its description for the host, `kind` decided by the caller for X11
    /// windows (a dialog has a parent window).
    pub(crate) fn info(&self, parent: Option<WindowId>) -> WindowInfo {
        let geometry = self.geometry();
        let size = Size::new(geometry.size.w.max(0) as u32, geometry.size.h.max(0) as u32);
        let offset = self.offset();
        let (title, app_id, min, max, own_frame, kind) = match &self.shell {
            Shell::Toplevel(window) => match (window.toplevel(), window.x11_surface()) {
                (Some(toplevel), _) => {
                    let (title, app_id) = with_states(toplevel.wl_surface(), |states| {
                        states
                            .data_map
                            .get::<XdgToplevelSurfaceData>()
                            .and_then(|data| {
                                data.lock()
                                    .ok()
                                    .map(|data| (data.title.clone(), data.app_id.clone()))
                            })
                            .unwrap_or_default()
                    });
                    let (min, max) = with_states(toplevel.wl_surface(), |states| {
                        let mut cached = states.cached_state.get::<SurfaceCachedState>();
                        let current = cached.current();
                        (current.min_size, current.max_size)
                    });
                    let kind = match parent {
                        Some(_) => WindowKind::Dialog,
                        None => WindowKind::Toplevel,
                    };
                    // No xdg-decoration is offered, so every Wayland app
                    // draws its own frame and asks to be moved.
                    (
                        title.unwrap_or_default(),
                        app_id.unwrap_or_default(),
                        size_of(min),
                        size_of(max),
                        true,
                        kind,
                    )
                }
                (None, Some(x11)) => {
                    // Some apps mark a dialog by its type alone, without
                    // saying which window it belongs to.
                    let dialog = matches!(
                        x11.window_type(),
                        Some(smithay::xwayland::xwm::WmWindowType::Dialog)
                    );
                    let kind = match parent {
                        Some(_) => WindowKind::Dialog,
                        None if dialog => WindowKind::Dialog,
                        None => WindowKind::Toplevel,
                    };
                    (
                        x11.title(),
                        x11.class(),
                        x11.min_size().and_then(size_of),
                        x11.max_size().and_then(size_of),
                        // Motif hints that turn the window manager's frame
                        // off mean the app draws its own and moves itself.
                        x11.is_decorated(),
                        kind,
                    )
                }
                (None, None) => (
                    String::new(),
                    String::new(),
                    None,
                    None,
                    false,
                    WindowKind::Toplevel,
                ),
            },
            Shell::Popup(_) => (
                String::new(),
                String::new(),
                None,
                None,
                true,
                WindowKind::Popup,
            ),
            Shell::X11Popup(x11) => {
                let tooltip = matches!(
                    x11.window_type(),
                    Some(smithay::xwayland::xwm::WmWindowType::Tooltip)
                        | Some(smithay::xwayland::xwm::WmWindowType::Notification)
                );
                let kind = if tooltip {
                    WindowKind::Tooltip
                } else {
                    WindowKind::Popup
                };
                (x11.title(), x11.class(), None, None, true, kind)
            }
        };
        WindowInfo {
            id: self.id,
            title: truncate(title, devlanes_gui_proto::MAX_TITLE),
            app_id: truncate(app_id, devlanes_gui_proto::MAX_APP_ID),
            size,
            min_size: min,
            max_size: max,
            draws_own_frame: own_frame,
            reports_moves: own_frame && !self.is_popup(),
            parent: if self.is_popup() { self.parent } else { parent },
            offset: if self.is_popup() {
                Point::new(offset.x, offset.y)
            } else {
                Point::default()
            },
            lock: LockState::Unlocked,
            kind,
        }
    }
}

/// A size the app gave, `None` for 0 on both axes (no limit).
fn size_of(size: smithay::utils::Size<i32, Logical>) -> Option<Size> {
    (size.w > 0 || size.h > 0).then(|| Size::new(size.w.max(0) as u32, size.h.max(0) as u32))
}

/// `text` cut to at most `max` bytes on a character boundary.
fn truncate(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut cut = max;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    text
}
