//! Harness for end-to-end tests that run the real `devlanes` binary as separate processes.
//!
//! Each [`Lab`] owns a short `DEVLANES_HOME`, a Git repository copied from a fixture, a
//! private slice of the port pool and proxy ports, and a deadline. Dropping it stops the
//! daemon and kills only processes the test saw (identified by PID and start time).
//!
//! On Unix, ports are locked under `/tmp` and processes are inspected with `ps` and
//! `lsof` and killed with signals. On Windows (see `windows.rs`), ports are locked
//! under the user's temp directory, slots overlapping reserved TCP port ranges or
//! other programs' listeners are skipped, and processes are inspected and terminated through `devlanes-sys`.

#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::{
    env::consts::EXE_SUFFIX,
    fmt,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{alive, kill, kill_tree, start_time, system32};

use devlanes_testing::{TestHome, TestRepo};
use serde_json::Value;
use socket2::{Domain, Socket, Type};

/// Result type of the harness.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Failures of the harness itself or of a command that did not behave as required.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An operating-system operation failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Creating the test home or repository failed.
    #[error(transparent)]
    Testing(#[from] devlanes_testing::Error),
    /// A command printed something that is not the JSON it should be.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// The binaries or the lab could not be prepared.
    #[error("{0}")]
    Setup(String),
    /// A command or a wait outlived its bound.
    #[error("timed out after {after:?}: {what}\nstdout:\n{stdout}\nstderr:\n{stderr}")]
    Timeout {
        what: String,
        after: Duration,
        stdout: String,
        stderr: String,
    },
    /// A command exited or answered differently than the test required.
    #[error("{0}")]
    Unexpected(String),
}

/// Default bound for one CLI invocation.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Lines of the daemon log a lab prints from before and after `daemon stop`.
const LOG_BEFORE_STOP: usize = 400;
const LOG_AFTER_STOP: usize = 40;

/// First port of the e2e port slots; slots stay inside the default pool's range and
/// below the Linux and macOS ephemeral ranges.
const SLOT_BASE: u16 = 26000;
const SLOT_SIZE: u16 = 100;
const SLOTS: u16 = 60;
/// Offsets of the proxy's HTTPS and HTTP ports in a slot, above the lane pool.
const HTTPS_OFFSET: u16 = 90;
const HTTP_OFFSET: u16 = 91;

/// Root of the workspace this crate belongs to.
pub fn workspace_root() -> &'static Path {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest.parent().unwrap_or(manifest)
}

/// Directory holding `devlanes`, `devlanes-gui` and `fixture-server` (and on
/// Linux `devlanes-gui-fixture`).
///
/// `DEVLANES_E2E_BIN_DIR` wins. Otherwise, on Unix, the first call runs
/// `cargo build -p devlanes -p devlanes-testing`, then `cargo build -p devlanes-gui`
/// (and on Linux `cargo build -p devlanes-gui-fixture`), into `$CARGO_TARGET_DIR` (relative to the workspace root) or `target`, and uses
/// its `debug` directory. On Windows tests never
/// run cargo: the binaries must already be built next to the test binary's `deps`
/// directory.
pub fn bin_dir() -> Result<&'static Path> {
    static DIR: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    DIR.get_or_init(|| locate_bins().map_err(|error| error.to_string()))
        .as_deref()
        .map_err(|error| Error::Setup(error.clone()))
}

/// Resolves the binary directory from `DEVLANES_E2E_BIN_DIR`, else the target
/// directory of this test binary (`<target>/<profile>/deps/..`).
#[cfg(windows)]
fn locate_bins() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("DEVLANES_E2E_BIN_DIR").filter(|v| !v.is_empty()) {
        let dir = PathBuf::from(dir);
        return check_bins(&dir).map(|()| dir);
    }
    let exe = std::env::current_exe()?;
    let dir = exe
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| Error::Setup(format!("no target directory above {}", exe.display())))?
        .to_owned();
    check_bins(&dir).map(|()| dir)
}

/// Resolves the binary directory, building it when no explicit directory is given.
#[cfg(unix)]
fn locate_bins() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("DEVLANES_E2E_BIN_DIR").filter(|v| !v.is_empty()) {
        let dir = PathBuf::from(dir);
        return check_bins(&dir).map(|()| dir);
    }
    let root = workspace_root();
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| root.join("target"), |dir| root.join(dir));
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    // devlanes-gui in a cargo invocation of its own, as releases build it, so its
    // features never reach devlanes. On Linux and Windows the GUI host test
    // runs the fixture app under the real host.
    let fixture: &[&[&str]] = if cfg!(any(target_os = "linux", windows)) {
        &[&["devlanes-gui-fixture"]]
    } else {
        &[]
    };
    let builds = [&["devlanes", "devlanes-testing"][..], &["devlanes-gui"]];
    for packages in builds.iter().chain(fixture) {
        let status = Command::new(&cargo)
            .current_dir(root)
            .args(["build", "--quiet"])
            .args(packages.iter().flat_map(|package| ["-p", package]))
            .arg("--target-dir")
            .arg(&target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(Error::Setup(format!(
                "cargo build -p {} failed ({status}); \
                 set DEVLANES_E2E_BIN_DIR to use prebuilt binaries",
                packages.join(" -p ")
            )));
        }
    }
    let dir = target.join("debug");
    check_bins(&dir).map(|()| dir)
}

/// The binaries must exist before any lab starts; `devlanes` finds
/// `devlanes-gui` next to itself.
fn check_bins(dir: &Path) -> Result<()> {
    for name in ["devlanes", "devlanes-gui", "fixture-server"] {
        let path = dir.join(format!("{name}{EXE_SUFFIX}"));
        if !path.is_file() {
            return Err(Error::Setup(format!(
                "{} is missing; build with cargo build -p devlanes -p devlanes-testing, \
                 then cargo build -p devlanes-gui",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Path of a fixture directory in this repository.
pub fn fixture_dir(name: &str) -> PathBuf {
    workspace_root().join("fixtures").join(name)
}

/// The `devlanes.yaml` of a fixture, for tests that extend it.
pub fn fixture_yaml(name: &str) -> Result<String> {
    Ok(fs::read_to_string(fixture_dir(name).join("devlanes.yaml"))?)
}

/// A machine-wide lock on 100 ports, so parallel labs never share ports.
struct PortSlot {
    base: u16,
    _lock: File,
}

impl PortSlot {
    /// Takes the first free slot whose proxy ports can be bound; the lock is released
    /// when the file closes, even on a crash.
    fn acquire() -> Result<Self> {
        #[cfg(unix)]
        let dir = Path::new("/tmp").join(format!(
            "devlanes-e2e-ports-{}",
            rustix::process::geteuid().as_raw()
        ));
        #[cfg(unix)]
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        #[cfg(windows)]
        let dir = windows::ports_dir()?;
        for slot in 0..SLOTS {
            // Binding inside a range Windows reserved (Hyper-V, WSL), or on a port
            // another program holds, fails there.
            #[cfg(windows)]
            if !windows::ports_usable(&dir, SLOT_BASE + slot * SLOT_SIZE, SLOT_SIZE) {
                continue;
            }
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join(format!("{slot}.lock")))?;
            match file.try_lock() {
                Ok(()) => {
                    let base = SLOT_BASE + slot * SLOT_SIZE;
                    // An earlier run that died before its cleanup may have left these.
                    reap_fixture_listeners(base, base + SLOT_SIZE - 1);
                    if proxy_ports_free(base) {
                        return Ok(Self { base, _lock: file });
                    }
                }
                Err(fs::TryLockError::WouldBlock) => {}
                Err(fs::TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        Err(Error::Setup("every e2e port slot is in use".into()))
    }
}

/// True when the proxy ports of the slot at `base` can be bound on loopback the
/// way the daemon binds them, without `SO_REUSEADDR`. HTTPS connections an
/// earlier lab's proxy closed first stay in `TIME_WAIT` on its port (30 s on
/// macOS, 60 s on Linux), and until then that bind fails, so the next lab's
/// daemon would fall back to 8443. Such a slot is skipped. Only refusals count:
/// a host without IPv6 fails `::1` for another reason.
fn proxy_ports_free(base: u16) -> bool {
    let loopback: [IpAddr; 2] = [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()];
    [base + HTTPS_OFFSET, base + HTTP_OFFSET]
        .into_iter()
        .flat_map(|port| loopback.map(|ip| SocketAddr::new(ip, port)))
        .all(|address| {
            let bound =
                Socket::new(Domain::for_address(address), Type::STREAM, None).and_then(|socket| {
                    if address.is_ipv6() {
                        socket.set_only_v6(true)?;
                    }
                    socket.bind(&address.into())
                });
            !bound.is_err_and(|error| {
                matches!(
                    error.kind(),
                    std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
                )
            })
        })
}

/// Exit status and captured output of one finished command.
#[derive(Debug, Clone)]
pub struct Output {
    /// What ran, for messages.
    pub what: String,
    /// Exit code; `None` when a signal ended the process.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// True on exit code 0.
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// Fails with the full output unless the exit code is `code`.
    pub fn expect_code(&self, code: i32) -> Result<&Self> {
        if self.code == Some(code) {
            Ok(self)
        } else {
            Err(Error::Unexpected(format!(
                "expected exit code {code}\n{self}"
            )))
        }
    }

    /// Parses stdout as one JSON document, or the last line of an NDJSON stream.
    pub fn json(&self) -> Result<Value> {
        match serde_json::from_str(&self.stdout) {
            Ok(value) => Ok(value),
            Err(error) => self
                .stdout
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(serde_json::from_str)
                .unwrap_or(Err(error))
                .map_err(|error| {
                    Error::Unexpected(format!("stdout is not JSON ({error})\n{self}"))
                }),
        }
    }

    /// Every line of stdout that parses as JSON.
    pub fn ndjson(&self) -> Vec<Value> {
        self.stdout
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }
}

impl fmt::Display for Output {
    /// Multi-line form for assertion messages.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "$ {}\nexit: {:?}\nstdout:\n{}\nstderr:\n{}",
            self.what, self.code, self.stdout, self.stderr
        )
    }
}

/// A process the test saw, with the start time that proves it is still the same process.
struct Owned {
    pid: i32,
    started: String,
}

/// One isolated devlanes environment: home, repository, worktrees, ports and a deadline.
pub struct Lab {
    home: TestHome,
    repo: TestRepo,
    /// Empty file every command uses as its global Git config.
    #[cfg(windows)]
    git_config: tempfile::TempPath,
    worktrees: tempfile::TempDir,
    slot: PortSlot,
    deadline: Instant,
    /// Compose projects the guard removes; any also passes the Docker client settings through.
    compose_projects: Vec<String>,
    owned: Mutex<Vec<Owned>>,
}

impl Lab {
    /// A lab whose repository is a copy of `fixtures/<name>`.
    pub fn new(fixture: &str, budget: Duration) -> Result<Self> {
        let source = fixture_dir(fixture);
        Self::create(budget, |repo| copy_dir(&source, repo))
    }

    /// A lab for Docker tests: the guard also runs `docker compose -p <compose_project>
    /// down --volumes` in the primary worktree.
    pub fn docker(fixture: &str, compose_project: &str, budget: Duration) -> Result<Self> {
        Self::docker_projects(fixture, &[compose_project], budget)
    }

    /// Like [`Lab::docker`] for several Compose projects (a shared one and the
    /// `<project>-lane<N>` ones). They are removed before the test too, so leftovers of
    /// a run that died cannot leak data into this one.
    pub fn docker_projects(fixture: &str, projects: &[&str], budget: Duration) -> Result<Self> {
        let source = fixture_dir(fixture);
        let mut lab = Self::create(budget, |repo| copy_dir(&source, repo))?;
        lab.compose_projects = projects.iter().map(|&p| p.to_owned()).collect();
        lab.compose_down();
        Ok(lab)
    }

    /// A lab whose repository holds only this `devlanes.yaml`.
    pub fn with_config(yaml: &str, budget: Duration) -> Result<Self> {
        Self::create(budget, |repo| {
            fs::write(repo.join("devlanes.yaml"), yaml).map_err(Error::from)
        })
    }

    /// A lab whose repository has a commit but no `devlanes.yaml`.
    pub fn without_config(budget: Duration) -> Result<Self> {
        Self::create(budget, |repo| {
            fs::write(repo.join("README.md"), "no devlanes config here\n").map_err(Error::from)
        })
    }

    /// Writes a file into the primary worktree without committing it (e.g. `.env`).
    pub fn write(&self, relative: &str, contents: &str) -> Result<()> {
        Ok(fs::write(self.repo().join(relative), contents)?)
    }

    /// A port of this lab's slot outside the lane pool and the proxy ports; `index` 0..=7.
    pub fn spare_port(&self, index: u16) -> u16 {
        self.slot.base + 92 + index.min(7)
    }

    /// Builds the home, user config and committed repository; `budget` bounds the whole test.
    fn create(budget: Duration, populate: impl FnOnce(&Path) -> Result<()>) -> Result<Self> {
        // The first lab of a test process may build the binaries; that must not count
        // against the test's budget.
        bin_dir()?;
        let deadline = Instant::now() + budget;
        let slot = PortSlot::acquire()?;
        let home = TestHome::new()?;
        let base = slot.base;
        // The proxy gets its own ports so parallel labs and a developer's daemon never
        // compete for 443/8443; the lane pool stays below them. GUI services must
        // not open real viewer windows on the test machine, so auto-open is off.
        fs::write(
            home.path().join("config.yaml"),
            format!(
                "ports:\n  range: {base}-{}\nproxy:\n  https_port: {}\n  http_port: {}\ngui:\n  auto_open: false\n",
                base + 79,
                base + HTTPS_OFFSET,
                base + HTTP_OFFSET
            ),
        )?;
        let repo = TestRepo::new()?;
        repo.git(&["config", "commit.gpgsign", "false"])?;
        populate(repo.path())?;
        repo.git(&["add", "-A"])?;
        repo.git(&["commit", "-q", "-m", "fixture"])?;
        let worktrees = tempfile::Builder::new().prefix("devlanes-wt-").tempdir()?;
        Ok(Self {
            home,
            repo,
            #[cfg(windows)]
            git_config: devlanes_testing::empty_git_config()?,
            worktrees,
            slot,
            deadline,
            compose_projects: Vec::new(),
            owned: Mutex::new(Vec::new()),
        })
    }

    /// The primary worktree (lane 0).
    pub fn repo(&self) -> &Path {
        self.repo.path()
    }

    /// `DEVLANES_HOME` of this lab.
    pub fn home(&self) -> &Path {
        self.home.path()
    }

    /// The HTTPS port the proxy is configured to bind.
    pub fn https_port(&self) -> u16 {
        self.slot.base + HTTPS_OFFSET
    }

    /// The directory that holds linked worktrees; tests may create or move worktrees in it.
    pub fn worktrees_dir(&self) -> &Path {
        self.worktrees.path()
    }

    /// Adds a linked worktree on a new branch, outside the primary worktree.
    pub fn add_worktree(&self, branch: &str) -> Result<PathBuf> {
        let path = self.worktrees.path().join(branch.replace('/', "-"));
        let target = path.to_string_lossy().into_owned();
        self.repo
            .git(&["worktree", "add", "-q", "-b", branch, &target])?;
        Ok(path)
    }

    /// Runs Git in the primary worktree.
    pub fn git(&self, args: &[&str]) -> Result<()> {
        self.repo.git(args)?;
        Ok(())
    }

    /// Time left before the test's deadline.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// A `devlanes` command with the lab's isolated environment and `DEVLANES_OUTPUT=json`.
    pub fn command(&self, cwd: &Path, args: &[&str]) -> Result<Command> {
        let program = bin_dir()?.join(format!("devlanes{EXE_SUFFIX}"));
        self.command_with(&program, cwd, args)
    }

    /// Puts `gui.auto_open: false` back into the lab's `config.yaml` when a
    /// test rewrote the file without it, so no GUI service ever opens a
    /// viewer window on the test machine ([`auto_open_guard`]). The file is
    /// replaced through a temporary file, so the daemon never reads half of
    /// it.
    fn keep_auto_open_off(&self) -> Result<()> {
        let path = self.home.path().join("config.yaml");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        let Some(text) = auto_open_guard(&text).map_err(Error::Unexpected)? else {
            return Ok(());
        };
        let temporary = self.home.path().join("config.yaml.e2e-guard");
        fs::write(&temporary, text)?;
        // On Windows the rename fails while the daemon has the file open.
        let mut tries = 0;
        loop {
            match fs::rename(&temporary, &path) {
                Ok(()) => return Ok(()),
                Err(_) if tries < 10 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Like [`Lab::command`] for another `devlanes` executable, such as a copy
    /// installed elsewhere.
    pub fn command_with(&self, program: &Path, cwd: &Path, args: &[&str]) -> Result<Command> {
        self.keep_auto_open_off()?;
        let bins = bin_dir()?;
        let mut command = Command::new(program);
        command.env_clear();
        #[cfg(unix)]
        let passed = ["TMPDIR", "USER", "LOGNAME", "LANG"];
        #[cfg(windows)]
        let passed = windows::PASSED_ENV;
        for key in passed {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        #[cfg(unix)]
        let separator = ":";
        #[cfg(windows)]
        let separator = ";";
        let mut path = std::ffi::OsString::from(bins);
        if let Some(system) = std::env::var_os("PATH") {
            path.push(separator);
            path.push(system);
        }
        command.env("PATH", path);
        self.home.configure(&mut command);
        #[cfg(unix)]
        let git_config = Path::new("/dev/null");
        #[cfg(windows)]
        let git_config: &Path = &self.git_config;
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", git_config)
            .env("DEVLANES_AGENT", "0")
            .env("DEVLANES_OUTPUT", "json")
            .env("DEVLANES_LOG", "debug");
        if !self.compose_projects.is_empty() {
            self.docker_env(&mut command);
        }
        command.current_dir(cwd).args(args).stdin(Stdio::null());
        Ok(command)
    }

    /// Runs `docker <args>` in the primary worktree with the outer shell's Docker
    /// client settings, bounded by [`COMMAND_TIMEOUT`] and the test deadline.
    pub fn docker_cli(&self, args: &[&str]) -> Result<Output> {
        let mut command = Command::new("docker");
        self.docker_env(&mut command);
        command
            .current_dir(self.repo())
            .args(args)
            .stdin(Stdio::null());
        self.run(command, COMMAND_TIMEOUT)
    }

    /// Docker reads its context from `$HOME/.docker` (`%USERPROFILE%\.docker` on
    /// Windows), which the isolated home hides.
    fn docker_env(&self, command: &mut Command) {
        for key in ["DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        #[cfg(unix)]
        let home_var = "HOME";
        #[cfg(windows)]
        let home_var = "USERPROFILE";
        if std::env::var_os("DOCKER_CONFIG").is_none()
            && let Some(home) = std::env::var_os(home_var)
        {
            let config = Path::new(&home).join(".docker");
            if config.is_dir() {
                command.env("DOCKER_CONFIG", config);
            }
        }
    }

    /// Runs `devlanes <args>` in `cwd` within [`COMMAND_TIMEOUT`] and the test deadline.
    pub fn devlanes(&self, cwd: &Path, args: &[&str]) -> Result<Output> {
        let command = self.command(cwd, args)?;
        self.run(command, COMMAND_TIMEOUT)
    }

    /// Like [`Lab::devlanes`] but requires exit 0 and returns the parsed JSON.
    pub fn json(&self, cwd: &Path, args: &[&str]) -> Result<Value> {
        self.devlanes(cwd, args)?.expect_code(0)?.json()
    }

    /// The lanes of `status --json` from `cwd`.
    pub fn lanes(&self, cwd: &Path) -> Result<Vec<Value>> {
        let status = self.json(cwd, &["status", "--json"])?;
        Ok(status["items"].as_array().cloned().unwrap_or_default())
    }

    /// Runs a configured command, bounded by `timeout` and the test deadline. Every PID
    /// in JSON output is recorded so the guard can kill leftovers.
    pub fn run(&self, command: Command, timeout: Duration) -> Result<Output> {
        let bound = timeout.min(self.remaining());
        if bound.is_zero() {
            return Err(Error::Timeout {
                what: describe(&command),
                after: Duration::ZERO,
                stdout: String::new(),
                stderr: "the test deadline has passed".into(),
            });
        }
        let output = run_bounded(command, bound)?;
        for value in output.ndjson() {
            self.track_json(&value);
        }
        Ok(output)
    }

    /// Spawns a long-running `devlanes` process with piped output; the caller must kill
    /// or wait for it. Its PID is recorded for the guard.
    pub fn spawn(&self, mut command: Command) -> Result<Child> {
        let child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        self.track(child.id().cast_signed());
        Ok(child)
    }

    /// Polls `probe` every 100 ms until it returns `Some`, failing after `timeout`.
    pub fn eventually<T>(
        &self,
        what: &str,
        timeout: Duration,
        mut probe: impl FnMut() -> Result<Option<T>>,
    ) -> Result<T> {
        let bound = timeout.min(self.remaining());
        let start = Instant::now();
        let mut last = String::new();
        loop {
            match probe() {
                Ok(Some(value)) => return Ok(value),
                Ok(None) => {}
                Err(error) => last = error.to_string(),
            }
            if start.elapsed() >= bound {
                return Err(Error::Timeout {
                    what: what.into(),
                    after: bound,
                    stdout: String::new(),
                    stderr: last,
                });
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// True while some process holds the daemon lock of this home. Never spawns a daemon.
    pub fn daemon_running(&self) -> bool {
        let Ok(lock) = OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.home().join("run/daemon.lock"))
        else {
            return false;
        };
        matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock))
    }

    /// PID of the running daemon, without spawning one.
    pub fn daemon_pid(&self) -> Result<Option<i32>> {
        if !self.daemon_running() {
            return Ok(None);
        }
        let status = self.json(self.repo(), &["daemon", "status", "--json"])?;
        Ok(status["pid"]
            .as_i64()
            .and_then(|pid| i32::try_from(pid).ok()))
    }

    /// Records a process the test is allowed to kill.
    pub fn track(&self, pid: i32) {
        let Some(started) = start_time(pid) else {
            return;
        };
        if let Ok(mut owned) = self.owned.lock()
            && !owned.iter().any(|o| o.pid == pid && o.started == started)
        {
            owned.push(Owned { pid, started });
        }
    }

    /// Records every `pid` field in a JSON value.
    fn track_json(&self, value: &Value) {
        match value {
            Value::Object(map) => {
                if let Some(pid) = map.get("pid").and_then(Value::as_i64)
                    && let Ok(pid) = i32::try_from(pid)
                {
                    self.track(pid);
                }
                map.values().for_each(|v| self.track_json(v));
            }
            Value::Array(items) => items.iter().for_each(|v| self.track_json(v)),
            _ => {}
        }
    }

    /// Stops the daemon, removes Docker resources and kills recorded processes:
    /// every unit the lanes still list (a previous daemon's orphans included,
    /// which `daemon stop` leaves running), with their process groups, and any
    /// fixture still listening on the slot's ports.
    fn shutdown(&self) {
        let before = self.daemon_log();
        if self.daemon_running() {
            for args in [
                &["daemon", "status", "--json"][..],
                &["status", "--all", "--json"][..],
            ] {
                if let Ok(command) = self.command(self.repo(), args)
                    && let Ok(output) = run_bounded(command, Duration::from_secs(10))
                {
                    output.ndjson().iter().for_each(|v| self.track_json(v));
                }
            }
            if let Ok(command) = self.command(self.repo(), &["daemon", "stop", "--yes"]) {
                let _ = run_bounded(command, Duration::from_secs(20));
            }
            let start = Instant::now();
            while self.daemon_running() && start.elapsed() < Duration::from_secs(10) {
                thread::sleep(Duration::from_millis(100));
            }
        }
        self.dump_daemon_log(&before);
        self.compose_down();
        let owned = self
            .owned
            .lock()
            .map(|owned| owned.iter().map(|o| (o.pid, o.started.clone())).collect())
            .unwrap_or_else(|_| Vec::new());
        for (pid, started) in owned {
            if start_time(pid).as_deref() == Some(started.as_str()) {
                kill_tree(pid);
            }
        }
        reap_fixture_listeners(self.slot.base, self.slot.base + SLOT_SIZE - 1);
    }

    /// Removes the lab's Compose projects with their volumes.
    fn compose_down(&self) {
        for project in &self.compose_projects {
            let mut down = Command::new("docker");
            self.docker_env(&mut down);
            down.current_dir(self.repo())
                .args([
                    "compose",
                    "-p",
                    project,
                    "down",
                    "--volumes",
                    "--remove-orphans",
                ])
                .args(["--timeout", "5"])
                .stdin(Stdio::null());
            let _ = run_bounded(down, Duration::from_secs(120));
        }
    }

    /// The daemon log, empty when there is none.
    fn daemon_log(&self) -> String {
        fs::read_to_string(self.home().join("logs/daemon.log")).unwrap_or_default()
    }

    /// Prints the end of the daemon log, which disappears with the home, to
    /// stderr: the last [`LOG_BEFORE_STOP`] lines of `before`, the log as it
    /// was before `daemon stop`, then the last [`LOG_AFTER_STOP`] lines
    /// written since. Every test prints it, since one that returns an error
    /// does not panic; nextest shows it only for tests that fail.
    fn dump_daemon_log(&self, before: &str) {
        let after = self.daemon_log();
        if before.is_empty() && after.is_empty() {
            return;
        }
        let lines: Vec<&str> = before.lines().collect();
        let tail = &lines[lines.len().saturating_sub(LOG_BEFORE_STOP)..];
        eprintln!(
            "--- daemon.log before daemon stop (last {} of {} lines) ---",
            tail.len(),
            lines.len()
        );
        for line in tail {
            eprintln!("{line}");
        }
        // A log rotated meanwhile no longer starts with `before`.
        let since = after.strip_prefix(before).unwrap_or(&after);
        let lines: Vec<&str> = since.lines().collect();
        let tail = &lines[lines.len().saturating_sub(LOG_AFTER_STOP)..];
        eprintln!(
            "--- daemon.log after daemon stop (last {} of {} new lines) ---",
            tail.len(),
            lines.len()
        );
        for line in tail {
            eprintln!("{line}");
        }
    }
}

impl Drop for Lab {
    /// Always runs `devlanes daemon stop --yes`, then kills only recorded processes.
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Runs a command with piped output and kills it after `timeout`.
pub fn run_bounded(mut command: Command, timeout: Duration) -> Result<Output> {
    let what = describe(&command);
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = reader(child.stdout.take());
    let stderr = reader(child.stderr.take());
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    // A grandchild may keep a pipe open; never wait on it for long.
    let stdout = stdout
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_default();
    let stderr = stderr
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_default();
    match status {
        Some(status) => Ok(Output {
            what,
            code: status.code(),
            stdout,
            stderr,
        }),
        None => Err(Error::Timeout {
            what,
            after: timeout,
            stdout,
            stderr,
        }),
    }
}

/// Reads a pipe to the end on its own thread.
fn reader(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    if let Some(mut pipe) = pipe {
        thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = pipe.read_to_end(&mut buffer);
            let _ = sender.send(String::from_utf8_lossy(&buffer).into_owned());
        });
    }
    receiver
}

/// Program and arguments, for messages.
fn describe(command: &Command) -> String {
    let program = Path::new(command.get_program())
        .file_name()
        .map_or_else(
            || command.get_program().to_string_lossy(),
            |n| n.to_string_lossy(),
        )
        .into_owned();
    std::iter::once(program)
        .chain(command.get_args().map(|a| a.to_string_lossy().into_owned()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Copies a fixture directory recursively.
fn copy_dir(source: &Path, target: &Path) -> Result<()> {
    if !source.is_dir() {
        return Err(Error::Setup(format!(
            "missing fixture {}",
            source.display()
        )));
    }
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let to = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&to)?;
            copy_dir(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

/// Start time as `ps` reports it; `None` once the process is gone.
#[cfg(unix)]
pub fn start_time(pid: i32) -> Option<String> {
    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// True while `pid` exists (zombies included).
#[cfg(unix)]
pub fn alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid)
        .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
}

/// Sends SIGKILL; a missing process is not an error.
#[cfg(unix)]
pub fn kill(pid: i32) {
    if let Some(pid) = rustix::process::Pid::from_raw(pid) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
}

/// SIGKILL to `pid` and, when it leads a process group (every unit does), to
/// the whole group, so a unit's children die with it.
#[cfg(unix)]
pub fn kill_tree(pid: i32) {
    if let Some(leader) = rustix::process::Pid::from_raw(pid)
        && rustix::process::getpgid(Some(leader)).ok() == Some(leader)
    {
        let _ = rustix::process::kill_process_group(leader, rustix::process::Signal::KILL);
    }
    kill(pid);
}

/// Kills `fixture-server` processes listening on ports `first..=last`. A test
/// that failed before cleaning up (or a daemon's orphan) must not hold the
/// slot's ports for later runs; nothing but the fixture is ever touched.
#[cfg(windows)]
fn reap_fixture_listeners(first: u16, last: u16) {
    for pid in windows::fixture_listeners(first, last) {
        kill_tree(pid);
    }
}

/// Kills `fixture-server` processes listening on ports `first..=last`. A test
/// that failed before cleaning up (or a daemon's orphan) must not hold the
/// slot's ports for later runs; nothing but the fixture is ever touched.
#[cfg(unix)]
fn reap_fixture_listeners(first: u16, last: u16) {
    let Ok(output) = Command::new("lsof")
        .args([
            "-nP",
            "-t",
            &format!("-iTCP:{first}-{last}"),
            "-sTCP:LISTEN",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return;
    };
    for pid in String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<i32>().ok())
    {
        let command = Command::new("ps")
            .args(["-o", "comm=", "-p", &pid.to_string()])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
            .unwrap_or_default();
        if Path::new(&command)
            .file_name()
            .is_some_and(|name| name == "fixture-server")
        {
            kill_tree(pid);
        }
    }
}

/// `curl` for HTTPS checks through the proxy.
#[cfg(unix)]
pub fn curl() -> Command {
    Command::new("curl")
}

/// `curl.exe` from System32 for HTTPS checks through the proxy. It verifies
/// through Schannel, which fails when it cannot check revocation, and the
/// devlanes CA publishes no revocation list; best effort still verifies the chain.
#[cfg(windows)]
pub fn curl() -> Command {
    let mut command = Command::new(windows::system32("curl.exe"));
    command.arg(CURL_FLAGS);
    command
}

/// Extra flags for `curl` on `PATH` in shell scripts, the same as [`curl`] adds.
#[cfg(unix)]
pub const CURL_FLAGS: &str = "";
/// Extra flags for `curl` on `PATH` in shell scripts, the same as [`curl`] adds.
#[cfg(windows)]
pub const CURL_FLAGS: &str = "--ssl-revoke-best-effort";

/// True when something accepts TCP connections on `127.0.0.1:port`.
pub fn listening(port: u16) -> bool {
    TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(500),
    )
    .is_ok()
}

/// Plain HTTP/1.1 GET against `127.0.0.1:port`; returns the status code and body.
pub fn http_get(port: u16, path: &str) -> Result<(u16, String)> {
    let mut stream = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(2),
    )?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| Error::Unexpected(format!("not an HTTP response: {response:?}")))?;
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();
    Ok((status, body))
}

/// The lane with this canonical reference (`project@N`).
pub fn lane<'a>(lanes: &'a [Value], reference: &str) -> Option<&'a Value> {
    lanes.iter().find(|lane| lane["reference"] == reference)
}

/// The unit called `name` in a lane summary.
pub fn unit<'a>(lane: &'a Value, name: &str) -> Option<&'a Value> {
    lane["units"]
        .as_array()?
        .iter()
        .find(|unit| unit["name"] == name)
}

/// The `default` port of a unit summary.
pub fn port(unit: &Value) -> Option<u16> {
    unit["ports"]["default"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
}

/// The PID of a unit summary.
pub fn pid(unit: &Value) -> Option<i32> {
    unit["pid"].as_i64().and_then(|p| i32::try_from(p).ok())
}

/// A lab's `config.yaml` text with `gui.auto_open: false`: `None` when it
/// has it already, as `gui:` with an indented `auto_open: false` or as
/// `gui: {auto_open: false}`; the text with that section added when it has
/// no `gui` section. A `gui` section without the key, or in another shape,
/// is the test's mistake and fails it with a message instead of an edit
/// that could be wrong.
fn auto_open_guard(text: &str) -> std::result::Result<Option<String>, String> {
    let lines: Vec<&str> = text.lines().collect();
    let Some(start) = lines
        .iter()
        .position(|line| line.starts_with("gui:") || line.starts_with("gui :"))
    else {
        let separator = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        return Ok(Some(format!("{text}{separator}gui:\n  auto_open: false\n")));
    };
    let rest = lines[start]
        .split_once(':')
        .map(|(_, rest)| rest.split('#').next().unwrap_or_default().trim())
        .unwrap_or_default();
    let unknown = || {
        Err(format!(
            "the test's config.yaml has `{}`, a gui section the e2e guard cannot check; write \
             it as `gui:` with `  auto_open: false` under it, or as `gui: {{auto_open: false}}`",
            lines[start]
        ))
    };
    let off = if rest.is_empty() {
        lines[start + 1..]
            .iter()
            .take_while(|line| line.is_empty() || line.starts_with(' '))
            .any(|line| line.trim() == "auto_open: false")
    } else if let Some(inner) = rest.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
        inner
            .split(',')
            .any(|entry| entry.replace(' ', "") == "auto_open:false")
    } else {
        return unknown();
    };
    if off {
        return Ok(None);
    }
    Err("the test's config.yaml has a gui section without auto_open: false".into())
}

#[cfg(test)]
mod tests {
    use super::auto_open_guard;

    /// Both YAML forms of the setting pass, a file without `gui` gets it,
    /// and a `gui` section without it, or in a shape the guard does not
    /// read, fails.
    #[test]
    fn the_guard_keeps_auto_open_off() {
        assert_eq!(auto_open_guard("gui:\n  auto_open: false\n"), Ok(None));
        assert_eq!(
            auto_open_guard("ports:\n  range: 1-2\ngui: {auto_open: false}\n"),
            Ok(None)
        );
        assert_eq!(
            auto_open_guard("gui: { theme: x, auto_open: false }"),
            Ok(None)
        );
        assert_eq!(
            auto_open_guard("proxy:\n  https_port: 1"),
            Ok(Some(
                "proxy:\n  https_port: 1\ngui:\n  auto_open: false\n".into()
            ))
        );
        // Another section's key does not count.
        assert!(auto_open_guard("gui:\n  x: 1\nother:\n  auto_open: false\n").is_err());
        assert!(auto_open_guard("gui: {auto_open: true}").is_err());
        assert!(auto_open_guard("gui: !!map {}").is_err());
    }
}
