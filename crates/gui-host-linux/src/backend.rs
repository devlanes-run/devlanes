//! Starting the compositor on its own thread, and the host's way to it.

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use devlanes_gui_host::{
    Backend, BackendControl, BackendError, Command, EventSink, Started, Unavailable,
};
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::calloop::channel::{self, Event as ChannelEvent};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, Interest, Mode as Trigger, PostAction};
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use smithay::utils::Transform;
use smithay::xwayland::{X11Wm, XWayland, XWaylandEvent};

use crate::runtime;
use crate::state::{ClientState, Parts, State, X11};
use crate::typing::Typist;
use crate::xwayland;

/// The frame timer's period: the refresh of a 60 Hz display.
const FRAME: Duration = Duration::from_millis(16);

/// How long the start waits for Xwayland before X11 apps are given up.
const XWAYLAND_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// private fallback, for tests.
    pub runtime_dir: Option<PathBuf>,
    /// Whether to start Xwayland for X11 apps where it can run.
    pub xwayland: bool,
}

impl LinuxOptions {
    /// Options for the GUI host on `port`, with Xwayland where it can run.
    pub fn new(port: u16) -> Self {
        Self {
            port,
            runtime_dir: None,
            xwayland: true,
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
        let xwayland = self.options.xwayland;
        std::thread::Builder::new()
            .name("devlanes-gui-compositor".into())
            .spawn(move || {
                let reply = up_tx.clone();
                if let Err(error) = run(socket, typist, xwayland, events, inbox, up_tx) {
                    // Only reaches the host when the start still waits.
                    let _ = reply.send(Err(error));
                }
            })
            .map_err(|error| BackendError::Failed(Box::new(error)))?;
        let up = match up_rx.recv_timeout(XWAYLAND_TIMEOUT + Duration::from_secs(5)) {
            Ok(up) => up?,
            Err(_) => {
                return Err(BackendError::Failed(
                    "the compositor did not come up".into(),
                ));
            }
        };
        let (x11_display, notes) = match up.x11 {
            X11::Ready(display) => (Some(display), Vec::new()),
            X11::Absent(reason) => (None, vec![xwayland::note(&reason)]),
            X11::Starting => (None, vec![xwayland::note("Xwayland did not start in time")]),
        };
        for note in &notes {
            tracing::warn!("{note}");
        }
        tracing::info!(socket = %up.socket.display(), ?x11_display, "Wayland display up");
        Ok(Started {
            control: Box::new(Control { commands }),
            env: runtime::unit_env(&up.socket, x11_display),
            real_desktop: false,
            notes,
        })
    }
}

/// The host's way to the compositor's thread.
struct Control {
    commands: channel::Sender<Command>,
}

impl BackendControl for Control {
    /// Queues `command` for the compositor's loop, which wakes for it.
    fn send(&mut self, command: Command) {
        // A loop that ended has nothing to apply it to; the host sees the
        // event sink close.
        let _ = self.commands.send(command);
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
/// loop until the host drops its control or goes away.
fn run(
    socket: PathBuf,
    typist: Typist,
    xwayland: bool,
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
    let mut state = State::new(Parts {
        dh: dh.clone(),
        handle: handle.clone(),
        sink: events,
        output,
        renderer,
        typist,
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
        .insert_source(Timer::from_duration(FRAME), |_, _, state| {
            state.drain_inbox();
            state.tick();
            TimeoutAction::ToDuration(FRAME)
        })
        .map_err(|error| BackendError::Failed(error.to_string().into()))?;

    state.x11 = match (xwayland, xwayland::blocker()) {
        (false, _) => X11::Absent("Xwayland is turned off for this host".to_owned()),
        (true, Some(reason)) => X11::Absent(reason),
        (true, None) => start_xwayland(&mut state),
    };
    let mut reported = false;
    let report = |state: &State| {
        if state.x11 != X11::Starting {
            let _ = up.send(Ok(Up {
                socket: socket.clone(),
                x11: state.x11.clone(),
            }));
            return true;
        }
        false
    };
    let started = std::time::Instant::now();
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
        if !reported {
            if started.elapsed() > XWAYLAND_TIMEOUT && state.x11 == X11::Starting {
                state.x11 = X11::Absent("Xwayland did not start within 10 seconds".to_owned());
            }
            reported = report(&state);
        }
    }
    tracing::debug!("the compositor stopped");
    Ok(())
}

/// Starts Xwayland with its window manager once it is ready. Smithay starts
/// it with only `PATH` and `XDG_RUNTIME_DIR` of this process's variables, so
/// the control token never reaches it.
fn start_xwayland(state: &mut State) -> X11 {
    let spawned = XWayland::spawn(
        &state.dh,
        None,
        std::iter::empty::<(String, String)>(),
        true,
        // Standard output carries the ready line; Xwayland's logs go to
        // standard error with the host's.
        std::process::Stdio::null(),
        std::process::Stdio::inherit(),
        |_| (),
    );
    let (xwayland, client) = match spawned {
        Ok(spawned) => spawned,
        Err(error) => return X11::Absent(format!("Xwayland did not start: {error}")),
    };
    let inserted =
        state
            .handle
            .clone()
            .insert_source(xwayland, move |event, _, state| match event {
                XWaylandEvent::Ready {
                    x11_socket,
                    display_number,
                } => match X11Wm::start_wm(state.handle.clone(), x11_socket, client.clone()) {
                    Ok(wm) => {
                        state.xwm = Some(wm);
                        state.x11 = X11::Ready(display_number);
                    }
                    Err(error) => {
                        state.x11 =
                            X11::Absent(format!("its window manager did not start: {error}"));
                    }
                },
                XWaylandEvent::Error => {
                    if state.x11 == X11::Starting {
                        state.x11 = X11::Absent("Xwayland exited while starting".to_owned());
                    } else {
                        tracing::warn!("Xwayland exited; X11 apps of this service stop");
                        state.xwm = None;
                    }
                }
            });
    match inserted {
        Ok(_) => X11::Starting,
        Err(error) => X11::Absent(format!("Xwayland did not start: {error}")),
    }
}
