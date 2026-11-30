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

/// Why this daemon cannot run the Windows GUI host now ([`desktop_problem`]).
#[cfg(windows)]
fn windows_desktop_problem() -> Option<&'static str> {
    desktop_problem(
        devlanes_sys_windows::token::elevated(),
        devlanes_sys_windows::cert::interactive_desktop(),
    )
}

/// Why a daemon that is `elevated` and has a `desktop` session or not, as
/// it read them, cannot run the Windows GUI host: it runs as administrator
/// (also an administrator account without UAC), or outside the signed-in
/// user's desktop session. It fails closed: when either cannot be read the
/// answer is [`devlanes_proto::GUI_HOSTLESS_CANNOT_TELL`], so the service runs
/// without its host, and the error goes to the daemon's log, since telling
/// the user to restart elsewhere would be advice for a state nobody saw.
#[cfg(any(windows, test))]
fn desktop_problem(
    elevated: std::io::Result<bool>,
    desktop: std::io::Result<bool>,
) -> Option<&'static str> {
    match elevated {
        Ok(true) => return Some(devlanes_proto::GUI_HOSTLESS_ELEVATED),
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(%error, "cannot tell whether the daemon runs as administrator; GUI services run without their GUI host");
            return Some(devlanes_proto::GUI_HOSTLESS_CANNOT_TELL);
        }
    }
    match desktop {
        Ok(true) => None,
        Ok(false) => Some(devlanes_proto::GUI_HOSTLESS_NO_DESKTOP),
        Err(error) => {
            tracing::warn!(%error, "cannot tell whether the daemon runs in the desktop session; GUI services run without their GUI host");
            Some(devlanes_proto::GUI_HOSTLESS_CANNOT_TELL)
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Each answer gives its reason, and a check that cannot be read gives
    /// the one that says so, never another state: the service still runs
    /// without its host.
    #[test]
    fn a_check_that_cannot_be_read_is_its_own_reason() {
        let failed = || Err(std::io::Error::other("access denied"));
        assert_eq!(desktop_problem(Ok(false), Ok(true)), None);
        assert_eq!(
            desktop_problem(Ok(true), Ok(true)),
            Some(devlanes_proto::GUI_HOSTLESS_ELEVATED)
        );
        assert_eq!(
            desktop_problem(Ok(false), Ok(false)),
            Some(devlanes_proto::GUI_HOSTLESS_NO_DESKTOP)
        );
        assert_eq!(
            desktop_problem(failed(), Ok(true)),
            Some(devlanes_proto::GUI_HOSTLESS_CANNOT_TELL)
        );
        assert_eq!(
            desktop_problem(Ok(false), failed()),
            Some(devlanes_proto::GUI_HOSTLESS_CANNOT_TELL)
        );
        // Elevated is reason enough; the desktop read does not change it.
        assert_eq!(
            desktop_problem(Ok(true), failed()),
            Some(devlanes_proto::GUI_HOSTLESS_ELEVATED)
        );
    }
}
