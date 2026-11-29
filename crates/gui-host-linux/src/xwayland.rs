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
    /// Window managers of servers that exited, all of them: Smithay may
    /// still call into one for a transfer that was under way and must find
    /// it here. Each is a few KB, and the early-exit rule bounds how fast
    /// they come.
    pub retired: Vec<X11Wm>,
    /// A lock file this host made for its display when a restart could not
    /// take the number back, removed when the host exits.
    pub placeholder: Option<Placeholder>,
}

/// An X server lock file for a display, `/tmp/.X{N}-lock`, made by this host
/// and removed when dropped. It holds this process's pid the way X servers
/// and Smithay write and read it, so they take the number as in use while
/// the host runs. It binds no socket: an X11 app of the unit gets a refused
/// connection.
#[derive(Debug)]
pub(crate) struct Placeholder {
    path: PathBuf,
}

impl Placeholder {
    /// Creates the lock file of `display` in `dir`; fails when it exists.
    fn create(dir: &Path, display: u32) -> std::io::Result<Self> {
        use std::io::Write;
        let path = dir.join(format!(".X{display}-lock"));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let written = writeln!(file, "{:>10}", std::process::id());
        if let Err(error) = written {
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
        // Readable by every account, as an X server's lock is.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444))?;
        Ok(Self { path })
    }
}

impl Drop for Placeholder {
    /// Removes the lock file.
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            tracing::debug!(%error, path = %self.path.display(), "cannot remove an X11 lock file");
        }
    }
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
                self.hold_display(display);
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
            Err(error) => {
                // The source was dropped with the error, which ended its
                // client and freed the lock.
                self.xwayland.client = None;
                self.hold_display(display);
                self.x11_failed(X11Problem::new(
                    X11Reason::Exited,
                    format!("Xwayland did not start: {error}"),
                ));
            }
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

    /// Keeps the window manager of a server that is gone. None is ever
    /// dropped, so `xwm_state` always finds the one Smithay asks for.
    fn retire_wm(&mut self) {
        if let Some(xwm) = self.xwm.take() {
            self.xwayland.retired.push(xwm);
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
        self.xwayland.placeholder = None;
        self.xwayland.started = None;
    }

    /// Holds display `display` with a lock file of this host's when a
    /// restart lost it: the old server's lock went with its source, and the
    /// new one could not take it again.
    fn hold_display(&mut self, display: Option<u32>) {
        // Named apart from `display`, which tracing's macros take as theirs.
        let Some(number) = display else { return };
        match Placeholder::create(Path::new("/tmp"), number) {
            Ok(placeholder) => self.xwayland.placeholder = Some(placeholder),
            Err(error) => {
                tracing::warn!(%error, number, "cannot hold the X11 display's number; another X server may take it");
            }
        }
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

    /// A placeholder lock holds this process's pid as X servers write it,
    /// is never made over another's, and goes when dropped.
    #[test]
    fn a_placeholder_lock_holds_the_pid_until_dropped() {
        let dir = tempfile::tempdir().expect("a directory");
        let placeholder = Placeholder::create(dir.path(), 7).expect("a lock");
        let path = dir.path().join(".X7-lock");
        let text = std::fs::read_to_string(&path).expect("the lock");
        assert_eq!(text, format!("{:>10}\n", std::process::id()));
        assert_eq!(text.len(), 11);
        assert!(
            Placeholder::create(dir.path(), 7).is_err(),
            "made over a lock"
        );
        drop(placeholder);
        assert!(!path.exists(), "the lock stayed");
    }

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
