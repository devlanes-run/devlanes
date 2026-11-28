//! Where the Wayland socket goes, and the variables the unit gets.

use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The longest path a Unix socket address holds: `sun_path` is 108 bytes
/// with the terminating NUL.
const MAX_SOCKET_PATH: usize = 107;

/// The variable that names the runtime directory.
const RUNTIME_DIR_ENV: &str = "XDG_RUNTIME_DIR";

/// Inherited variables the unit must not keep: `WAYLAND_SOCKET` would hand
/// it a connection to another compositor; the toolkit choices and the
/// desktop names describe the session the shell came from, which a GUI
/// service does not run in (`GDK_BACKEND=x11` from that shell would also
/// send GTK to an X server this host may not have). Only inherited values
/// go: a value the service's config sets is kept.
pub(crate) const REMOVED: [&str; 5] = [
    "WAYLAND_SOCKET",
    "GDK_BACKEND",
    "QT_QPA_PLATFORM",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_DESKTOP",
];

/// Why no socket path could be found, for `Unavailable::Other`.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RuntimeError {
    /// No private directory for the socket.
    #[error(
        "there is no private directory for the GUI service's Wayland socket: {runtime}, and {fallback} {reason}; set XDG_RUNTIME_DIR to a directory only this user can use"
    )]
    NoDirectory {
        /// What is wrong with `XDG_RUNTIME_DIR`.
        runtime: String,
        /// The fallback directory.
        fallback: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The path is too long for a Unix socket.
    #[error(
        "the Wayland socket path {0} is longer than the 107 bytes a Unix socket allows; set XDG_RUNTIME_DIR to a shorter directory"
    )]
    TooLong(String),
}

/// The socket file name for the GUI host on `port`, or for this process
/// when the port is not known yet (port 0).
pub(crate) fn socket_file(port: u16) -> String {
    match port {
        0 => format!("devlanes-gui-pid{}", std::process::id()),
        port => format!("devlanes-gui-{port}"),
    }
}

/// The path of the socket `name` in the runtime directory: `dir` when given,
/// else `XDG_RUNTIME_DIR` when it is a directory private to this user, else
/// `devlanes-gui-UID` in the temporary directory, created private.
pub(crate) fn socket_path(dir: Option<&Path>, name: &str) -> Result<PathBuf, RuntimeError> {
    let dir = match dir {
        Some(dir) => dir.to_owned(),
        None => runtime_dir()?,
    };
    let path = dir.join(name);
    if path.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(RuntimeError::TooLong(path.display().to_string()));
    }
    Ok(path)
}

/// `XDG_RUNTIME_DIR` when it is usable, else the private fallback.
fn runtime_dir() -> Result<PathBuf, RuntimeError> {
    let runtime = match std::env::var_os(RUNTIME_DIR_ENV).filter(|dir| !dir.is_empty()) {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            match private(&dir) {
                Ok(()) => return Ok(dir),
                Err(reason) => format!("XDG_RUNTIME_DIR ({}) {reason}", dir.display()),
            }
        }
        None => "XDG_RUNTIME_DIR is not set".to_owned(),
    };
    let fallback = std::env::temp_dir().join(format!(
        "devlanes-gui-{}",
        rustix::process::getuid().as_raw()
    ));
    // Another account may have made it first; `private` then refuses it.
    let created = std::fs::DirBuilder::new().mode(0o700).create(&fallback);
    let checked = match created {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
            Err(format!("cannot be created: {error}"))
        }
        _ => private(&fallback),
    };
    checked
        .map(|()| fallback.clone())
        .map_err(|reason| RuntimeError::NoDirectory {
            runtime,
            fallback: fallback.display().to_string(),
            reason,
        })
}

/// Whether `dir` is a directory (not a link) owned by this user that no
/// other account can enter; the reason when it is not.
fn private(dir: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(dir).map_err(|error| format!("cannot be read: {error}"))?;
    if !meta.is_dir() {
        return Err("is not a directory".to_owned());
    }
    if meta.uid() != rustix::process::getuid().as_raw() {
        return Err("belongs to another user".to_owned());
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err("can be reached by other users".to_owned());
    }
    Ok(())
}

/// The variables the unit gets for a compositor at `socket`, with Xwayland
/// on `display` when it runs: `None` removes an inherited variable.
pub(crate) fn unit_env(socket: &Path, display: Option<u32>) -> Vec<(String, Option<String>)> {
    let mut env = vec![
        // A path, since the unit's XDG_RUNTIME_DIR may not be the one the
        // socket is in (the fallback, or a unit whose config sets another).
        (
            "WAYLAND_DISPLAY".to_owned(),
            Some(socket.display().to_string()),
        ),
        // Electron picks Wayland only with it; without it, it looks for X11.
        ("XDG_SESSION_TYPE".to_owned(), Some("wayland".to_owned())),
        // WebKitGTK's DMA-BUF renderer has nothing to share buffers with on a
        // compositor without linux-dmabuf; off, scrolling took half the CPU.
        (
            "WEBKIT_DISABLE_DMABUF_RENDERER".to_owned(),
            Some("1".to_owned()),
        ),
        (
            "DISPLAY".to_owned(),
            display.map(|display| format!(":{display}")),
        ),
    ];
    env.extend(REMOVED.iter().map(|name| ((*name).to_owned(), None)));
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The socket is named after the port, and a path too long for a socket
    /// address is refused with a reason that says what to do.
    #[test]
    fn socket_paths_fit_a_socket_address() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = socket_path(Some(dir.path()), &socket_file(41234)).expect("path");
        assert!(path.ends_with("devlanes-gui-41234"));
        let long = dir.path().join("d".repeat(120));
        let error = socket_path(Some(&long), "s").expect_err("too long");
        assert!(error.to_string().contains("XDG_RUNTIME_DIR"));
    }

    /// A directory others can reach is not private; a 0700 one is.
    #[test]
    fn only_private_directories_hold_the_socket() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        assert!(private(dir.path()).is_err());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod");
        assert_eq!(private(dir.path()), Ok(()));
    }

    /// Without Xwayland the unit loses an inherited `DISPLAY`; with it, it
    /// gets the host's own display.
    #[test]
    fn display_follows_xwayland() {
        let socket = Path::new("/run/user/1000/devlanes-gui-1");
        let without = unit_env(socket, None);
        assert!(without.contains(&("DISPLAY".to_owned(), None)));
        let with = unit_env(socket, Some(3));
        assert!(with.contains(&("DISPLAY".to_owned(), Some(":3".to_owned()))));
        assert!(with.contains(&("WAYLAND_DISPLAY".to_owned(), Some(socket.display().to_string()))));
        assert!(with.contains(&("WAYLAND_SOCKET".to_owned(), None)));
    }
}
