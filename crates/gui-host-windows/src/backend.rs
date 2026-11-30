//! Starting the backend: the checks that it can run here, the desktop
//! thread, and the host's way to it.

use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use devlanes_gui_host::{
    Backend, BackendControl, BackendError, Command, EventSink, Started, Unavailable, Wait,
};
use devlanes_sys_windows::capture::{self, CaptureDevice};
use devlanes_sys_windows::desktop::Waker;
use devlanes_sys_windows::{cert, token};

use crate::host;
use crate::timer::Timer;

/// How long dropping the control waits for the desktop thread, which lets
/// go of held keys and buttons on its way out.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// The unit's windows on this machine's desktop, before the backend starts.
#[derive(Debug, Default)]
pub struct WindowsBackend {
    /// Starts also when this process is elevated, for tests on machines
    /// whose only account is an administrator (CI runners).
    allow_elevated: bool,
    /// The host core's schedule waits on the async runtime's timer instead
    /// of a high-resolution one, for measuring the difference.
    runtime_timer: bool,
}

impl WindowsBackend {
    /// The backend of this machine's desktop.
    pub fn new() -> Self {
        Self::default()
    }

    /// The backend of this machine's desktop that also starts in an elevated
    /// process, for the tests of this crate on CI runners, whose user is an
    /// administrator. Only the `testing` feature has it, and `devlanes-gui`
    /// never asks for it.
    #[cfg(feature = "testing")]
    pub fn allowing_elevated() -> Self {
        Self {
            allow_elevated: true,
            ..Self::default()
        }
    }

    /// This backend with the host core's schedule on the async runtime's
    /// timer, as without a backend's own, for the frame rate example. Only
    /// the `testing` feature has it.
    #[cfg(feature = "testing")]
    pub fn with_runtime_timer(self) -> Self {
        Self {
            runtime_timer: true,
            ..self
        }
    }
}

/// Whether a GUI host can run in this process: it must be in the signed-in
/// user's interactive session, where windows are, and not elevated, since
/// an elevated host would drive the user's programs with administrator
/// rights and Windows keeps elevated processes' input apart.
pub fn check() -> Result<(), BackendError> {
    checked(false)
}

/// [`check`], leaving out the elevation when `allow_elevated`.
fn checked(allow_elevated: bool) -> Result<(), BackendError> {
    let unavailable = |reason, message: &str| BackendError::Unavailable {
        reason,
        message: message.to_owned(),
    };
    match cert::interactive_desktop() {
        Ok(true) => {}
        Ok(false) => {
            return Err(unavailable(
                Unavailable::NoDesktopSession,
                "this process runs outside the signed-in user's desktop session, such as in a service or an SSH session",
            ));
        }
        Err(error) => {
            return Err(BackendError::Unavailable {
                reason: Unavailable::NoDesktopSession,
                message: format!("cannot tell whether this process has a desktop: {error}"),
            });
        }
    }
    // An answer that cannot be read counts as elevated.
    if !allow_elevated && token::elevated().unwrap_or(true) {
        return Err(unavailable(
            Unavailable::Elevated,
            "this process runs as administrator",
        ));
    }
    if !capture::supported() {
        return Err(unavailable(
            Unavailable::NoCapture,
            "Windows.Graphics.Capture is not supported here",
        ));
    }
    Ok(())
}

impl Backend for WindowsBackend {
    /// Checks the session, then starts the desktop thread, which starts
    /// the clipboard thread, and waits until both run.
    fn start(self: Box<Self>, events: EventSink) -> Result<Started, BackendError> {
        checked(self.allow_elevated)?;
        let device =
            Arc::new(CaptureDevice::new().map_err(|error| BackendError::Failed(Box::new(error)))?);
        let (commands, inbox) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let (waker, shared, thread) = host::start(events, device, inbox, done_tx)
            .map_err(|error| BackendError::Failed(Box::new(error)))?;
        let timer = if self.runtime_timer {
            None
        } else {
            Timer::start()
                .inspect_err(|error| {
                    tracing::warn!(%error, "no high-resolution timer; using the runtime's");
                })
                .ok()
        };
        tracing::info!(fine_timer = timer.is_some(), "desktop backend up");
        Ok(Started {
            control: Box::new(Control {
                commands: Some(commands),
                waker,
                shared,
                timer,
                done,
                thread: Some(thread),
            }),
            env: Vec::new(),
            real_desktop: true,
            x11: None,
        })
    }
}

/// The host's way to the desktop thread.
struct Control {
    commands: Option<mpsc::Sender<Command>>,
    waker: Waker,
    /// What the desktop thread shares, whose frozen flag a freeze sets here.
    shared: Arc<host::Shared>,
    /// The host core's waits, finer than the runtime's 15.6 ms tick.
    timer: Option<Timer>,
    /// Says the thread ended.
    done: mpsc::Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl BackendControl for Control {
    /// Queues `command` and wakes the thread. A freeze is also marked at
    /// once, so text the thread is typing stops at its next chunk.
    fn send(&mut self, command: Command) {
        if matches!(command, Command::Frozen) {
            self.shared.freeze();
        }
        if let Some(commands) = &self.commands
            && commands.send(command).is_ok()
        {
            self.waker.wake();
        }
    }

    /// On the high-resolution timer, while it works.
    fn wait_until(&self, at: std::time::Instant) -> Option<Wait> {
        self.timer.as_ref()?.wait_until(at)
    }
}

impl Drop for Control {
    /// Closes the channel, which ends the thread, and waits a moment for it.
    fn drop(&mut self) {
        self.commands = None;
        self.waker.wake();
        if self.done.recv_timeout(STOP_WAIT).is_ok()
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}
