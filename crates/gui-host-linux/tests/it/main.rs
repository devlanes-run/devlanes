//! The Linux backend under a real host core over loopback TCP, with real
//! Wayland clients: the fixture app for the conformance suite, a client of
//! this test's own for xdg popups, the clipboard and a client that stops
//! reading, and foot where it is installed.
//!
//! Every client gets the test compositor's socket and never the machine's
//! own display: the fixture loses `DISPLAY` and `WAYLAND_DISPLAY` unless the
//! backend set them. The backend is Linux only, and so are these tests.
#![cfg(target_os = "linux")]

mod client;
mod conformance;
mod x11;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use devlanes_gui_client::{Client, ClientOptions, Events, connect};
use devlanes_gui_codec::EncoderBackend;
use devlanes_gui_host::{RunningBackend, ServeError, ServeOptions, serve, start_backend};
use devlanes_gui_host_linux::{LinuxBackend, LinuxOptions};
use devlanes_gui_proto::{Role, Token, X11Problem};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// The control token of every test host.
const TOKEN: &str = "0123456789abcdef";

/// Longest a test waits for anything.
const PATIENCE: Duration = Duration::from_secs(30);

/// A Linux backend served on loopback.
pub struct Host {
    /// Where it listens.
    pub address: std::net::SocketAddr,
    /// The variables the unit gets, `None` removing one.
    pub env: Vec<(String, Option<String>)>,
    /// Why X11 apps cannot start, when they cannot.
    pub x11: Option<X11Problem>,
    /// The Wayland socket.
    pub socket: PathBuf,
    served: JoinHandle<Result<(), ServeError>>,
    shutdown: CancellationToken,
    _runtime: tempfile::TempDir,
}

impl Host {
    /// Starts a backend, with Xwayland when `xwayland` and it can run here,
    /// and serves it offering `encoders` (the default, `raw`, when empty).
    pub async fn start(xwayland: bool, encoders: Vec<std::sync::Arc<dyn EncoderBackend>>) -> Self {
        Self::start_with(xwayland, None, encoders).await
    }

    /// [`Host::start`], with Xwayland looked up in `xwayland_path` instead
    /// of this process's `PATH` when it is set.
    pub async fn start_with(
        xwayland: bool,
        xwayland_path: Option<std::ffi::OsString>,
        encoders: Vec<std::sync::Arc<dyn EncoderBackend>>,
    ) -> Self {
        let runtime = tempfile::Builder::new()
            .prefix("dlg")
            .tempdir_in("/tmp")
            .expect("a runtime directory");
        std::fs::set_permissions(
            runtime.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .expect("a private runtime directory");
        let options = LinuxOptions {
            port: 0,
            runtime_dir: Some(runtime.path().to_owned()),
            xwayland,
            xwayland_path,
        };
        let running: RunningBackend = start_backend(LinuxBackend::new(options))
            .await
            .expect("the compositor starts");
        let env = running.env().to_vec();
        let x11 = running.x11().cloned();
        let socket = env
            .iter()
            .find(|(name, _)| name == "WAYLAND_DISPLAY")
            .and_then(|(_, value)| value.clone())
            .map(PathBuf::from)
            .expect("a Wayland socket");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let address = listener.local_addr().expect("an address");
        let mut serve_options = ServeOptions::new("acme:desktop");
        serve_options.control_token = Some(Token::new(TOKEN));
        if !encoders.is_empty() {
            serve_options.encoders = encoders;
        }
        let shutdown = serve_options.shutdown.clone();
        let served = tokio::spawn(serve(listener, running, serve_options));
        Self {
            address,
            env,
            x11,
            socket,
            served,
            shutdown,
            _runtime: runtime,
        }
    }

    /// Whether X11 apps run here; prints why not when they do not. Where
    /// `DEVLANES_REQUIRE_X11` is set (the Linux CI job), they must.
    pub fn has_x11(&self) -> bool {
        let display = self
            .env
            .iter()
            .any(|(name, value)| name == "DISPLAY" && value.is_some());
        if !display {
            let why = self
                .x11
                .as_ref()
                .map_or_else(|| "no reason given".to_owned(), |p| format!("{p:?}"));
            assert!(
                std::env::var_os("DEVLANES_REQUIRE_X11").is_none_or(|v| v.is_empty()),
                "X11 is required here: {why}"
            );
            eprintln!("skipped the X11 part: {why}");
        }
        display
    }

    /// A client of `role`.
    pub async fn connect(&self, role: Role) -> (Client, Events) {
        let mut options = ClientOptions::new(role, "ci", "linux backend test");
        if role == Role::Control {
            options = options.with_token(Token::new(TOKEN));
        }
        tokio::time::timeout(PATIENCE, connect(self.address, options))
            .await
            .expect("connects in time")
            .expect("the host welcomes the client")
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

/// The fixture app, built once: `DEVLANES_GUI_FIXTURE` when set, else next
/// to this test's target directory, built with cargo when missing.
pub fn fixture() -> &'static Path {
    static FIXTURE: OnceLock<PathBuf> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        if let Some(path) = std::env::var_os("DEVLANES_GUI_FIXTURE").filter(|v| !v.is_empty()) {
            return PathBuf::from(path);
        }
        // target/debug/deps/it-HASH -> target/debug/devlanes-gui-fixture
        let exe = std::env::current_exe().expect("the test binary");
        let dir = exe
            .parent()
            .and_then(Path::parent)
            .expect("the target directory");
        // Built every run, so a changed fixture never runs stale; cargo
        // returns at once when it is up to date.
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let status = std::process::Command::new(cargo)
            .args(["build", "-p", "devlanes-gui-fixture"])
            .status()
            .expect("runs cargo");
        assert!(
            status.success(),
            "cargo build -p devlanes-gui-fixture failed"
        );
        dir.join("devlanes-gui-fixture")
    })
}

/// A host that stops leaves none of its files: the Wayland socket and its
/// lock, and Xwayland's socket and lock where it ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_host_leaves_no_files() {
    let host = Host::start(true, Vec::new()).await;
    let socket = host.socket.clone();
    let lock = PathBuf::from(format!("{}.lock", socket.display()));
    let mut files = vec![socket.clone(), lock];
    if host.has_x11() {
        let display = host
            .env
            .iter()
            .find(|(name, _)| name == "DISPLAY")
            .and_then(|(_, value)| value.clone())
            .expect("a display");
        let number = display.trim_start_matches(':');
        files.push(PathBuf::from(format!("/tmp/.X11-unix/X{number}")));
        files.push(PathBuf::from(format!("/tmp/.X{number}-lock")));
    }
    assert!(socket.exists(), "the socket is there while the host runs");
    host.stop().await;
    let left: Vec<&PathBuf> = files.iter().filter(|file| file.exists()).collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}
