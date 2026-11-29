//! Xwayland for X11 apps: whether it can run here, starting it with its
//! window manager, and starting it again on the same display when it exits.
//!
//! Smithay starts Xwayland with `-terminate`, which ends the server at its
//! reset, when its last client is gone. The window manager is a client that
//! stays connected and does not set XFixes' terminate disconnect mode, so the
//! server outlives the unit's X11 apps; it still goes when it crashes or is
//! killed, and then it is started again, so `DISPLAY` stays valid.
//!
//! The display's number is the unit's for as long as the host runs: its
//! lock file and socket belong to Smithay's `XWayland` source, so a source
//! whose server was given up stays registered, disabled, until the host
//! exits, and a restart replaces the old source with the new one in one
//! step. Another host never gets the number while this unit's `DISPLAY`
//! names it, and an X11 app started after X11 was given up gets a refused
//! connection instead of another service's display.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use devlanes_gui_host::Event;
use devlanes_gui_proto::{X11Problem, X11Reason};
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::wayland_server::Client;
use smithay::reexports::wayland_server::backend::DisconnectReason;
use smithay::xwayland::{X11Wm, XWayland, XWaylandEvent};

use crate::state::{State, X11};
use crate::windows::Shell;

/// The directory X servers put their sockets in.
const SOCKET_DIR: &str = "/tmp/.X11-unix";

/// How long Xwayland may take to come up.
pub(crate) const START_TIMEOUT: Duration = Duration::from_secs(10);

/// An exit within this long of the server coming up counts as an early one.
const EARLY_EXIT: Duration = Duration::from_secs(30);

/// How many early exits in a row give X11 apps up, so a server that crashes
/// soon after every start does not loop.
const MAX_EARLY_EXITS: usize = 3;

/// How many window managers of exited servers are kept for Smithay to
/// finish transfers with; older ones are long done.
const MAX_RETIRED: usize = 4;

/// Why Xwayland cannot start here, checked before trying: the binary missing
/// from `PATH`, or a socket directory that is missing or read-only. A
/// missing directory is left to the system: it is shared by every account,
/// and one this user made could let it remove other users' X sockets.
pub(crate) fn blocker() -> Option<X11Problem> {
    blocker_in(Path::new(SOCKET_DIR))
}

/// [`blocker`] with the socket directory at `dir`, for tests.
fn blocker_in(dir: &Path) -> Option<X11Problem> {
    if find_binary().is_none() {
        return Some(X11Problem::new(
            X11Reason::NotInstalled,
            "Xwayland is not on PATH",
        ));
    }
    if !dir.is_dir() {
        return Some(X11Problem::new(
            X11Reason::SocketDirMissing,
            format!("{} is missing", dir.display()),
        ));
    }
    if rustix::fs::access(dir, rustix::fs::Access::WRITE_OK).is_err() {
        return Some(X11Problem::new(
            X11Reason::SocketDirReadOnly,
            format!("{} is read-only", dir.display()),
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
    pub source: Option<RegistrationToken>,
    /// Its Wayland client, which is ended when the server is given up.
    pub client: Option<Client>,
    /// The display it runs on, kept for starting it again.
    pub display: Option<u32>,
    /// When the current start began, for the timeout.
    pub started: Option<Instant>,
    /// When the current server came up.
    pub up_since: Option<Instant>,
    /// Exits in a row that came soon after the server came up.
    pub early_exits: usize,
    /// The source of a server given up, kept disabled so its display's lock
    /// and socket stay until the host exits.
    pub given_up: Option<RegistrationToken>,
    /// Window managers of servers that exited, at most [`MAX_RETIRED`].
    /// Smithay may still call into one for a transfer that was under way,
    /// and finds it here.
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
        self.xwayland.client = Some(client.clone());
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
                                state.xwayland.up_since = Some(Instant::now());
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

    /// Gives X11 apps up: the server's Wayland client is ended, its source is
    /// kept disabled so the display stays this unit's (see the module's
    /// documentation), and a host that announced a display tells the daemon
    /// it no longer works.
    pub(crate) fn x11_failed(&mut self, problem: X11Problem) {
        tracing::warn!(reason = problem.reason.word(), detail = %problem.detail, "X11 apps cannot start in this GUI service");
        self.retire_wm();
        if let Some(client) = self.xwayland.client.take() {
            self.dh
                .backend_handle()
                .kill_client(client.id(), DisconnectReason::ConnectionClosed);
        }
        if let Some(token) = self.xwayland.source.take() {
            // A late Ready of a hung server finds the source disabled.
            if let Err(error) = self.handle.disable(&token) {
                tracing::debug!(%error, "cannot disable Xwayland's source");
            }
            self.xwayland.given_up = Some(token);
        }
        self.xwayland.started = None;
        let announced = self.x11_announced;
        self.x11 = X11::Absent(problem.clone());
        if announced {
            self.emit(Event::X11Lost(problem));
        }
    }

    /// Keeps the window manager of a server that is gone, dropping the
    /// oldest beyond [`MAX_RETIRED`].
    fn retire_wm(&mut self) {
        if let Some(xwm) = self.xwm.take() {
            let retired = &mut self.xwayland.retired;
            retired.push(xwm);
            if retired.len() > MAX_RETIRED {
                retired.remove(0);
            }
        }
    }

    /// Ends the server on the host's way out, freeing its display's files.
    pub(crate) fn stop_xwayland(&mut self) {
        self.xwm = None;
        for token in [self.xwayland.source.take(), self.xwayland.given_up.take()]
            .into_iter()
            .flatten()
        {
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
    /// Its windows go, and it is started again on the same display on the
    /// loop's next turn, once Smithay is done with the connection. The old
    /// source keeps the display's lock until then, and is removed right
    /// before the new server takes the lock again.
    pub(crate) fn xwayland_exited(&mut self) {
        tracing::warn!("Xwayland exited");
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
        let early = self
            .xwayland
            .up_since
            .take()
            .is_none_or(|since| since.elapsed() < EARLY_EXIT);
        self.xwayland.early_exits = match early {
            true => self.xwayland.early_exits + 1,
            false => 0,
        };
        if self.xwayland.early_exits >= MAX_EARLY_EXITS {
            return self.x11_failed(X11Problem::new(
                X11Reason::Exited,
                format!(
                    "Xwayland exited {MAX_EARLY_EXITS} times in a row within {} seconds of starting",
                    EARLY_EXIT.as_secs()
                ),
            ));
        }
        self.retire_wm();
        self.xwayland.client = None;
        let display = self.xwayland.display;
        self.x11 = X11::Starting;
        self.handle.insert_idle(move |state| {
            // Back to back, so no other host can take the number between.
            if let Some(token) = state.xwayland.source.take() {
                state.handle.remove(token);
            }
            if state.x11 == X11::Starting {
                tracing::info!("starting Xwayland again");
                state.start_xwayland(display);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A missing socket directory is reported, not made: it belongs to the
    /// system.
    #[test]
    fn a_missing_socket_directory_is_reported_not_made() {
        if find_binary().is_none() {
            eprintln!("skipped: Xwayland is not installed");
            return;
        }
        let dir = tempfile::tempdir().expect("a directory");
        let missing = dir.path().join(".X11-unix");
        let problem = blocker_in(&missing).expect("a problem");
        assert_eq!(problem.reason, X11Reason::SocketDirMissing);
        assert!(!missing.exists(), "the directory was made");
    }
}
