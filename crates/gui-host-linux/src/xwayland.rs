//! Whether Xwayland can run here, and the note when it cannot.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The directory X servers put their sockets in.
const SOCKET_DIR: &str = "/tmp/.X11-unix";

/// Why X11 apps will not start, as a note on the unit.
pub(crate) fn note(reason: &str) -> String {
    format!("X11 apps will not start in this GUI service: {reason}")
}

/// The reason Xwayland cannot start here, checked before trying: the binary
/// missing from `PATH`, or a socket directory it cannot write to.
pub(crate) fn blocker() -> Option<String> {
    if find_binary().is_none() {
        return Some(
            "Xwayland is not installed (the xwayland package on Debian, Ubuntu and Alpine, xorg-x11-server-Xwayland on Fedora, xorg-xwayland on Arch)"
                .to_owned(),
        );
    }
    let dir = Path::new(SOCKET_DIR);
    // A missing directory is created by the server's start.
    if dir.exists() && rustix::fs::access(dir, rustix::fs::Access::WRITE_OK).is_err() {
        return Some(format!(
            "{SOCKET_DIR} is read-only here (as on WSLg), so Xwayland cannot create its socket"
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
