//! The Windows backend under a real host core over loopback TCP, with the
//! fixture app's windows on this machine's desktop. Every test needs a
//! signed-in desktop session and is ignored by default.
//!
//! The unit is this test process: its tree holds every fixture it starts,
//! restarted ones included, as a service's tree holds its app.
//!
//! `capture` only opens windows, without taking the focus, and watches
//! them; `input` moves the real pointer and types into the fixture, so it
//! runs only where nobody uses the desktop (CI) or with the user's consent.
#![cfg(windows)]

mod capture;
mod input;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use devlanes_gui_client::{Client, ClientOptions, Events, connect};
use devlanes_gui_host::{ServeError, ServeOptions, serve, start_backend};
use devlanes_gui_host_windows::WindowsBackend;
use devlanes_gui_proto::{Role, Token, WindowInfo};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// The control token of every test host.
const TOKEN: &str = "0123456789abcdef";

/// Longest a test waits for anything.
const PATIENCE: Duration = Duration::from_secs(30);

/// A Windows backend served on loopback, told that this process is the unit.
pub struct Host {
    /// Where it listens.
    pub address: std::net::SocketAddr,
    served: JoinHandle<Result<(), ServeError>>,
    shutdown: CancellationToken,
    /// The control connection, held so the host keeps the unit's identity.
    pub control: Client,
    _control_events: Events,
}

impl Host {
    /// Starts the backend and tells it the unit is this process.
    pub async fn start() -> Self {
        // The backend's log goes with a failing test's output.
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(
                "devlanes_gui_host_windows=debug,devlanes_gui_host=info",
            ))
            .with_test_writer()
            .try_init();
        // A CI runner's user is an administrator; these tests drive only
        // the fixture, which runs as the same user.
        let running = start_backend(WindowsBackend::allowing_elevated())
            .await
            .expect("the backend starts in a desktop session");
        assert!(running.real_desktop());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let address = listener.local_addr().expect("an address");
        let mut options = ServeOptions::new("acme:desktop");
        options.control_token = Some(Token::new(TOKEN));
        let shutdown = options.shutdown.clone();
        let served = tokio::spawn(serve(listener, running, options));
        let (control, control_events) = connect_to(address, Role::Control).await;
        let me = std::process::id();
        let start = devlanes_sys_windows::proc::start_time(me)
            .expect("reads the process table")
            .expect("this process");
        control
            .unit_process(me, start, None)
            .expect("tells the unit");
        Self {
            address,
            served,
            shutdown,
            control,
            _control_events: control_events,
        }
    }

    /// A client of `role`.
    pub async fn connect(&self, role: Role) -> (Client, Events) {
        connect_to(self.address, role).await
    }

    /// The window titled `title` once the host has it.
    pub async fn titled(&self, title: &str) -> WindowInfo {
        let wait = async {
            loop {
                let (tool, _events) = self.connect(Role::Tool).await;
                let found = tool
                    .welcome()
                    .windows
                    .iter()
                    .find(|w| w.title == title)
                    .cloned();
                tool.close();
                if let Some(window) = found {
                    return window;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(PATIENCE, wait)
            .await
            .unwrap_or_else(|_| panic!("no window titled {title:?}"))
    }

    /// Stops the host and checks it ended cleanly.
    pub async fn stop(self) {
        self.shutdown.cancel();
        let result = tokio::time::timeout(PATIENCE, self.served)
            .await
            .expect("the host stops")
            .expect("the host task did not panic");
        assert!(result.is_ok(), "{result:?}");
    }
}

/// A client of `role` at `address`.
async fn connect_to(address: std::net::SocketAddr, role: Role) -> (Client, Events) {
    let mut options = ClientOptions::new(role, "ci", "windows backend test");
    if role == Role::Control {
        options = options.with_token(Token::new(TOKEN));
    }
    tokio::time::timeout(PATIENCE, connect(address, options))
        .await
        .expect("connects in time")
        .expect("the host welcomes the client")
}

/// The fixture app, built once: `DEVLANES_GUI_FIXTURE` when set, else next
/// to this test's target directory, built with cargo when missing.
pub fn fixture() -> &'static Path {
    static FIXTURE: OnceLock<PathBuf> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        if let Some(path) = std::env::var_os("DEVLANES_GUI_FIXTURE").filter(|v| !v.is_empty()) {
            return PathBuf::from(path);
        }
        // target/debug/deps/it-HASH.exe -> target/debug/devlanes-gui-fixture.exe
        let exe = std::env::current_exe().expect("the test binary");
        let dir = exe
            .parent()
            .and_then(Path::parent)
            .expect("the target directory");
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let status = std::process::Command::new(cargo)
            .args(["build", "-p", "devlanes-gui-fixture"])
            .status()
            .expect("runs cargo");
        assert!(
            status.success(),
            "cargo build -p devlanes-gui-fixture failed"
        );
        dir.join("devlanes-gui-fixture.exe")
    })
}
