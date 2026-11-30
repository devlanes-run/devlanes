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
//!
//! Xwayland needs `libEGL.so.1` even on a machine without a GPU: it aborts
//! inside libepoxy when the library is missing, before it reads any option,
//! and `XWAYLAND_NO_GLAMOR` does not change that (checked with Xwayland
//! 24.1). Its standard error goes through a pipe the host reads, so the
//! host's log keeps it and a server that dies while it starts is reported at
//! once, with its own first error, such as the library it lacked.

use std::collections::VecDeque;
use std::io::BufRead;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use devlanes_gui_host::Event;
use devlanes_gui_proto::{X11Problem, X11Reason};
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::wayland_server::Client;
use smithay::reexports::wayland_server::backend::DisconnectReason;
use smithay::wayland::selection::SelectionTarget;
use smithay::wayland::selection::data_device::{
    clear_data_device_selection, current_data_device_selection_userdata,
};
use smithay::xwayland::{X11Surface, X11Wm, XWayland, XWaylandEvent};

use crate::state::{State, X11};
use crate::windows::Shell;

/// The directory X servers put their sockets in.
const SOCKET_DIR: &str = "/tmp/.X11-unix";

/// How long Xwayland may take to come up.
pub(crate) const START_TIMEOUT: Duration = Duration::from_secs(10);

/// How many of Xwayland's last lines of standard error are kept.
const LOG_LINES: usize = 64;

/// How long the host waits, over turns of its loop, for a dead Xwayland's
/// last lines to be read before it reports the death without them.
const LOG_WAIT: Duration = Duration::from_millis(500);

/// Xwayland's last lines of standard error, read on a thread of its own
/// that passes each on to the host's standard error.
#[derive(Debug, Default)]
pub(crate) struct Log {
    state: Mutex<LogState>,
}

/// See [`Log`].
#[derive(Debug, Default)]
struct LogState {
    lines: VecDeque<String>,
    /// The pipe closed: the server and everything it started are gone.
    ended: bool,
}

impl Log {
    /// Reads `pipe` until it closes, on a new thread.
    fn follow(pipe: std::io::PipeReader) -> Arc<Self> {
        let log = Arc::new(Self::default());
        let reading = log.clone();
        let spawned = std::thread::Builder::new()
            .name("devlanes-gui-xwayland-log".into())
            .spawn(move || {
                for line in std::io::BufReader::new(pipe).lines() {
                    let Ok(line) = line else { break };
                    eprintln!("{line}");
                    reading.push(line);
                }
                reading.lock().ended = true;
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "cannot read Xwayland's output");
        }
        log
    }

    /// The state, also after a panic elsewhere.
    fn lock(&self) -> std::sync::MutexGuard<'_, LogState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Keeps `line`, dropping the oldest beyond [`LOG_LINES`].
    fn push(&self, line: String) {
        let mut state = self.lock();
        if state.lines.len() == LOG_LINES {
            state.lines.pop_front();
        }
        state.lines.push_back(line);
    }

    /// Whether the pipe closed, so every line is in.
    fn ended(&self) -> bool {
        self.lock().ended
    }

    /// The server's own first error among the lines read so far.
    fn first_error(&self) -> Option<String> {
        first_error(self.lock().lines.iter().map(String::as_str))
    }
}

/// The line of an X server's output that says why it failed: a library it
/// could not load (the loader's own message, or libepoxy's `Couldn't open`),
/// else the line after `Fatal server error:`, else the first `(EE)` line
/// with words in it.
fn first_error<'a>(lines: impl Iterator<Item = &'a str> + Clone) -> Option<String> {
    let clean = |line: &str| line.trim().trim_start_matches("(EE)").trim().to_owned();
    if let Some(line) = lines.clone().find(|line| {
        line.contains("cannot open shared object file") || line.starts_with("Couldn't open")
    }) {
        return Some(clean(line));
    }
    let mut after_fatal = lines
        .clone()
        .skip_while(|line| !line.contains("Fatal server error"));
    if after_fatal.next().is_some()
        && let Some(line) = after_fatal.map(clean).find(|line| !line.is_empty())
    {
        return Some(line);
    }
    lines
        .filter(|line| line.trim_start().starts_with("(EE)"))
        .map(clean)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with("Backtrace")
                && !line.starts_with(char::is_numeric)
        })
}

/// The detail of an Xwayland that exited: the server's own error when its
/// output has one, which the CLI quotes, else `what`. The host's log has
/// both.
fn exited_detail(what: &str, log: Option<&Arc<Log>>) -> String {
    match log.and_then(|log| log.first_error()) {
        Some(error) => {
            tracing::warn!(%error, "{what}");
            error
        }
        None => what.to_owned(),
    }
}

/// Makes the compositor's clipboard X11's: the window manager owns
/// `CLIPBOARD` with `mimes`, or gives it up for `None`. Smithay's
/// `new_selection` only queues the request on its X connection, which it
/// flushes when it handles X events, so with X quiet the X server would never
/// hear of it and every X11 app would read an empty clipboard. Restacking no
/// window is the public call that flushes the connection without waiting
/// for a reply.
pub(crate) fn offer_selection(xwm: &mut X11Wm, mimes: Option<Vec<String>>) {
    if let Err(error) = xwm.new_selection(SelectionTarget::Clipboard, mimes) {
        tracing::debug!(?error, "cannot offer the clipboard to X11 apps");
        return;
    }
    if let Err(error) = xwm.update_stacking_order_upwards(std::iter::empty::<&X11Surface>()) {
        tracing::debug!(%error, "cannot send the clipboard to the X server");
    }
}

/// An exit within this long of the server coming up counts as an early one.
const EARLY_EXIT: Duration = Duration::from_secs(30);

/// How long a window manager that could not connect waits for its server to
/// be seen gone before it is reported as a failure of its own. A killed
/// Xwayland closes the window manager's socket before the host sees its
/// Wayland connection end, so without the wait which arrives first would
/// decide the reason.
const WM_GRACE: Duration = Duration::from_millis(500);

/// How many early exits in a row give X11 apps up, so a server that crashes
/// soon after every start does not loop.
const MAX_EARLY_EXITS: usize = 3;

/// Why Xwayland cannot start here, checked before trying: the binary missing
/// from `PATH`, or a socket directory that is missing or read-only. A
/// missing directory is left to the system: it is shared by every account,
/// and one this user made could let it remove other users' X sockets.
/// `path` is the `PATH` it is looked up in, `None` for this process's.
pub(crate) fn blocker(path: Option<&std::ffi::OsStr>) -> Option<X11Problem> {
    blocker_in(Path::new(SOCKET_DIR), path)
}

/// [`blocker`] with the socket directory at `dir`, for tests.
fn blocker_in(dir: &Path, path: Option<&std::ffi::OsStr>) -> Option<X11Problem> {
    if find_binary(path).is_none() {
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

/// `Xwayland` on `path` (this process's `PATH` for `None`), as the server's
/// start looks it up.
fn find_binary(path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path = match path {
        Some(path) => path.to_owned(),
        None => std::env::var_os("PATH")?,
    };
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
    /// Its Wayland client, which is ended when the server is given up, and
    /// whose end while it starts says it died.
    pub client: Option<Client>,
    /// Its standard error.
    pub log: Option<Arc<Log>>,
    /// When the server of the current start was seen to die, before it was
    /// ready.
    pub died_at: Option<Instant>,
    /// The window manager of the current start could not connect, and when:
    /// reported as its own failure only once its server is seen alive past
    /// [`WM_GRACE`], since a server that died makes it fail first.
    pub wm_error: Option<(String, Instant)>,
    /// The `PATH` Xwayland is looked up in, `None` for this process's.
    pub path: Option<std::ffi::OsString>,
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
        // Standard output carries the ready line; Xwayland's logs go to the
        // host's standard error through the log's thread.
        let (stderr, log) = match std::io::pipe() {
            Ok((reader, writer)) => (std::process::Stdio::from(writer), Some(Log::follow(reader))),
            Err(error) => {
                tracing::warn!(%error, "cannot read Xwayland's output");
                (std::process::Stdio::inherit(), None)
            }
        };
        // Smithay passes on this process's PATH; a test's own replaces it,
        // and the server is then looked up in it.
        let path: Vec<(std::ffi::OsString, std::ffi::OsString)> = self
            .xwayland
            .path
            .iter()
            .map(|path| ("PATH".into(), path.clone()))
            .collect();
        let spawned = XWayland::spawn(
            &self.dh,
            display,
            path,
            false,
            std::process::Stdio::null(),
            stderr,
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
        self.xwayland.log = log;
        self.xwayland.died_at = None;
        self.xwayland.wm_error = None;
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
                                state.offer_clipboard_to_x11();
                                state.xwayland.display = Some(display_number);
                                state.xwayland.started = None;
                                state.xwayland.up_since = Some(Instant::now());
                                state.x11 = X11::Ready(display_number);
                            }
                            // A server killed right after it said it was ready
                            // fails the window manager's connection before the
                            // host sees it gone: the check decides which it was.
                            Err(error) => {
                                state.xwayland.wm_error = Some((error.to_string(), Instant::now()));
                            }
                        }
                    }
                    // Reported by the next turns' check, once its output is in.
                    XWaylandEvent::Error => {
                        state.xwayland.died_at.get_or_insert_with(Instant::now);
                    }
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
        self.forget_x11_selection();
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

    /// Offers the clipboard as it is to a server that just came up (or came
    /// up again): a viewer's text, or a Wayland app's selection with its
    /// types.
    fn offer_clipboard_to_x11(&mut self) {
        let ours = current_data_device_selection_userdata(&self.seat).map(|data| data.clone());
        let mimes: Option<Vec<String>> = match ours {
            Some(crate::clipboard::Selection::Host(_)) => Some(
                crate::clipboard::TEXT_TYPES
                    .iter()
                    .map(|mime| (*mime).to_owned())
                    .collect(),
            ),
            Some(crate::clipboard::Selection::X11) => None,
            None => self.wayland_selection.clone(),
        };
        if let (Some(mimes), Some(xwm)) = (mimes, self.xwm.as_mut()) {
            offer_selection(xwm, Some(mimes));
        }
    }

    /// The clipboard of an X11 app that went with its server is gone:
    /// Wayland apps pasting it would get nothing.
    fn forget_x11_selection(&mut self) {
        let ours = current_data_device_selection_userdata(&self.seat).map(|data| data.clone());
        if matches!(ours, Some(crate::clipboard::Selection::X11)) {
            clear_data_device_selection(&self.dh, &self.seat);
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

    /// Ends a start whose server died, at once and with the server's own
    /// error, one whose window manager failed by itself, and one that took
    /// too long, so no server comes up after the unit was told there is
    /// none. Smithay reports none of them: a server that dies before it is
    /// ready closes the pipe it would have written to, which Smithay takes
    /// as not ready yet, so its death shows as the end of its Wayland
    /// connection. Death wins over a window manager's failure, whichever the
    /// host saw first.
    pub(crate) fn check_xwayland_timeout(&mut self) {
        if self.x11 != X11::Starting || self.xwayland.started.is_none() {
            return;
        }
        let gone = self.xwayland.client.as_ref().is_some_and(|client| {
            self.dh
                .backend_handle()
                .get_client_data(client.id())
                .is_err()
        });
        if gone {
            // Its client is gone already: nothing to end.
            self.xwayland.client = None;
            self.xwayland.died_at.get_or_insert_with(Instant::now);
        }
        if let Some(died_at) = self.xwayland.died_at {
            // Its last lines may still be on their way through the pipe: the
            // next turns look again, so the loop never waits for them.
            let read = self.xwayland.log.as_ref().is_none_or(|log| log.ended());
            if !read && died_at.elapsed() < LOG_WAIT {
                return;
            }
            let detail = exited_detail(
                "Xwayland exited while it started",
                self.xwayland.log.as_ref(),
            );
            return self.x11_failed(X11Problem::new(X11Reason::Exited, detail));
        }
        // A window manager that could not connect to a server still alive
        // after the grace time failed by itself; one whose server is gone is
        // reported above as the server's exit, which the user can act on.
        if let Some((error, at)) = &self.xwayland.wm_error {
            if at.elapsed() < WM_GRACE {
                return;
            }
            let problem = X11Problem::new(X11Reason::WmFailed, error.clone());
            return self.x11_failed(problem);
        }
        let late = self
            .xwayland
            .started
            .is_some_and(|started| started.elapsed() > START_TIMEOUT);
        if late {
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
        self.forget_x11_selection();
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
            let what = format!(
                "Xwayland exited {MAX_EARLY_EXITS} times in a row within {} seconds of starting",
                EARLY_EXIT.as_secs()
            );
            let detail = exited_detail(&what, self.xwayland.log.as_ref());
            return self.x11_failed(X11Problem::new(X11Reason::Exited, detail));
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

    /// The first error comes from an X server's own output: a missing
    /// library before anything else, then what follows `Fatal server error`.
    #[test]
    fn the_first_error_names_what_xwayland_lacked() {
        let aborted = [
            "Couldn't open libEGL.so.1: libEGL.so.1: cannot open shared object file: No such file or directory",
            "(EE) Backtrace:",
            "(EE) 0: Xwayland (OsLookupColor+0x139) [0x55c0]",
            "(EE) ",
            "Fatal server error:",
            "(EE) Caught signal 6 (Aborted). Server aborting",
        ];
        assert_eq!(
            first_error(aborted.iter().copied()).as_deref(),
            Some(
                "Couldn't open libEGL.so.1: libEGL.so.1: cannot open shared object file: No such file or directory"
            )
        );
        let fatal = [
            "(II) starting",
            "(EE) ",
            "Fatal server error:",
            "(EE) Failed to connect to wayland compositor",
        ];
        assert_eq!(
            first_error(fatal.iter().copied()).as_deref(),
            Some("Failed to connect to wayland compositor")
        );
        assert_eq!(first_error(["(II) fine"].iter().copied()), None);
    }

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
        if find_binary(None).is_none() {
            eprintln!("skipped: Xwayland is not installed");
            return;
        }
        let dir = tempfile::tempdir().expect("a directory");
        let missing = dir.path().join(".X11-unix");
        let problem = blocker_in(&missing, None).expect("a problem");
        assert_eq!(problem.reason, X11Reason::SocketDirMissing);
        assert!(!missing.exists(), "the directory was made");
    }
}
