//! Xwayland for X11 apps: whether it can run here, starting it with its
//! window manager, and starting it again on the same display when it exits.
//!
//! Smithay starts Xwayland with `-terminate`, which ends the server at its
//! reset, when its last client is gone. The window manager is a client that
//! stays connected and does not set XFixes' terminate disconnect mode, so the
//! server outlives the unit's X11 apps; it still goes when it crashes or is
//! killed, and then it is started again, so `DISPLAY` stays valid.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use devlanes_gui_host::Event;
use devlanes_gui_proto::{X11Problem, X11Reason};
use smithay::xwayland::{X11Wm, XWayland, XWaylandEvent};

use crate::state::{State, X11};
use crate::windows::Shell;

/// The directory X servers put their sockets in.
const SOCKET_DIR: &str = "/tmp/.X11-unix";

/// How long Xwayland may take to come up.
pub(crate) const START_TIMEOUT: Duration = Duration::from_secs(10);

/// How many times Xwayland is started again within [`RESTART_WINDOW`]
/// before X11 apps are given up, so a server that crashes at once does not
/// loop.
const MAX_RESTARTS: usize = 3;

/// See [`MAX_RESTARTS`].
const RESTART_WINDOW: Duration = Duration::from_secs(60);

/// Why Xwayland cannot start here, checked before trying: the binary missing
/// from `PATH`, or a socket directory that is read-only or missing and
/// cannot be made.
pub(crate) fn blocker() -> Option<X11Problem> {
    if find_binary().is_none() {
        return Some(X11Problem::new(
            X11Reason::NotInstalled,
            "Xwayland is not on PATH",
        ));
    }
    let dir = Path::new(SOCKET_DIR);
    if !dir.exists() {
        // Smithay binds the socket inside it without making it. The mode is
        // the one every X server's directory has: anyone may add a socket,
        // only its owner may remove it.
        let made = std::fs::create_dir(dir)
            .and_then(|()| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o1777)));
        if let Err(error) = made {
            return Some(X11Problem::new(
                X11Reason::SocketDirMissing,
                format!("{SOCKET_DIR} is missing and cannot be created: {error}"),
            ));
        }
    }
    if rustix::fs::access(dir, rustix::fs::Access::WRITE_OK).is_err() {
        return Some(X11Problem::new(
            X11Reason::SocketDirReadOnly,
            format!("{SOCKET_DIR} is read-only"),
        ));
    }
    None
}

/// `Xwayland` on `PATH`, as the server's start looks it up.
fn find_binary() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("Xwayland"))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// Xwayland as the compositor runs it.
#[derive(Debug, Default)]
pub(crate) struct Server {
    /// Its event source in the loop; removing it ends the server and frees
    /// its display's socket and lock files.
    pub source: Option<smithay::reexports::calloop::RegistrationToken>,
    /// The display it runs on, kept for starting it again.
    pub display: Option<u32>,
    /// When it was started again lately.
    pub restarts: Vec<Instant>,
    /// When the current start began, for the timeout.
    pub started: Option<Instant>,
    /// Window managers of servers that exited. Smithay may still call into
    /// one for a transfer that was under way, and finds it here.
    pub retired: Vec<X11Wm>,
}

impl State {
    /// Starts Xwayland, on `display` when it is to come back on the one it
    /// had. Smithay starts it with only `PATH` and `XDG_RUNTIME_DIR` of this
    /// process's variables, so the control token never reaches it, and with
    /// filesystem sockets only: an abstract socket has no permission check.
    pub(crate) fn start_xwayland(&mut self, display: Option<u32>) {
        let spawned = XWayland::spawn(
            &self.dh,
            display,
            std::iter::empty::<(String, String)>(),
            false,
            // Standard output carries the ready line; Xwayland's logs go to
            // standard error with the host's.
            std::process::Stdio::null(),
            std::process::Stdio::inherit(),
            |_| (),
        );
        let (xwayland, client) = match spawned {
            Ok(spawned) => spawned,
            Err(error) => {
                return self.x11_failed(X11Problem::new(
                    X11Reason::Exited,
                    format!("Xwayland did not start: {error}"),
                ));
            }
        };
        let inserted = self
            .handle
            .clone()
            .insert_source(xwayland, move |event, _, state| {
                match event {
                    XWaylandEvent::Ready {
                        x11_socket,
                        display_number,
                    } => {
                        if state.x11 != X11::Starting {
                            // Given up on already; the timeout removes the source.
                            return;
                        }
                        match X11Wm::start_wm(state.handle.clone(), x11_socket, client.clone()) {
                            Ok(wm) => {
                                state.xwm = Some(wm);
                                state.xwayland.display = Some(display_number);
                                state.xwayland.started = None;
                                state.x11 = X11::Ready(display_number);
                            }
                            Err(error) => state.x11_failed(X11Problem::new(
                                X11Reason::WmFailed,
                                error.to_string(),
                            )),
                        }
                    }
                    XWaylandEvent::Error => state.x11_failed(X11Problem::new(
                        X11Reason::Exited,
                        "Xwayland exited while it started",
                    )),
                }
            });
        match inserted {
            Ok(token) => {
                self.xwayland.source = Some(token);
                self.xwayland.started = Some(Instant::now());
                self.x11 = X11::Starting;
            }
            Err(error) => self.x11_failed(X11Problem::new(
                X11Reason::Exited,
                format!("Xwayland did not start: {error}"),
            )),
        }
    }

    /// Gives X11 apps up: the server goes, and a host that announced a
    /// display tells the daemon it no longer works.
    pub(crate) fn x11_failed(&mut self, problem: X11Problem) {
        tracing::warn!(reason = problem.reason.word(), detail = %problem.detail, "X11 apps cannot start in this GUI service");
        self.stop_xwayland();
        let announced = self.x11_announced;
        self.x11 = X11::Absent(problem.clone());
        if announced {
            self.emit(Event::X11Lost(problem));
        }
    }

    /// Ends the server and its window manager, freeing its display's files.
    pub(crate) fn stop_xwayland(&mut self) {
        if let Some(xwm) = self.xwm.take() {
            self.xwayland.retired.push(xwm);
        }
        if let Some(token) = self.xwayland.source.take() {
            self.handle.remove(token);
        }
        self.xwayland.started = None;
    }

    /// Ends a start that took too long, so no server comes up after the unit
    /// was told there is none.
    pub(crate) fn check_xwayland_timeout(&mut self) {
        let late = self
            .xwayland
            .started
            .is_some_and(|started| started.elapsed() > START_TIMEOUT);
        if late && self.x11 == X11::Starting {
            self.x11_failed(X11Problem::new(
                X11Reason::Timeout,
                "Xwayland did not start within 10 seconds",
            ));
        }
    }

    /// Xwayland's window manager lost its connection: the server exited.
    /// Its windows go, and it is started again on the same display, on the
    /// loop's next turn, once Smithay is done with the connection.
    pub(crate) fn xwayland_exited(&mut self) {
        tracing::warn!("Xwayland exited; starting it again");
        let gone: Vec<usize> = self
            .windows
            .iter()
            .enumerate()
            .filter(|(_, w)| match &w.shell {
                Shell::Toplevel(inner) => inner.x11_surface().is_some(),
                Shell::X11Popup(_) => true,
                Shell::Popup(_) => false,
            })
            .map(|(at, _)| at)
            .collect();
        for at in gone.into_iter().rev() {
            if let Shell::Toplevel(inner) = &self.windows[at].shell {
                let inner = inner.clone();
                self.space.unmap_elem(&inner);
            }
            self.untrack(at);
        }
        let display = self.xwayland.display;
        self.stop_xwayland();
        let now = Instant::now();
        self.xwayland
            .restarts
            .retain(|at| now.duration_since(*at) < RESTART_WINDOW);
        if self.xwayland.restarts.len() >= MAX_RESTARTS {
            return self.x11_failed(X11Problem::new(
                X11Reason::Exited,
                format!("Xwayland exited {MAX_RESTARTS} times within a minute"),
            ));
        }
        self.xwayland.restarts.push(now);
        self.x11 = X11::Starting;
        self.handle
            .insert_idle(move |state| state.start_xwayland(display));
    }
}
