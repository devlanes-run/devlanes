//! GUI services (`gui: true`), as this build sets them up: on in every
//! build, with the GUI backend of this OS (`linux` on Linux, `windows` on
//! Windows, none on macOS, where a GUI service runs without a GUI host and
//! its windows stay on this machine's desktop).

use std::path::PathBuf;

use devlanes_daemon::gui::GuiOptions;

/// In a debug build, replaces this OS's backend, as `devlanes-gui host
/// --backend` takes it: `test-pattern`, this OS's own, or any other value
/// for none, as on an OS without a backend. Tests use it; release builds
/// never read it.
pub(crate) const BACKEND_ENV: &str = "DEVLANES_GUI_BACKEND";

/// The backend of this OS: the headless compositor on Linux, the user's
/// desktop on Windows, none elsewhere.
const OS_BACKEND: Option<&str> = if cfg!(target_os = "linux") {
    Some("linux")
} else if cfg!(windows) {
    Some("windows")
} else {
    None
};

/// GUI services for the daemon: [`backend`], and `devlanes-gui` next to the
/// running executable.
pub(crate) async fn options() -> GuiOptions {
    let program = tokio::task::spawn_blocking(program)
        .await
        .unwrap_or_else(|_| PathBuf::from(devlanes_update::install::GUI_BINARY));
    let backend = backend();
    let desktop_check = desktop_check(backend.as_deref());
    GuiOptions {
        backend,
        program,
        desktop_check,
    }
}

/// For the Windows backend, which shows the user's own desktop: the check
/// that this daemon can run it now.
fn desktop_check(backend: Option<&str>) -> Option<fn() -> Option<&'static str>> {
    #[cfg(windows)]
    if backend == Some("windows") {
        return Some(windows_desktop_problem);
    }
    let _ = backend;
    None
}

/// Why this daemon cannot run the Windows GUI host now: it runs as
/// administrator (also an administrator account without UAC, and when the
/// answer cannot be read), or outside the signed-in user's desktop session.
#[cfg(windows)]
fn windows_desktop_problem() -> Option<&'static str> {
    if devlanes_sys_windows::token::elevated().unwrap_or(true) {
        return Some(devlanes_proto::GUI_HOSTLESS_ELEVATED);
    }
    if !devlanes_sys_windows::cert::interactive_desktop().unwrap_or(false) {
        return Some(devlanes_proto::GUI_HOSTLESS_NO_DESKTOP);
    }
    None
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
        None => OS_BACKEND.map(str::to_owned),
    }
}

/// The backend for the `requested` one: the test pattern runs everywhere
/// and this OS's own here; any other name means none.
fn chosen(requested: String) -> Option<String> {
    let os_backend = OS_BACKEND == Some(requested.as_str());
    (requested == "test-pattern" || os_backend).then_some(requested)
}

/// `devlanes-gui` next to the running `devlanes`, where every install puts
/// it. Blocking: it resolves links.
pub(crate) fn program() -> PathBuf {
    let exe = devlanes_update::running_exe().unwrap_or_else(|_| PathBuf::from("devlanes"));
    exe.with_file_name(devlanes_update::install::GUI_BINARY)
}
