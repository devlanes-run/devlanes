//! GUI services (`gui: true`), as this build sets them up: on in every
//! build, with the GUI backend of this OS (`linux` on Linux, none on macOS
//! and Windows, where a GUI service runs without a GUI host and its windows
//! stay on this machine's desktop).

use std::path::PathBuf;

use devlanes_daemon::gui::GuiOptions;

/// In a debug build, replaces this OS's backend, as `devlanes-gui host
/// --backend` takes it: `test-pattern`, `linux` on Linux, or any other value
/// for none, as on an OS without a backend. Tests use it; release builds
/// never read it.
pub(crate) const BACKEND_ENV: &str = "DEVLANES_GUI_BACKEND";

/// The backend of a Linux machine, the headless compositor.
const LINUX: &str = "linux";

/// GUI services for the daemon: [`backend`], and `devlanes-gui` next to the
/// running executable.
pub(crate) async fn options() -> GuiOptions {
    let program = tokio::task::spawn_blocking(program)
        .await
        .unwrap_or_else(|_| PathBuf::from(devlanes_update::install::GUI_BINARY));
    GuiOptions {
        backend: backend(),
        program,
    }
}

/// The backend GUI hosts run on this machine, or `None` when this OS has
/// none and GUI services run without a host: [`BACKEND_ENV`] in a debug
/// build that sets it, otherwise this OS's.
fn backend() -> Option<String> {
    let requested = cfg!(debug_assertions)
        .then(|| std::env::var(BACKEND_ENV).ok())
        .flatten()
        .filter(|backend| !backend.is_empty());
    match requested {
        Some(requested) => chosen(requested),
        None => cfg!(target_os = "linux").then(|| LINUX.to_owned()),
    }
}

/// The backend for the `requested` one: the test pattern runs everywhere
/// and `linux` on Linux; any other name means none.
fn chosen(requested: String) -> Option<String> {
    let os_backend = cfg!(target_os = "linux") && requested == LINUX;
    (requested == "test-pattern" || os_backend).then_some(requested)
}

/// `devlanes-gui` next to the running `devlanes`, where every install puts
/// it. Blocking: it resolves links.
pub(crate) fn program() -> PathBuf {
    let exe = devlanes_update::running_exe().unwrap_or_else(|_| PathBuf::from("devlanes"));
    exe.with_file_name(devlanes_update::install::GUI_BINARY)
}
