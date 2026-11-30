//! Starting the compositor on its own thread, and the host's way to it.

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use devlanes_gui_host::{
    Backend, BackendControl, BackendError, Command, Event, EventSink, Started, Unavailable,
};
use devlanes_gui_proto::{X11Problem, X11Reason};
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::calloop::channel::{self, Event as ChannelEvent};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, Interest, Mode as Trigger, PostAction};
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use smithay::utils::Transform;

use crate::runtime;
use crate::state::{ClientState, Parts, State, X11};
use crate::typing::Typist;
use crate::xwayland;

/// The frame timer's period: the refresh of a 60 Hz display.
const FRAME: Duration = Duration::from_micros(16_667);

/// The frame tick after the one due at `deadline`, at `now` or later: one
/// period after the last deadline, so ticks keep the display's pace however
/// long a tick took, and the next one on the same grid when a tick ran more
/// than a period late, so a stall is not made up with a burst.
fn next_frame(deadline: Instant, now: Instant) -> Instant {
    let next = deadline + FRAME;
    if next > now {
        return next;
    }
    let behind = now.duration_since(deadline).as_nanos();
    let periods = behind / FRAME.as_nanos() + 1;
    deadline + FRAME * u32::try_from(periods).unwrap_or(u32::MAX)
}

/// How long dropping the control waits for the compositor's thread to end,
/// which removes the socket and Xwayland's files on its way out.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// The output's size. Apps may open larger windows; each window is its own
/// stream whatever the output.
const OUTPUT_SIZE: (i32, i32) = (1920, 1080);

/// How the Linux backend runs.
#[derive(Debug, Clone)]
pub struct LinuxOptions {
    /// The GUI port, which names the Wayland socket (`devlanes-gui-PORT`); 0
    /// names it after the process.
    pub port: u16,
    /// The directory for the socket instead of `XDG_RUNTIME_DIR` or the
    /// private fallback. For tests: giving a process another
    /// `XDG_RUNTIME_DIR` from inside it takes `unsafe` code.
    pub runtime_dir: Option<PathBuf>,
    /// Whether to start Xwayland for X11 apps where it can run. Off only in
    /// tests that need no X11, which then start faster.
    pub xwayland: bool,
    /// The `PATH` `Xwayland` is looked up in instead of this process's. For
    /// tests that start a stand-in server: changing a process's own `PATH`
    /// from inside it takes `unsafe` code.
    pub xwayland_path: Option<std::ffi::OsString>,
}

impl LinuxOptions {
    /// Options for the GUI host on `port`, with Xwayland where it can run.
    pub fn new(port: u16) -> Self {
        Self {
            port,
            runtime_dir: None,
            xwayland: true,
            xwayland_path: None,
        }
    }
}

/// The headless compositor of one GUI service, before it starts.
#[derive(Debug)]
pub struct LinuxBackend {
    options: LinuxOptions,
}

impl LinuxBackend {
    /// A compositor with `options`.
    pub fn new(options: LinuxOptions) -> Self {
        Self { options }
    }
}

/// What the compositor's thread reports once its display is up.
struct Up {
    socket: PathBuf,
    x11: X11,
}

impl Backend for LinuxBackend {
    /// Starts the compositor's thread and waits until its socket listens and
    /// Xwayland is ready or given up.
    fn start(self: Box<Self>, events: EventSink) -> Result<Started, BackendError> {
        let socket = runtime::socket_path(
            self.options.runtime_dir.as_deref(),
            &runtime::socket_file(self.options.port),
        )
        .map_err(|error| BackendError::Unavailable {
            reason: Unavailable::Other,
            message: error.to_string(),
        })?;
        let typist = Typist::new().map_err(|error| BackendError::Unavailable {
            reason: Unavailable::MissingLibrary,
            message: error.to_string(),
        })?;
        let (commands, inbox) = channel::channel::<Command>();
        let (up_tx, up_rx) = mpsc::channel::<Result<Up, BackendError>>();
        let (done_tx, done) = mpsc::channel::<()>();
        // Where Xwayland is looked up, `None` for no Xwayland.
        let xwayland = self
            .options
            .xwayland
            .then(|| self.options.xwayland_path.clone());
        let thread = std::thread::Builder::new()
            .name("devlanes-gui-compositor".into())
            .spawn(move || {
                let reply = up_tx.clone();
                if let Err(error) = run(socket, typist, xwayland, events, inbox, up_tx) {
                    // Only reaches the host when the start still waits.
                    let _ = reply.send(Err(error));
                }
                // Everything the loop owned is gone: the socket and
                // Xwayland's files with it.
                let _ = done_tx.send(());
            })
            .map_err(|error| BackendError::Failed(Box::new(error)))?;
        let control = Control {
            commands: Some(commands),
            done,
            thread: Some(thread),
        };
        let up = match up_rx.recv_timeout(xwayland::START_TIMEOUT + Duration::from_secs(5)) {
            Ok(up) => up?,
            Err(_) => {
                return Err(BackendError::Failed(
                    "the compositor did not come up".into(),
                ));
            }
        };
        let (x11_display, x11) = match up.x11 {
            X11::Ready(display) => (Some(display), None),
            X11::Absent(problem) => (None, Some(problem)),
            // Tests that need no X11: no display, and nothing to report.
            X11::Off => (None, None),
            // The thread reports only once the start ended one way or the other.
            X11::Starting => (
                None,
                Some(X11Problem::new(
                    X11Reason::Timeout,
                    "Xwayland did not start in time",
                )),
            ),
        };
        if let Some(problem) = &x11 {
            tracing::warn!(reason = problem.reason.word(), detail = %problem.detail, "X11 apps will not start in this GUI service");
        }
        tracing::info!(socket = %up.socket.display(), ?x11_display, "Wayland display up");
        Ok(Started {
            control: Box::new(control),
            env: runtime::unit_env(&up.socket, x11_display),
            real_desktop: false,
            x11,
        })
    }
}

/// The host's way to the compositor's thread.
struct Control {
    commands: Option<channel::Sender<Command>>,
    /// Says the thread ended.
    done: mpsc::Receiver<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl BackendControl for Control {
    /// Queues `command` for the compositor's loop, which wakes for it.
    fn send(&mut self, command: Command) {
        // A loop that ended has nothing to apply it to; the host sees the
        // event sink close.
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }
}

impl Drop for Control {
    /// Closes the channel, which ends the loop, and waits a moment for the
    /// thread, so the socket and Xwayland's lock and socket files are gone
    /// when the host exits. A thread stuck past that is left to the exit.
    fn drop(&mut self) {
        self.commands = None;
        if self.done.recv_timeout(STOP_WAIT).is_ok()
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

/// An Unavailable error of reason Other.
fn other(message: String) -> BackendError {
    BackendError::Unavailable {
        reason: Unavailable::Other,
        message,
    }
}

/// The compositor's thread: builds the display, reports it up, and runs the
/// loop until the host drops its control or goes away. `xwayland` is the
/// `PATH` Xwayland is looked up in (`None` inside for this process's), or
/// `None` for a host without it.
fn run(
    socket: PathBuf,
    typist: Typist,
    xwayland: Option<Option<std::ffi::OsString>>,
    events: EventSink,
    inbox: channel::Channel<Command>,
    up: mpsc::Sender<Result<Up, BackendError>>,
) -> Result<(), BackendError> {
    let mut event_loop: EventLoop<'static, State> =
        EventLoop::try_new().map_err(|error| BackendError::Failed(Box::new(error)))?;
    let mut display: Display<State> =
        Display::new().map_err(|error| BackendError::Failed(Box::new(error)))?;
    let dh = display.handle();
    let renderer =
        PixmanRenderer::new().map_err(|error| other(format!("Pixman does not start: {error}")))?;
    let output = Output::new(
        "devlanes".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "devlanes".into(),
            model: "headless".into(),
        },
    );
    let mode = Mode {
        size: OUTPUT_SIZE.into(),
        refresh: 60_000,
    };
    output.create_global::<State>(&dh);
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        None,
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    let handle = event_loop.handle();
    // Clipboard text read on other threads comes back through the loop, so
    // those threads hold no event sink that would keep the host waiting on
    // a compositor that is gone.
    let (clipboard, clipboard_texts) = channel::channel::<String>();
    let mut state = State::new(Parts {
        dh: dh.clone(),
        handle: handle.clone(),
        sink: events,
        output,
        renderer,
        typist,
        clipboard,
    })
    .map_err(|error| {
        BackendError::Unavailable {
            reason: Unavailable::MissingLibrary,
            message: format!("the keyboard does not start: {error:?}; install the xkb-data package (Debian, Ubuntu) or xkeyboard-config"),
        }
    })?;

    let listening = ListeningSocket::bind_absolute(socket.clone())
        .map_err(|error| other(format!("cannot listen on {}: {error}", socket.display())))?;
    handle
        .insert_source(
            Generic::new(listening, Interest::READ, Trigger::Level),
            |_, listening, state| {
                while let Some(stream) = listening.accept()? {
                    if let Err(error) = state
                        .dh
                        .insert_client(stream, Arc::new(ClientState::default()))
                    {
                        tracing::warn!(%error, "cannot take a Wayland client");
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| BackendError::Failed(error.to_string().into()))?;
    // The display stays out of the loop's sources: the loop only wakes on
    // its file descriptor, and the clients are dispatched after each
    // iteration, where the display and the state can both be borrowed.
    let display_fd: OwnedFd = display
        .backend()
        .poll_fd()
        .try_clone_to_owned()
        .map_err(|error| BackendError::Failed(Box::new(error)))?;
    handle
        .insert_source(
            Generic::new(display_fd, Interest::READ, Trigger::Level),
            |_, _, _| Ok(PostAction::Continue),
        )
        .map_err(|error| BackendError::Failed(error.to_string().into()))?;
    handle
        .insert_source(inbox, |event, _, state| match event {
            ChannelEvent::Msg(command) => state.inbox.push_back(command),
            ChannelEvent::Closed => state.stopping = true,
        })
        .map_err(|error| BackendError::Failed(error.to_string().into()))?;
    handle
        .insert_source(clipboard_texts, |event, _, state| {
            if let ChannelEvent::Msg(text) = event {
                state.emit(Event::Clipboard(text));
            }
        })
        .map_err(|error| BackendError::Failed(error.to_string().into()))?;
    handle
        .insert_source(Timer::from_duration(FRAME), |deadline, _, state| {
            state.drain_inbox();
            state.tick();
            TimeoutAction::ToInstant(next_frame(deadline, Instant::now()))
        })
        .map_err(|error| BackendError::Failed(error.to_string().into()))?;

    match xwayland {
        None => state.x11 = X11::Off,
        Some(path) => match xwayland::blocker(path.as_deref()) {
            Some(problem) => state.x11 = X11::Absent(problem),
            None => {
                state.xwayland.path = path;
                state.start_xwayland(None);
            }
        },
    }
    let mut reported = false;
    while !state.stopping {
        if let Err(error) = event_loop.dispatch(Some(FRAME), &mut state) {
            tracing::warn!(%error, "the compositor's loop failed");
            break;
        }
        state.drain_inbox();
        if let Err(error) = display.dispatch_clients(&mut state) {
            tracing::warn!(%error, "dispatching Wayland clients failed");
            break;
        }
        state.drain_inbox();
        if let Err(error) = display.flush_clients() {
            tracing::debug!(%error, "flushing Wayland clients failed");
        }
        state.check_xwayland_timeout();
        if !reported && state.x11 != X11::Starting {
            reported = true;
            state.x11_announced = matches!(state.x11, X11::Ready(_));
            let _ = up.send(Ok(Up {
                socket: socket.clone(),
                x11: state.x11.clone(),
            }));
        }
    }
    // A client killed in the last turn (Xwayland's, when X11 was given up)
    // is disconnected by a dispatch. Removing its source kills it again,
    // and Smithay's client data panics on a second disconnect, so the
    // dispatch comes first.
    if let Err(error) = display.dispatch_clients(&mut state) {
        tracing::debug!(%error, "dispatching Wayland clients on the way out failed");
    }
    state.stop_xwayland();
    tracing::debug!("the compositor stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ticks follow the deadlines, not the end of the tick before, and a
    /// tick more than a period late skips to the next deadline after now.
    #[test]
    fn frame_ticks_keep_the_displays_pace() {
        let start = Instant::now();
        // A tick that took 5 ms still has the next one a period after its deadline.
        let late = start + Duration::from_millis(5);
        assert_eq!(next_frame(start, late), start + FRAME);
        // Three and a half periods late: the fourth deadline, no burst.
        let stalled = start + FRAME * 3 + FRAME / 2;
        assert_eq!(next_frame(start, stalled), start + FRAME * 4);
        // Exactly on a later deadline: the one after it.
        assert_eq!(next_frame(start, start + FRAME * 2), start + FRAME * 3);
    }
}
