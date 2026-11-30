//! `devlanes doctor` without a daemon: the checks this process can make on its
//! own, in the shape of the daemon's doctor data plus `running: false`. Nothing
//! here starts a daemon or prompts.

use std::path::Path;

use devlanes_client::Paths;
use devlanes_daemon::shared_library::{LoaderFailure, loader_failure};
use serde_json::{Value, json};

/// Doctor facts gathered locally: home and socket paths, the home's permissions,
/// the user config on disk, the CA and its trust, processes on the proxy ports,
/// and the hosts helper's version when it is installed.
pub async fn facts(paths: &Paths) -> Value {
    let home = paths.home.clone();
    let config_path = home.join("config.yaml");
    let (user_config, proxy_ports) =
        tokio::task::spawn_blocking(move || (user_config(&config_path), proxy_ports(&config_path)))
            .await
            .unwrap_or((Value::Null, Vec::new()));
    let home_check = {
        let home = paths.home.clone();
        tokio::task::spawn_blocking(move || home_check(&home))
            .await
            .unwrap_or(Value::Null)
    };
    let port_holders = {
        let ports = proxy_ports.clone();
        tokio::task::spawn_blocking(move || port_holders(&ports))
            .await
            .unwrap_or_default()
    };
    #[cfg_attr(unix, expect(unused_mut, reason = "Windows adds facts"))]
    let mut facts = json!({
        "running": false,
        "version": env!("CARGO_PKG_VERSION"),
        "home": paths.home,
        "socket": paths.socket,
        "db_path": paths.db,
        "home_check": home_check,
        "sandbox": {
            "codex_sandbox": std::env::var_os("CODEX_SANDBOX").is_some(),
            "app_sandbox": std::env::var_os("APP_SANDBOX_CONTAINER_ID").is_some(),
        },
        "ca": ca(paths).await,
        "user_config": user_config,
        "port_holders": port_holders,
        "hosts": hosts_helper().await,
    });
    #[cfg(windows)]
    {
        facts["terminal"] = terminal_facts();
        facts["reserved_ports"] = reserved_ports(&home.join("config.yaml")).await;
    }
    facts
}

/// The Windows reserved port ranges checked against `ports.range` and the
/// proxy ports from the user config, as the daemon's doctor reports them.
/// Without a daemon nothing is mirrored.
#[cfg(windows)]
async fn reserved_ports(config: &Path) -> Value {
    let path = config.to_owned();
    let Ok((pool, proxy)) = tokio::task::spawn_blocking(move || checked_ports(&path)).await else {
        return Value::Null;
    };
    let reading = devlanes_daemon::reserved_ports::RESERVED.get().await;
    devlanes_daemon::reserved_ports::report(&reading, pool, &[], proxy, &Default::default())
}

/// Adds `wsl` (`{distro, version, interop, systemd}`) to doctor `data` when
/// this CLI runs inside WSL; outside WSL `data` is left as it is. The CLI checks
/// this, not the daemon: a daemon started by systemd has no distro name.
pub async fn add_wsl(data: &mut Value) {
    let wsl = tokio::task::spawn_blocking(|| devlanes_sys::wsl().cloned())
        .await
        .ok()
        .flatten();
    if let (Some(wsl), Some(data)) = (wsl, data.as_object_mut()) {
        data.insert(
            "wsl".into(),
            json!({
                "distro": wsl.distro,
                "version": wsl.version,
                "interop": wsl.interop,
                "systemd": wsl.systemd,
            }),
        );
    }
}

/// How long `devlanes-gui version` may take.
const GUI_VERSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long `devlanes-gui codecs` may take. It loads OpenH264 and starts an
/// encoder and a decoder, or enumerates Media Foundation's transforms, which
/// took well under a second where it was measured; a slow driver gets more.
const GUI_CODECS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Adds `gui` (`{path, installed, version, expected, error, missing_library,
/// old_library, backend, fix, codecs}`) to doctor `data`, by running `devlanes-gui version` and
/// `devlanes-gui codecs`. `fix` is the command that installs `devlanes-gui`
/// again the way devlanes was installed.
pub async fn add_gui(data: &mut Value) {
    let options = crate::gui::options().await;
    let path = options.program.clone();
    let (installed, fix) = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || {
            // `devlanes update` fetches a missing devlanes-gui for a script
            // install; a package manager reinstalls both.
            let fix = match devlanes_update::InstallMethod::current() {
                devlanes_update::InstallMethod::Script(_) => "devlanes update".to_owned(),
                method => method.upgrade_command(devlanes_version::VERSION),
            };
            (path.is_file(), fix)
        })
        .await
        .unwrap_or((false, "devlanes update".to_owned()))
    };
    let (mut version, mut error, mut missing_library, mut old_library) = (None, None, None, None);
    if installed {
        match gui_version(&path).await {
            Ok(found) => version = Some(found),
            Err(GuiRunError::Library(LoaderFailure::Missing(library))) => {
                missing_library = Some(library);
            }
            Err(GuiRunError::Library(LoaderFailure::TooOld { library, version })) => {
                old_library = Some(json!({"library": library, "version": version}));
            }
            Err(GuiRunError::Other(found)) => error = Some(found),
        }
    }
    // The codecs only from a devlanes-gui that runs; an older one without
    // the subcommand reports nothing, and any other failure says why.
    let (codecs, codecs_error) = match version {
        Some(_) => match gui_codecs(&path).await {
            Ok(codecs) => (codecs, Value::Null),
            Err(CodecsProbe::Unknown) => (Value::Null, Value::Null),
            Err(problem) => (Value::Null, problem.data()),
        },
        None => (Value::Null, Value::Null),
    };
    if let Some(data) = data.as_object_mut() {
        data.insert(
            "gui".into(),
            json!({
                "path": path,
                "installed": installed,
                "version": version,
                "expected": devlanes_version::VERSION,
                "error": error,
                "missing_library": missing_library,
                "old_library": old_library,
                "backend": options.backend,
                "fix": fix,
                "codecs": codecs,
                "codecs_error": codecs_error,
            }),
        );
    }
}

/// Why `devlanes-gui codecs` gave no codecs.
#[derive(Debug, PartialEq, Eq)]
enum CodecsProbe {
    /// A `devlanes-gui` from before the subcommand: clap refuses an unknown
    /// subcommand with its usage error. Doctor stays silent about codecs.
    Unknown,
    /// It could not be started, with the OS's error.
    NotStarted(String),
    /// No answer within [`GUI_CODECS_TIMEOUT`].
    Timeout,
    /// It failed with this exit code, `None` for a signal.
    Exited(Option<i32>),
    /// Its answer is not the JSON it prints.
    Unreadable(String),
}

/// The exit code clap gives a usage error, such as an unknown subcommand.
const USAGE_ERROR: i32 = 2;

impl CodecsProbe {
    /// `codecs_error` in doctor's `gui` data: `{reason: not_started |
    /// timeout | exited | unreadable, message?, exit_code?, timeout_s?}`.
    fn data(&self) -> Value {
        match self {
            Self::Unknown => Value::Null,
            Self::NotStarted(message) => json!({"reason": "not_started", "message": message}),
            Self::Timeout => {
                json!({"reason": "timeout", "timeout_s": GUI_CODECS_TIMEOUT.as_secs()})
            }
            Self::Exited(code) => json!({"reason": "exited", "exit_code": code}),
            Self::Unreadable(message) => json!({"reason": "unreadable", "message": message}),
        }
    }
}

/// The codecs a finished `devlanes-gui codecs` reported, from its exit code
/// (`None` for a signal) and standard output. Only clap's usage error counts
/// as a `devlanes-gui` too old to have the subcommand: its stderr is not
/// read, since clap's wording may change, and no other command of it exits
/// with that code.
fn read_codecs(success: bool, code: Option<i32>, stdout: &[u8]) -> Result<Value, CodecsProbe> {
    if !success {
        return Err(match code {
            Some(USAGE_ERROR) => CodecsProbe::Unknown,
            code => CodecsProbe::Exited(code),
        });
    }
    match serde_json::from_slice::<Value>(stdout) {
        Ok(value) if value.is_object() => Ok(value),
        Ok(_) => Err(CodecsProbe::Unreadable("not a JSON object".into())),
        Err(error) => Err(CodecsProbe::Unreadable(error.to_string())),
    }
}

/// What `devlanes-gui codecs` at `path` prints (`{h264, problems}`: the
/// H.264 library this machine has, or why there is none), or why it gave
/// nothing. It loads OpenH264 or asks Media Foundation, which `devlanes`
/// itself never does.
async fn gui_codecs(path: &Path) -> Result<Value, CodecsProbe> {
    let mut command = tokio::process::Command::new(path);
    command
        .arg("codecs")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(GUI_CODECS_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => read_codecs(
            output.status.success(),
            output.status.code(),
            &output.stdout,
        ),
        Ok(Err(error)) => Err(CodecsProbe::NotStarted(error.to_string())),
        Err(_) => Err(CodecsProbe::Timeout),
    }
}

/// Why `devlanes-gui version` did not answer.
#[derive(Debug, PartialEq, Eq)]
enum GuiRunError {
    /// The dynamic loader could not use a shared library it links, such as
    /// `libpixman-1.so.0` on a Linux machine without Pixman.
    Library(LoaderFailure),
    /// Anything else, as text.
    Other(String),
}

/// The release `devlanes-gui version` at `path` prints, or why it did not.
async fn gui_version(path: &Path) -> Result<String, GuiRunError> {
    let mut command = tokio::process::Command::new(path);
    command
        .arg("version")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(GUI_VERSION_TIMEOUT, command.output())
        .await
        .map_err(|_| {
            GuiRunError::Other(format!(
                "no answer within {}s",
                GUI_VERSION_TIMEOUT.as_secs()
            ))
        })?
        .map_err(|error| GuiRunError::Other(error.to_string()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if let Some(failure) = loader_failure(&stderr, output.status.code()) {
            return Err(GuiRunError::Library(failure));
        }
        return Err(GuiRunError::Other(format!(
            "version exited with {}",
            output.status
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .next()
        .and_then(|line| line.strip_prefix("devlanes-gui "))
        .and_then(|rest| rest.split_whitespace().next())
        .map(str::to_owned)
        .ok_or_else(|| GuiRunError::Other("version printed no version".to_owned()))
}

/// `ports.range` (inclusive, `None` when invalid) and the proxy listeners.
#[cfg(windows)]
type CheckedPorts = (Option<(u16, u16)>, [(&'static str, u16); 2]);

/// `ports.range` and the proxy ports of the user config at `path`; a missing
/// file means the defaults. Blocking.
#[cfg(windows)]
fn checked_ports(path: &Path) -> CheckedPorts {
    let config = if path.exists() {
        devlanes_config::load_user_lenient(path).0
    } else {
        devlanes_config::UserConfig::default()
    };
    (
        config.ports.bounds().ok(),
        [
            ("http", config.proxy.http_port),
            ("https", config.proxy.https_port),
        ],
    )
}

/// `{path, private, mode?}` for the devlanes home: the client refuses another
/// user's or a symlinked home, and the daemon tightens an open one to 0700.
#[cfg(unix)]
fn home_check(home: &Path) -> Value {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    match std::fs::symlink_metadata(home) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            json!({"path": home, "exists": false})
        }
        Err(error) => {
            json!({"path": home, "exists": true, "problem": "unreadable", "message": error.to_string()})
        }
        Ok(meta) => {
            let mode = meta.permissions().mode() & 0o7777;
            let problem = if meta.file_type().is_symlink() {
                Some("symlink")
            } else if !meta.is_dir() {
                Some("not_a_directory")
            } else if meta.uid() != rustix::process::geteuid().as_raw() {
                Some("owner")
            } else if mode & 0o077 != 0 {
                Some("mode")
            } else {
                None
            };
            json!({"path": home, "exists": true, "mode": format!("{mode:o}"), "problem": problem})
        }
    }
}

/// `{path, exists, problem, owner?, acl?, fix?}` for the devlanes home, with
/// the problems of `driver::unsafe_directory`. An empty home others can reach
/// has no `fix`: the daemon tightens it when it starts.
#[cfg(windows)]
fn home_check(home: &Path) -> Value {
    match crate::driver::privacy_problem(home) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            json!({"path": home, "exists": false})
        }
        Err(error) => {
            json!({"path": home, "exists": true, "problem": "unreadable", "message": error.to_string()})
        }
        Ok(None) => json!({"path": home, "exists": true, "problem": null}),
        Ok(Some(mut facts)) => {
            let empty = std::fs::read_dir(home).is_ok_and(|mut entries| entries.next().is_none());
            if empty && facts["problem"] == "acl" {
                facts["fix"] = Value::Null;
            }
            facts["path"] = json!(home);
            facts["exists"] = json!(true);
            facts
        }
    }
}

/// `{elevated, job_kills_on_close}` for this terminal on Windows: a daemon
/// started from an elevated terminal runs every unit elevated, and one started
/// inside a job that kills on close and refuses breakaway stops with the
/// terminal. `null` facts could not be read. Blocking.
#[cfg(windows)]
pub fn terminal_facts() -> Value {
    let job = devlanes_sys_windows::job::job_of_self().ok();
    json!({
        "elevated": devlanes_sys_windows::token::elevated().ok(),
        "job_kills_on_close": job.map(|job| job.kill_on_close && !job.breakaway_ok),
    })
}

/// The user config as the daemon's doctor reports it: `{path, valid, error,
/// errors, warnings}`; a missing file is valid. Blocking.
fn user_config(path: &Path) -> Value {
    if !path.exists() {
        return json!({"path": path, "valid": true, "error": null, "errors": [], "warnings": []});
    }
    let (config, errors) = devlanes_config::load_user_lenient(path);
    let errors: Vec<Value> = errors
        .iter()
        .map(|error| {
            json!({
                "message": error.message,
                "file": error.location.file,
                "line": error.location.line,
                "column": error.location.column,
            })
        })
        .collect();
    json!({
        "path": path,
        "valid": errors.is_empty(),
        "error": errors.first(),
        "errors": errors,
        "warnings": config.warnings(),
    })
}

/// `[(listener, port)]` the proxy will bind, from the user config. Blocking.
fn proxy_ports(path: &Path) -> Vec<(&'static str, u16)> {
    let config = if path.exists() {
        devlanes_config::load_user_lenient(path).0
    } else {
        devlanes_config::UserConfig::default()
    };
    vec![
        ("http", config.proxy.http_port),
        ("https", config.proxy.https_port),
    ]
}

/// Processes listening on the proxy's ports while no daemon runs: the proxy will
/// fall back to another port when it starts. `[{listener, port, pid, command}]`.
/// Blocking.
fn port_holders(ports: &[(&'static str, u16)]) -> Vec<Value> {
    let Ok(processes) = devlanes_sys::processes() else {
        return Vec::new();
    };
    let pids: Vec<u32> = processes.iter().map(|p| p.pid).collect();
    let Ok(sockets) = devlanes_sys::listening_tcp(&pids) else {
        return Vec::new();
    };
    ports
        .iter()
        .filter_map(|(listener, port)| {
            let socket = sockets.iter().find(|s| s.addr.port() == *port)?;
            let command = processes
                .iter()
                .find(|p| p.pid == socket.pid)
                .map(|p| p.name.clone());
            Some(json!({"listener": listener, "port": port, "pid": socket.pid, "command": command}))
        })
        .collect()
}

/// The CA the daemon will use, read without creating one, with its trust in
/// each configured store. The config is read as the daemon reads it; its
/// problems are listed under `user_config`.
async fn ca(paths: &Paths) -> Value {
    let config = crate::user_config::lenient(paths).await;
    let mkcert = crate::setup::mkcert_selected(&config);
    let path = paths.home.join("ca").join("ca.pem");
    let mut ca = match crate::setup::certificate(paths, &config, false).await {
        Ok(Some(certificate)) => {
            let recreate = !mkcert && !certificate.is_name_constrained();
            json!({
                "present": true,
                "kind": if mkcert { "mkcert" } else { "devlanes" },
                "path": path,
                "name_constrained": certificate.is_name_constrained(),
                "hint": recreate.then_some(crate::setup::UNCONSTRAINED_CA),
                "fix": recreate.then(|| crate::setup::recreate_ca_command(&paths.home)),
            })
        }
        // The daemon creates its CA when it first starts.
        Ok(None) => {
            return json!({"present": false, "pending": true, "path": path});
        }
        Err(error) => json!({
            "present": false,
            "error": error.code,
            "message": error.data.get("message"),
        }),
    };
    ca["trust"] = crate::setup::report(paths, &config).await;
    ca
}

/// `{helper}` as in the daemon's hosts status, when the /etc/hosts helper is
/// installed; `null` otherwise (most machines never need it).
async fn hosts_helper() -> Value {
    crate::setup::installed_helper()
        .await
        .map_or(Value::Null, |check| json!({"helper": check}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    /// A `codecs` answer is the object it prints; clap's usage error means a
    /// `devlanes-gui` without the subcommand, which stays silent; any other
    /// exit, a signal and an answer that is not a JSON object each say why.
    #[test]
    fn the_codecs_probe_says_why_it_gave_nothing() {
        assert_eq!(
            read_codecs(true, Some(0), br#"{"h264": {}, "problems": []}"#),
            Ok(json!({"h264": {}, "problems": []}))
        );
        assert_eq!(read_codecs(false, Some(2), b""), Err(CodecsProbe::Unknown));
        assert_eq!(CodecsProbe::Unknown.data(), Value::Null);
        assert_eq!(
            read_codecs(false, Some(101), b""),
            Err(CodecsProbe::Exited(Some(101)))
        );
        assert_eq!(
            read_codecs(false, None, b""),
            Err(CodecsProbe::Exited(None))
        );
        assert!(matches!(
            read_codecs(true, Some(0), b"OpenH264 2.6.0"),
            Err(CodecsProbe::Unreadable(_))
        ));
        assert!(matches!(
            read_codecs(true, Some(0), b"[]"),
            Err(CodecsProbe::Unreadable(_))
        ));
        assert_eq!(CodecsProbe::Timeout.data()["reason"], "timeout");
        assert_eq!(
            CodecsProbe::NotStarted("denied".into()).data(),
            json!({"reason": "not_started", "message": "denied"})
        );
    }

    /// The reserved ranges are checked against the configured pool and proxy
    /// ports; a missing config means the defaults. `netsh` itself is the
    /// daemon's test: a loaded runner has kept it past its 10 s limit.
    #[cfg(windows)]
    #[test]
    fn reserved_ports_use_the_user_config() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = temp.path().join("config.yaml");
        assert_eq!(
            checked_ports(&config),
            (Some((20000, 32767)), [("http", 80), ("https", 443)])
        );
        std::fs::write(
            &config,
            "ports:\n  range: 40000-40100\nproxy:\n  http_port: 18080\n",
        )
        .expect("config");
        assert_eq!(
            checked_ports(&config),
            (Some((40000, 40100)), [("http", 18080), ("https", 443)])
        );
    }

    /// A home other accounts can reach is a finding, with the `icacls` fix once
    /// it holds entries the daemon would not tighten; a missing one is not (the
    /// first command creates it), and neither is a private one.
    #[cfg(windows)]
    #[test]
    fn home_permissions() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("h");
        assert_eq!(home_check(&home)["exists"], false);
        std::fs::create_dir(&home).expect("home");
        let icacls = devlanes_sys_windows::file::system_directory()
            .expect("System32")
            .join("icacls.exe");
        let status = std::process::Command::new(icacls)
            .arg(&home)
            .args(["/grant", "*S-1-1-0:(OI)(CI)R"])
            .stdout(std::process::Stdio::null())
            .status()
            .expect("icacls");
        assert!(status.success());
        let open = home_check(&home);
        assert_eq!(open["problem"], "acl", "{open}");
        assert!(open["fix"].is_null(), "{open}");
        std::fs::write(home.join("config.yaml"), "").expect("config");
        let full = home_check(&home);
        assert!(
            full["fix"]
                .as_str()
                .is_some_and(|fix| fix.starts_with("icacls ") && !fix.contains("&&")),
            "{full}"
        );
        let private = temp.path().join("p");
        assert!(
            devlanes_sys_windows::security::ensure_private_dir(&private)
                .expect("create")
                .is_ok()
        );
        assert_eq!(home_check(&private)["problem"], Value::Null);
    }

    /// A home others can read is a finding; a missing one is not (the first
    /// command creates it).
    #[cfg(unix)]
    #[test]
    fn home_permissions() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("h");
        assert_eq!(home_check(&home)["exists"], false);
        std::fs::create_dir(&home).expect("home");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert_eq!(home_check(&home)["problem"], "mode");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        assert_eq!(home_check(&home)["problem"], Value::Null);
    }

    /// The user config is checked on disk: an invalid key is an error with its line.
    #[test]
    fn user_config_on_disk() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("config.yaml");
        assert_eq!(user_config(&path)["valid"], true);
        std::fs::write(&path, "proxy:\n  http_port: nope\n").expect("config");
        let checked = user_config(&path);
        assert_eq!(checked["valid"], false, "{checked}");
        assert!(checked["error"]["line"].is_u64(), "{checked}");
        assert_eq!(
            proxy_ports(&temp.path().join("missing.yaml")),
            [("http", 80), ("https", 443)]
        );
    }

    /// Facts about a fresh home: not running, nothing created.
    #[tokio::test]
    async fn facts_without_a_daemon_create_nothing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("h");
        let paths = Paths::new(&home).expect("paths");
        let facts = facts(&paths).await;
        assert_eq!(facts["running"], false);
        assert_eq!(facts["ca"]["present"], false, "{facts}");
        assert!(!home.exists(), "doctor created {}", home.display());
    }
}
