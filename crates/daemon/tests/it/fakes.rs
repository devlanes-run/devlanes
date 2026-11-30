//! In-memory integrations: a scripted runner, a process table and an infra provider.
//!
//! Fake units understand a tiny script language in the unit's command
//! (`;`-separated): `echo <text>`, `printenv <KEY>`, `serve` (binds `$PORT` and stays
//! up), `tcp-echo` (echoes every connection on `$PORT`), `http <body>` (answers
//! every request on `$PORT` with `<body>`), `http-keep <body>` (the same on
//! kept-alive connections, and WebSockets that greet with `<body>` and echo),
//! `sleep` (stays up), `exit <code>`, `killed <signal>` (ends by that signal
//! on its own), `onstop <code>` (read at spawn: a stop ends it with that
//! exit code instead of the signal, as a shutdown handler would),
//! `fail` (prints `boom`, exits 1), `nap <ms>` (waits, then goes on),
//! `hold` (waits until the test calls [`FakeRunner::release`]),
//! `deaf` (stops reading input: writes block
//! until the unit stops), `daemonize <name>` and `escape <name>` (report a
//! process left running or escaped once the unit ends), `stubborn` (ignores
//! its first stop request; with [`FakeRunner::stubborn_identity`] set it also
//! carries that real identity, so an overdue stop finds it alive), `lag`
//! (the spawn returns 500 ms after the journal recorded it, like a slow
//! `fork`/`exec`, which widens the window before the daemon registers the unit),
//! `render` (the unit's output renders its terminal, as a Windows pseudo
//! console's does: see `Unit::renders_screen`), `draw <row> <text>` (writes
//! `<text>` at the start of `<row>` with a cursor move and no line break, as a
//! pseudo console does), `nospawn` (the spawn fails with `NotFound`, as for a
//! missing program).
//!
//! A spawn of `devlanes-gui host ...` (first argument `host`) is a GUI host
//! that follows [`FakeRunner::gui`]: by default it serves the test pattern
//! in-process on its `--listen` address, as the real one does.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use devlanes_core::{
    Error, ExitOutcome, LaunchSpec, OutputChunk, OutputStream, Power, ProcessIdentity, StopPolicy,
    StopSignal, TerminalSize, Unit,
};
use devlanes_daemon::integrations::{
    ContainerLogChunk, ContainerLogOptions, ContainerRun, ExitDetails, InfraContainer, InfraError,
    InfraEvent, InfraPortNeed, InfraProvider, InfraSpec, InfraUp, InfraWatch, ManagedUnit,
    Observation, PortScope, ProcessTable, SharedInfraSpec, StartedAt, UnitRunner,
};
use devlanes_proto::{LeftProcess, PhaseContainer};
use futures_util::{StreamExt, stream::BoxStream};
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};

/// The Docker-style timestamp of the fake infra's log line `n`: one second apart
/// from 2026-01-01T00:00:00Z.
pub fn fake_timestamp(n: usize) -> String {
    format!(
        "2026-01-01T{:02}:{:02}:{:02}.000000000Z",
        n / 3600 % 24,
        n / 60 % 60,
        n % 60
    )
}

/// The Linux number a fake unit reports as its exit signal after a stop.
fn signal_number(signal: StopSignal) -> i32 {
    match signal {
        StopSignal::Hangup => 1,
        StopSignal::Interrupt => 2,
        StopSignal::Quit => 3,
        StopSignal::Kill => 9,
        StopSignal::User1 => 10,
        StopSignal::User2 => 12,
        StopSignal::Terminate => 15,
    }
}

/// Identities handed out by the fake runner; far above real PIDs.
static NEXT_PID: AtomicU32 = AtomicU32::new(4_000_000);

/// Contributor that records `<kind> <name>` for every unit planned, so a test can
/// see which units a resolution planned.
#[derive(Default, Clone)]
pub struct PlanJournal {
    pub planned: Journal,
}

#[async_trait]
impl devlanes_core::contrib::Contributor for PlanJournal {
    fn id(&self) -> &'static str {
        "plan-journal"
    }

    /// Records the unit; the draft is left as it is.
    async fn apply(
        &self,
        _: &mut devlanes_core::contrib::LaunchDraft,
        cx: &devlanes_core::contrib::ContribCx<'_>,
    ) -> Result<(), Error> {
        if let Ok(mut planned) = self.planned.0.lock() {
            planned.push(format!("{:?} {}", cx.kind, cx.name));
        }
        Ok(())
    }
}

/// Contributor that adds the launch note `note for <name>` to every unit.
pub struct NoteContributor;

#[async_trait]
impl devlanes_core::contrib::Contributor for NoteContributor {
    fn id(&self) -> &'static str {
        "note"
    }

    /// Adds the note; the rest of the draft is left as it is.
    async fn apply(
        &self,
        draft: &mut devlanes_core::contrib::LaunchDraft,
        cx: &devlanes_core::contrib::ContribCx<'_>,
    ) -> Result<(), Error> {
        draft.notes.push(format!("note for {}", cx.name));
        Ok(())
    }
}

/// Records every spawned script in order.
#[derive(Default, Clone)]
pub struct Journal(pub Arc<Mutex<Vec<String>>>);

impl Journal {
    /// Snapshot of the recorded scripts.
    pub fn entries(&self) -> Vec<String> {
        self.0.lock().map(|e| e.clone()).unwrap_or_default()
    }
}

/// Runner whose units follow the script in their command.
#[derive(Default, Clone)]
pub struct FakeRunner {
    pub journal: Journal,
    /// `<unit pid> <columns>x<rows>` for every resize, in order.
    pub resizes: Journal,
    /// Identity given to `stubborn` units, e.g. the test process's own.
    pub stubborn_identity: Arc<Mutex<Option<ProcessIdentity>>>,
    /// Opened by [`FakeRunner::release`]; `hold` waits for it.
    pub gate: Gate,
    /// `<pid> <Power>` for every power change of a unit, in order.
    pub powers: Journal,
    /// Units answer `Unsupported` to throttling, as on Linux.
    pub no_throttle: Arc<AtomicBool>,
    /// What the next GUI hosts do.
    pub gui: Arc<Mutex<GuiHost>>,
    /// Every GUI host spawned, in order, with its pattern while it serves one.
    pub gui_hosts: Arc<Mutex<Vec<SpawnedHost>>>,
}

/// What a fake GUI host does once spawned.
#[derive(Debug, Clone, Default)]
pub enum GuiHost {
    /// Serves the test pattern on its `--listen` address, announcing
    /// `WAYLAND_DISPLAY=devlanes-test` and the removal of `DISPLAY`.
    #[default]
    Serve,
    /// Prints this line instead of a ready line, then runs until stopped.
    Line(String),
    /// Writes this on standard error and exits with the code, printing nothing.
    Exit(i32, String),
    /// Serves as [`GuiHost::Serve`] but ignores the token, so it refuses the
    /// daemon's control connection.
    Tokenless,
}

/// A GUI host the fake runner spawned.
#[derive(Clone)]
pub struct SpawnedHost {
    pub unit: Arc<FakeUnit>,
    /// The pattern it serves, in [`GuiHost::Serve`].
    pub pattern: Option<devlanes_gui_host::TestPatternHandle>,
}

impl FakeRunner {
    /// The GUI hosts spawned so far.
    pub fn hosts(&self) -> Vec<SpawnedHost> {
        self.gui_hosts.lock().map(|h| h.clone()).unwrap_or_default()
    }
}

/// What `hold` waits on: a test opens it once it has seen what it waits for, so
/// a unit stays busy exactly as long as the test needs instead of a fixed time.
#[derive(Clone)]
pub struct Gate(Arc<watch::Sender<bool>>);

impl Default for Gate {
    /// Closed.
    fn default() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }
}

impl FakeRunner {
    /// Lets every `hold` (now and later) go on.
    pub fn release(&self) {
        self.gate.0.send_replace(true);
    }
}

/// Extracts the script from `/bin/sh -c <script>` or argv.
fn script_of(spec: &LaunchSpec) -> String {
    if spec.program == "/bin/sh" && spec.args.first().is_some_and(|a| a == "-c") {
        return spec.args.get(1).cloned().unwrap_or_default();
    }
    std::iter::once(spec.program.clone())
        .chain(spec.args.iter().cloned())
        .collect::<Vec<_>>()
        .join(" ")
}

#[async_trait]
impl UnitRunner for FakeRunner {
    /// Starts a scripted unit.
    async fn spawn(&self, spec: LaunchSpec) -> Result<Arc<dyn ManagedUnit>, Error> {
        let script = script_of(&spec);
        if let Ok(mut journal) = self.journal.0.lock() {
            journal.push(script.clone());
        }
        if script.split(';').any(|command| command.trim() == "lag") {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if script.split(';').any(|command| command.trim() == "nospawn") {
            return Err(Error::Io(std::io::ErrorKind::NotFound.into()));
        }
        let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
        let (sender, first) = broadcast::channel(256);
        let stubborn = script
            .split(';')
            .any(|command| command.trim() == "stubborn");
        let renders = script.split(';').any(|command| command.trim() == "render");
        let stop_code = script.split(';').find_map(|command| {
            command
                .trim()
                .strip_prefix("onstop ")
                .and_then(|code| code.trim().parse().ok())
        });
        let real = if stubborn {
            self.stubborn_identity
                .lock()
                .ok()
                .and_then(|identity| *identity)
        } else {
            None
        };
        let unit = Arc::new(FakeUnit {
            identity: real.unwrap_or(ProcessIdentity {
                pid,
                sid: pid,
                start_time: 1,
            }),
            stubborn: AtomicBool::new(stubborn),
            stop_code,
            renders,
            sender: Mutex::new(Some(sender)),
            first: Mutex::new(Some(first)),
            exit: watch::channel(None).0,
            stop: watch::channel(false).0,
            deaf: AtomicBool::new(false),
            resizes: self.resizes.clone(),
            leftovers: Mutex::default(),
            gate: self.gate.0.subscribe(),
            powers: self.powers.clone(),
            no_throttle: self.no_throttle.clone(),
            lingers: AtomicBool::new(false),
        });
        let runner = unit.clone();
        if spec.args.first().is_some_and(|arg| arg == "host") {
            let mode = self.gui.lock().map(|m| m.clone()).unwrap_or_default();
            let hosts = self.gui_hosts.clone();
            tokio::spawn(async move { runner.run_gui(spec.args, spec.env, mode, hosts).await });
        } else {
            tokio::spawn(async move { runner.run(script, spec.env).await });
        }
        Ok(unit)
    }
}

/// A scripted process.
pub struct FakeUnit {
    identity: ProcessIdentity,
    /// Set by `stubborn`: the next stop request is ignored.
    stubborn: AtomicBool,
    /// Set by `onstop`: the exit code a stop ends the unit with.
    stop_code: Option<i32>,
    /// Set by `render`.
    renders: bool,
    sender: Mutex<Option<broadcast::Sender<OutputChunk>>>,
    first: Mutex<Option<broadcast::Receiver<OutputChunk>>>,
    exit: watch::Sender<Option<ExitOutcome>>,
    stop: watch::Sender<bool>,
    /// Set by `deaf`: input never completes, like a process that stopped reading.
    deaf: AtomicBool,
    resizes: Journal,
    /// `(left_running, escaped)` recorded by `daemonize` and `escape`.
    leftovers: Mutex<(Vec<LeftProcess>, Vec<LeftProcess>)>,
    /// The runner's [`Gate`], for `hold`.
    gate: watch::Receiver<bool>,
    /// The runner's [`FakeRunner::powers`].
    powers: Journal,
    /// The runner's [`FakeRunner::no_throttle`].
    no_throttle: Arc<AtomicBool>,
    /// A serving GUI host: a stop ends it only once its port closed.
    lingers: AtomicBool,
}

impl FakeUnit {
    /// Writes one output line.
    fn print(&self, text: &str) {
        self.write(&format!("{text}\r\n"));
    }

    /// Writes one output chunk as it is.
    fn write(&self, text: &str) {
        if let Ok(sender) = self.sender.lock()
            && let Some(sender) = sender.as_ref()
        {
            let _ = sender.send(OutputChunk {
                stream: OutputStream::Terminal,
                bytes: Bytes::from(text.to_owned()),
            });
        }
    }

    /// Ends the unit: closes output (so the host's pump finishes) and publishes the exit.
    fn end(&self, outcome: ExitOutcome) {
        if self.exit.borrow().is_some() {
            return;
        }
        if let Ok(mut sender) = self.sender.lock() {
            sender.take();
        }
        // send_replace: `send` drops the value while nobody waits yet.
        self.exit.send_replace(Some(outcome));
    }

    /// Interprets the script.
    async fn run(self: Arc<Self>, script: String, env: BTreeMap<String, String>) {
        // Let the host subscribe before the first byte, like a real process start.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut stopped = self.stop.subscribe();
        for command in script.split(';').map(str::trim).filter(|c| !c.is_empty()) {
            let (word, rest) = command.split_once(' ').unwrap_or((command, ""));
            match word {
                "echo" => self.print(rest),
                "draw" => {
                    let (row, text) = rest.split_once(' ').unwrap_or((rest, ""));
                    self.write(&format!("\x1b[{row};1H{text}"));
                }
                "nap" => {
                    let ms = rest.trim().parse().unwrap_or(0);
                    tokio::select! {
                        _ = stopped.wait_for(|s| *s) => return,
                        () = tokio::time::sleep(Duration::from_millis(ms)) => {}
                    }
                }
                "hold" => {
                    let mut gate = self.gate.clone();
                    tokio::select! {
                        _ = stopped.wait_for(|s| *s) => return,
                        _ = gate.wait_for(|open| *open) => {}
                    }
                }
                "deaf" => self.deaf.store(true, Ordering::SeqCst),
                // Read at spawn.
                "render" | "onstop" => {}
                "printenv" => self.print(env.get(rest).map_or("", String::as_str)),
                "daemonize" | "escape" => {
                    let process = LeftProcess {
                        pid: NEXT_PID.fetch_add(1, Ordering::Relaxed),
                        command: rest.to_owned(),
                    };
                    if let Ok(mut leftovers) = self.leftovers.lock() {
                        if word == "daemonize" {
                            leftovers.0.push(process);
                        } else {
                            leftovers.1.push(process);
                        }
                    }
                }
                "exit" => {
                    let code = rest.trim().parse().unwrap_or(0);
                    self.end(ExitOutcome {
                        code: Some(code),
                        signal: None,
                    });
                    return;
                }
                "killed" => {
                    self.end(ExitOutcome {
                        code: None,
                        signal: rest.trim().parse().ok(),
                    });
                    return;
                }
                "fail" => {
                    self.print("boom");
                    self.end(ExitOutcome {
                        code: Some(1),
                        signal: None,
                    });
                    return;
                }
                "serve" | "sleep" => {
                    let listener = match env.get("PORT").and_then(|p| p.parse::<u16>().ok()) {
                        Some(port) if word == "serve" => {
                            let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
                                .await
                                .ok();
                            self.print(&format!("listening on {port}"));
                            listener
                        }
                        _ => None,
                    };
                    let accept = async {
                        match &listener {
                            Some(listener) => loop {
                                let _ = listener.accept().await;
                            },
                            None => std::future::pending::<()>().await,
                        }
                    };
                    tokio::select! {
                        _ = stopped.wait_for(|s| *s) => {}
                        () = accept => {}
                    }
                    drop(listener);
                    return;
                }
                "tcp-echo" | "http" | "http-keep" => {
                    let Some(port) = env.get("PORT").and_then(|p| p.parse::<u16>().ok()) else {
                        self.print("no PORT");
                        continue;
                    };
                    let Ok(listener) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await
                    else {
                        self.fail_bind(port);
                        return;
                    };
                    self.print(&format!("listening on {port}"));
                    let body = rest.to_owned();
                    let kind = word.to_owned();
                    let accept = async {
                        loop {
                            let Ok((stream, _)) = listener.accept().await else {
                                continue;
                            };
                            let body = body.clone();
                            let kind = kind.clone();
                            tokio::spawn(async move {
                                if kind == "http" {
                                    answer_http(stream, &body).await;
                                } else if kind == "http-keep" {
                                    keep_answering(stream, &body).await;
                                } else {
                                    let (mut read, mut write) = stream.into_split();
                                    let _ = tokio::io::copy(&mut read, &mut write).await;
                                }
                            });
                        }
                    };
                    tokio::select! {
                        _ = stopped.wait_for(|s| *s) => {}
                        () = accept => {}
                    }
                    return;
                }
                other => self.print(&format!("unknown {other}")),
            }
        }
        self.end(ExitOutcome {
            code: Some(0),
            signal: None,
        });
    }
}

impl FakeUnit {
    /// Writes `text` on `stream` as one chunk.
    fn write_on(&self, stream: OutputStream, text: &str) {
        if let Ok(sender) = self.sender.lock()
            && let Some(sender) = sender.as_ref()
        {
            let _ = sender.send(OutputChunk {
                stream,
                bytes: Bytes::from(text.to_owned()),
            });
        }
    }

    /// Ends the unit on its own with exit `code`, as a crash would.
    pub fn crash(&self, code: i32) {
        self.stop.send_replace(true);
        self.end(ExitOutcome {
            code: Some(code),
            signal: None,
        });
    }

    /// Whether the unit ended.
    pub fn ended(&self) -> bool {
        self.exit.borrow().is_some()
    }

    /// The unit's identity.
    pub fn pid(&self) -> u32 {
        self.identity.pid
    }

    /// Runs as a GUI host started with `args` and `env`, doing what `mode`
    /// says, and records itself in `hosts`.
    async fn run_gui(
        self: Arc<Self>,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        mode: GuiHost,
        hosts: Arc<Mutex<Vec<SpawnedHost>>>,
    ) {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut stopped = self.stop.subscribe();
        let tokenless = matches!(mode, GuiHost::Tokenless);
        let record = |pattern| {
            if let Ok(mut hosts) = hosts.lock() {
                hosts.push(SpawnedHost {
                    unit: self.clone(),
                    pattern,
                });
            }
        };
        let arg = |name: &str| {
            args.iter()
                .position(|arg| arg == name)
                .and_then(|at| args.get(at + 1))
                .cloned()
                .unwrap_or_default()
        };
        match mode {
            GuiHost::Exit(code, stderr) => {
                record(None);
                self.write_on(OutputStream::Stderr, &format!("{stderr}\n"));
                self.end(ExitOutcome {
                    code: Some(code),
                    signal: None,
                });
            }
            GuiHost::Line(line) => {
                record(None);
                self.write_on(OutputStream::Stdout, &format!("{line}\n"));
                let _ = stopped.wait_for(|s| *s).await;
            }
            GuiHost::Serve | GuiHost::Tokenless => {
                let Ok(listener) = tokio::net::TcpListener::bind(arg("--listen")).await else {
                    record(None);
                    self.write_on(OutputStream::Stderr, "cannot listen\n");
                    self.end(ExitOutcome {
                        code: Some(1),
                        signal: None,
                    });
                    return;
                };
                let (backend, pattern) = devlanes_gui_host::TestPattern::new(Default::default());
                let Ok(running) = devlanes_gui_host::start_backend(backend).await else {
                    return;
                };
                let address = listener.local_addr().expect("bound");
                self.lingers.store(true, Ordering::SeqCst);
                let env_out = [
                    (
                        "WAYLAND_DISPLAY".to_owned(),
                        Some("devlanes-test".to_owned()),
                    ),
                    ("DISPLAY".to_owned(), None),
                    ("GDK_BACKEND".to_owned(), None),
                ];
                let ready = devlanes_gui_proto::ready::Ready::new(
                    address,
                    devlanes_version::VERSION,
                    &env_out,
                    false,
                );
                record(Some(pattern));
                self.write_on(OutputStream::Stdout, &format!("{}\n", ready.to_line()));
                let mut options = devlanes_gui_host::ServeOptions::new(arg("--service"));
                options.control_token = env
                    .get(devlanes_gui_proto::ready::TOKEN_ENV)
                    .filter(|_| !tokenless)
                    .map(|token| devlanes_gui_proto::Token::new(token.clone()));
                let shutdown = options.shutdown.clone();
                let serve = devlanes_gui_host::serve(listener, running, options);
                tokio::pin!(serve);
                let asked = tokio::select! {
                    _ = stopped.wait_for(|s| *s) => true,
                    _ = &mut serve => false,
                };
                if asked {
                    shutdown.cancel();
                    let _ = serve.await;
                }
                self.end(ExitOutcome {
                    code: Some(0),
                    signal: None,
                });
            }
        }
    }

    /// Exits like a server whose port is taken.
    fn fail_bind(&self, port: u16) {
        self.print(&format!("port {port} in use"));
        self.end(ExitOutcome {
            code: Some(98),
            signal: None,
        });
    }
}

/// Answers one HTTP/1.1 request with `body` and closes.
async fn answer_http(mut stream: tokio::net::TcpStream, body: &str) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut request = Vec::new();
    let mut buffer = [0u8; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(n) => request.extend_from_slice(&buffer[..n]),
        }
    }
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Answers every request on `stream` with `body` and keeps the connection,
/// as a dev server does, until the client asks to close. A WebSocket upgrade
/// gets `101`, then `body` and a newline, then an echo of what the client sends.
async fn keep_answering(mut stream: tokio::net::TcpStream, body: &str) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut pending = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        while !pending.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => return,
                Ok(n) => pending.extend_from_slice(&buffer[..n]),
            }
        }
        let end = pending
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map_or(pending.len(), |at| at + 4);
        let head = String::from_utf8_lossy(&pending[..end]).to_ascii_lowercase();
        pending.drain(..end);
        if head.contains("upgrade: websocket") {
            let greeting = format!(
                "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: upgrade\r\n\r\n{body}\n"
            );
            if stream.write_all(greeting.as_bytes()).await.is_err() {
                return;
            }
            let (mut read, mut write) = stream.into_split();
            let _ = tokio::io::copy(&mut read, &mut write).await;
            return;
        }
        let closing = head.contains("connection: close");
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\n{}\r\n{body}",
            body.len(),
            if closing { "connection: close\r\n" } else { "" }
        );
        if stream.write_all(response.as_bytes()).await.is_err() || closing {
            let _ = stream.shutdown().await;
            return;
        }
    }
}

#[async_trait]
impl Unit for FakeUnit {
    /// Echoes input back as output, like a terminal in cooked mode.
    async fn input(&self, bytes: Bytes) -> Result<(), Error> {
        if self.exit.borrow().is_some() {
            return Err(Error::Exited);
        }
        if self.deaf.load(Ordering::SeqCst) {
            // A full PTY buffer: the write returns only once the unit goes away.
            let _ = self.stop.subscribe().wait_for(|stopped| *stopped).await;
            return Err(Error::Exited);
        }
        self.print(&String::from_utf8_lossy(&bytes));
        Ok(())
    }
    /// Accepts any size and records it.
    async fn resize(&self, size: TerminalSize) -> Result<(), Error> {
        if let Ok(mut resizes) = self.resizes.0.lock() {
            resizes.push(format!(
                "{} {}x{}",
                self.identity.pid, size.columns, size.rows
            ));
        }
        Ok(())
    }
    /// Ends the unit with the requested signal, or the `onstop` code
    /// (`stubborn`: from the second request).
    async fn stop(&self, policy: StopPolicy) -> Result<(), Error> {
        if self.stubborn.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        self.stop.send_replace(true);
        // A GUI host ends once it closed its port, as a process exits after
        // its listener closed.
        if self.lingers.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.end(ExitOutcome {
            code: self.stop_code,
            signal: self
                .stop_code
                .is_none()
                .then(|| signal_number(policy.signal)),
        });
        Ok(())
    }
    /// Waits for the exit.
    async fn wait(&self) -> Result<ExitOutcome, Error> {
        let mut exit = self.exit.subscribe();
        let outcome = exit
            .wait_for(Option::is_some)
            .await
            .map_err(|_| Error::Exited)?;
        outcome.ok_or(Error::Exited)
    }
    /// The first call sees everything since spawn.
    fn output(&self) -> broadcast::Receiver<OutputChunk> {
        if let Ok(mut first) = self.first.lock()
            && let Some(first) = first.take()
        {
            return first;
        }
        match self
            .sender
            .lock()
            .ok()
            .and_then(|s| s.as_ref().map(broadcast::Sender::subscribe))
        {
            Some(receiver) => receiver,
            None => broadcast::channel(1).1,
        }
    }
    /// The leader only.
    async fn subjects(&self) -> Result<Vec<ProcessIdentity>, Error> {
        Ok(vec![self.identity])
    }
    /// Set by `render`.
    fn renders_screen(&self) -> bool {
        self.renders
    }
    /// Records `<pid> <level>` in the runner's power journal; throttling is
    /// `Unsupported` while [`FakeRunner::no_throttle`] is set, as on Linux.
    async fn set_power(&self, power: Power) -> Result<(), Error> {
        if self.exit.borrow().is_some() {
            return Err(Error::Exited);
        }
        if power == Power::Throttled && self.no_throttle.load(Ordering::SeqCst) {
            return Err(Error::Unsupported("throttling".into()));
        }
        if let Ok(mut powers) = self.powers.0.lock() {
            powers.push(format!("{} {power:?}", self.identity.pid));
        }
        Ok(())
    }
}

#[async_trait]
impl ManagedUnit for FakeUnit {
    /// Synthetic identity.
    fn identity(&self) -> Option<ProcessIdentity> {
        Some(self.identity)
    }
    /// Nothing is inspected.
    async fn listening_ports(&self) -> Vec<u16> {
        Vec::new()
    }
    /// The outcome plus what `daemonize` and `escape` recorded.
    fn exit_details(&self) -> Option<ExitDetails> {
        let outcome = (*self.exit.borrow())?;
        let (left_running, escaped) = self.leftovers.lock().ok()?.clone();
        Some(ExitDetails {
            outcome,
            left_running,
            escaped,
        })
    }
}

/// Process table with a fixed set of "alive" identities.
#[derive(Default, Clone)]
pub struct FakeProcesses {
    pub alive: Arc<Mutex<BTreeSet<u32>>>,
    pub killed: Arc<Mutex<Vec<u32>>>,
    /// PIDs resumed after a crash that may have left them frozen.
    pub resumed: Arc<Mutex<Vec<u32>>>,
}

#[async_trait]
impl ProcessTable for FakeProcesses {
    /// Alive when the PID was registered.
    async fn alive(&self, identity: ProcessIdentity) -> bool {
        self.alive.lock().is_ok_and(|a| a.contains(&identity.pid))
    }
    /// Records the kill.
    async fn terminate(&self, identity: ProcessIdentity, _: Duration) {
        if let Ok(mut alive) = self.alive.lock() {
            alive.remove(&identity.pid);
        }
        if let Ok(mut killed) = self.killed.lock() {
            killed.push(identity.pid);
        }
    }
    /// Records the resume.
    async fn resume(&self, identity: ProcessIdentity) {
        if let Ok(mut resumed) = self.resumed.lock() {
            resumed.push(identity.pid);
        }
    }
}

/// A line pushed to following log streams with its index in the log; `None`
/// ends them.
type LiveLine = Option<(usize, String)>;

/// Infra provider recording calls; one per-lane port `db/5432`.
#[derive(Default, Clone)]
pub struct FakeInfra {
    pub calls: Journal,
    /// Read-only questions (`port_needs`, `namespace`, `observe`), which the
    /// real provider answers with Docker calls.
    pub queries: Journal,
    /// `StartedAt` of the running `db` replicas; [`FIRST_RUN`] when unset.
    pub db_run: Arc<Mutex<Option<String>>>,
    /// `StartedAt` of the running `cache`; [`FIRST_RUN`] when unset.
    pub cache_run: Arc<Mutex<Option<String>>>,
    /// Once set, the next `namespace` answers with the current `cache`, then
    /// moves it to this port and run, as a container that restarts during a
    /// read.
    pub after_namespace: Arc<Mutex<Option<(u16, String)>>>,
    /// When set, `up` fails with this error.
    pub fail_up: Arc<Mutex<Option<InfraError>>>,
    /// When set, `lane_resources` fails with this error, as without Docker.
    pub fail_resources: Arc<Mutex<Option<InfraError>>>,
    /// When set, the state `namespace` reports for the lane's `db`, such as
    /// `exited 1` for one an `up` that failed never started. `healthy`
    /// otherwise. An `exited` one does not run for `observe`.
    pub namespace_db_state: Arc<Mutex<Option<String>>>,
    /// Lines every container's log holds. Line `n` is stamped [`fake_timestamp`]`(n)`.
    pub logs: Arc<Mutex<Vec<String>>>,
    /// `<docker> tail=<tail> follow=<follow>` for every `container_logs` call.
    pub log_requests: Journal,
    /// Replicas of the lane's `db` service; 0 and 1 both mean one container.
    pub db_replicas: Arc<Mutex<usize>>,
    /// New lines for following streams ([`FakeInfra::push_log`]); `None` ends
    /// them, as Docker does when the container stops.
    live: Arc<std::sync::OnceLock<broadcast::Sender<LiveLine>>>,
    /// Snapshots `progress` hands out in turn, the last one for good. While
    /// any is left, `up` waits until the last was handed out.
    pub progress: Arc<Mutex<std::collections::VecDeque<Vec<PhaseContainer>>>>,
    /// Fired when `progress` handed out the last snapshot.
    pub progress_read: Arc<tokio::sync::Notify>,
    /// Container events and resyncs, sent with [`FakeInfra::emit`] and
    /// [`FakeInfra::resync`].
    events: Arc<std::sync::OnceLock<broadcast::Sender<InfraWatch>>>,
    /// The host port the shared `cache` publishes; 6379 when unset.
    pub cache_port: Arc<Mutex<Option<u16>>>,
    /// `cache` is down: `namespace` leaves it out, as Compose lists only
    /// running containers, `observe` reports it exited and `wait_healthy`
    /// skips it.
    pub cache_down: Arc<Mutex<bool>>,
    /// `up` brings `cache` back, as `compose up` starts stopped containers.
    pub up_revives_cache: Arc<Mutex<bool>>,
    /// When set, `wait_healthy` waits for a notification before it answers.
    pub wait_gate: Arc<Mutex<Option<Arc<tokio::sync::Notify>>>>,
    /// When set, `up` waits for a notification after recording `up <lane>`.
    pub up_gate: Arc<Mutex<Option<Arc<tokio::sync::Notify>>>>,
    /// When set, `down` waits for a notification between recording `down`
    /// and `down done`.
    pub down_gate: Arc<Mutex<Option<Arc<tokio::sync::Notify>>>>,
    /// `port_needs` builds its needs from the spec's plain containers as the
    /// real provider does, instead of the fixed lane need `infra.db/5432`.
    pub ports_from_spec: Arc<Mutex<bool>>,
    /// `observe` answers `Unknown` for every key, as when Docker times out.
    pub observe_unknown: Arc<Mutex<bool>>,
    /// `observe` answers that the engine does not run, as when its endpoint
    /// refuses the connection.
    pub engine_down: Arc<Mutex<bool>>,
}

/// The `StartedAt` of a container whose run no test set.
pub const FIRST_RUN: &str = "2026-01-01T00:00:00Z";

impl FakeInfra {
    /// Sends a container event to the engine.
    pub fn emit(&self, event: InfraEvent) {
        let _ = self.sender().send(InfraWatch::Container(event));
    }

    /// Tells the engine that events may have been lost.
    pub fn resync(&self) {
        let _ = self.sender().send(InfraWatch::Resync);
    }

    /// The event channel, made on first use.
    fn sender(&self) -> &broadcast::Sender<InfraWatch> {
        self.events.get_or_init(|| broadcast::channel(16).0)
    }

    /// The run in `slot`, or [`FIRST_RUN`].
    fn run(slot: &Mutex<Option<String>>) -> StartedAt {
        slot.lock()
            .ok()
            .and_then(|run| run.clone())
            .unwrap_or_else(|| FIRST_RUN.to_owned())
            .parse()
            .expect("a started run")
    }

    /// What the engine says about `key` of `spec`: the lane's `db` replicas
    /// and the shared `cache`, each running unless a knob says otherwise.
    fn observation(&self, spec: &InfraSpec, key: &str) -> Observation {
        if self.engine_down.lock().is_ok_and(|down| *down) {
            return Observation::EngineStopped;
        }
        if self.observe_unknown.lock().is_ok_and(|unknown| *unknown) {
            return Observation::Unknown;
        }
        match key {
            "db" => {
                let state = self.namespace_db_state.lock().ok().and_then(|s| s.clone());
                if let Some(state) = state.filter(|state| state.starts_with("exited")) {
                    return Observation::NotRunning { state };
                }
                let replicas = self.db_replicas.lock().map_or(1, |r| (*r).max(1));
                let run = Self::run(&self.db_run);
                Observation::Running(
                    (1..=replicas)
                        .map(|replica| ContainerRun {
                            docker: format!("{}-lane{}-db-{replica}", spec.project, spec.lane),
                            started_at: run.clone(),
                        })
                        .collect(),
                )
            }
            "cache" if self.cache_down.lock().is_ok_and(|down| *down) => Observation::NotRunning {
                state: "exited 0".into(),
            },
            "cache" => Observation::Running(vec![ContainerRun {
                docker: format!("{}-cache-1", spec.project),
                started_at: Self::run(&self.cache_run),
            }]),
            _ => Observation::NotRunning {
                state: "missing".into(),
            },
        }
    }

    /// The live log channel, made on first use.
    fn live(&self) -> &broadcast::Sender<LiveLine> {
        self.live.get_or_init(|| broadcast::channel(64).0)
    }

    /// Appends a line to every container's log and sends it to following streams.
    pub fn push_log(&self, line: &str) {
        let Ok(mut logs) = self.logs.lock() else {
            return;
        };
        logs.push(line.to_owned());
        let _ = self.live().send(Some((logs.len() - 1, line.to_owned())));
    }

    /// Ends every following stream, like a container that stopped.
    pub fn end_logs(&self) {
        let _ = self.live().send(None);
    }
    /// Records a call.
    fn record(&self, call: String) {
        if let Ok(mut calls) = self.calls.0.lock() {
            calls.push(call);
        }
    }

    /// Records a read-only question.
    fn query(&self, name: &str) {
        if let Ok(mut queries) = self.queries.0.lock() {
            queries.push(name.to_owned());
        }
    }

    /// Namespace from the allocated port and the cache's current one.
    fn namespace(&self, spec: &InfraSpec) -> Value {
        let port = spec.ports.get("infra.db/5432").copied();
        let mut namespace = json!({"db": {"port": port, "ports": {"5432": port}}});
        if !self.cache_down.lock().is_ok_and(|down| *down) {
            let cache = self.cache_port.lock().ok().and_then(|p| *p).unwrap_or(6379);
            namespace["cache"] = json!({"port": cache, "ports": {"6379": cache}});
        }
        namespace
    }

    /// The lane's `db` container (one per replica) in `db_state` and a shared
    /// `cache`, named like compose would.
    fn containers(&self, spec: &InfraSpec, db_state: &str) -> Vec<InfraContainer> {
        let replicas = self.db_replicas.lock().map_or(1, |r| (*r).max(1));
        let mut containers: Vec<InfraContainer> = (1..=replicas)
            .map(|replica| InfraContainer {
                name: "db".into(),
                docker: format!("{}-lane{}-db-{replica}", spec.project, spec.lane),
                shared: false,
                compose_project: Some(format!("{}-lane{}", spec.project, spec.lane)),
                publishes: true,
                state: Some(db_state.to_owned()),
            })
            .collect();
        if !self.cache_down.lock().is_ok_and(|down| *down) {
            containers.push(InfraContainer {
                name: "cache".into(),
                docker: format!("{}-cache-1", spec.project),
                shared: true,
                compose_project: Some(spec.project.clone()),
                publishes: true,
                state: None,
            });
        }
        containers
    }
}

#[async_trait]
impl InfraProvider for FakeInfra {
    async fn port_needs(&self, spec: &InfraSpec) -> Result<Vec<InfraPortNeed>, InfraError> {
        self.query("port_needs");
        // As the real provider: one need per declared port, from the lane's block
        // for a `per_lane` container and from the project's shared block otherwise.
        if self.ports_from_spec.lock().is_ok_and(|on| *on) {
            return Ok(spec
                .containers
                .iter()
                .flat_map(|container| {
                    container.ports.iter().map(|(name, _)| InfraPortNeed {
                        scope: if container.per_lane {
                            PortScope::Lane
                        } else {
                            PortScope::Shared
                        },
                        unit: format!("infra.{}", container.name),
                        name: name.clone(),
                    })
                })
                .collect());
        }
        Ok(vec![InfraPortNeed {
            scope: PortScope::Lane,
            unit: "infra.db".into(),
            name: "5432".into(),
        }])
    }
    async fn up(&self, spec: &InfraSpec) -> Result<InfraUp, InfraError> {
        self.record(format!("up {}", spec.lane));
        let gate = self.up_gate.lock().ok().and_then(|gate| gate.clone());
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if let Some(error) = self.fail_up.lock().ok().and_then(|e| e.clone()) {
            return Err(error);
        }
        if self.up_revives_cache.lock().is_ok_and(|revive| *revive)
            && let Ok(mut down) = self.cache_down.lock()
        {
            *down = false;
        }
        let scripted = self.progress.lock().is_ok_and(|script| !script.is_empty());
        if scripted {
            let read = self.progress_read.notified();
            let _ = tokio::time::timeout(Duration::from_secs(20), read).await;
        }
        Ok(InfraUp {
            namespace: self.namespace(spec),
            setup_env: BTreeMap::from([("COMPOSE_PROJECT_NAME".into(), "fake".into())]),
            report: json!({"services": ["db"]}),
            containers: self.containers(spec, "healthy"),
        })
    }
    async fn namespace(&self, spec: &InfraSpec) -> Result<InfraUp, InfraError> {
        self.query("namespace");
        let namespace = self.namespace(spec);
        if let Some((port, run)) = self.after_namespace.lock().ok().and_then(|mut a| a.take()) {
            *self.cache_port.lock().expect("lock") = Some(port);
            *self.cache_run.lock().expect("lock") = Some(run);
        }
        Ok(InfraUp {
            namespace,
            // As Compose's provider: the same env `up` gives, nothing started.
            setup_env: BTreeMap::from([("COMPOSE_PROJECT_NAME".into(), "fake".into())]),
            containers: self.containers(
                spec,
                &self
                    .namespace_db_state
                    .lock()
                    .ok()
                    .and_then(|state| state.clone())
                    .unwrap_or_else(|| "healthy".into()),
            ),
            ..InfraUp::default()
        })
    }
    async fn observe(&self, spec: &InfraSpec, keys: &[String]) -> BTreeMap<String, Observation> {
        self.query("observe");
        keys.iter()
            .map(|key| (key.clone(), self.observation(spec, key)))
            .collect()
    }
    /// The lane's `db` and the shared `cache`, whatever the config says.
    async fn declared(
        &self,
        _: &InfraSpec,
    ) -> Result<std::collections::BTreeSet<String>, InfraError> {
        Ok(["cache", "db"].map(String::from).into())
    }
    /// As Compose's provider: the env `up` gives, whatever runs.
    async fn setup_env(&self, _: &InfraSpec) -> BTreeMap<String, String> {
        BTreeMap::from([("COMPOSE_PROJECT_NAME".into(), "fake".into())])
    }
    async fn status(&self, _: &InfraSpec) -> Result<Value, InfraError> {
        Ok(json!({"db": "healthy"}))
    }
    fn events(&self) -> Option<broadcast::Receiver<InfraWatch>> {
        Some(self.sender().subscribe())
    }
    /// Records `down` on entry, waits for [`FakeInfra::down_gate`] when one is
    /// set, then records `down done`.
    async fn down(&self, _: &SharedInfraSpec) -> Result<Value, InfraError> {
        self.record("down".into());
        let gate = self.down_gate.lock().ok().and_then(|gate| gate.clone());
        if let Some(gate) = gate {
            gate.notified().await;
        }
        self.record("down done".into());
        Ok(json!({"stopped": ["db"]}))
    }
    /// The spec's shared plain containers; the fake runs no Compose.
    async fn shared_names(
        &self,
        spec: &SharedInfraSpec,
    ) -> Result<std::collections::BTreeSet<String>, InfraError> {
        Ok(spec.containers.iter().cloned().collect())
    }
    async fn remove_lane(&self, _: &str, lane: u32) -> Result<Value, InfraError> {
        self.record(format!("remove {lane}"));
        Ok(json!({"containers": []}))
    }
    /// The lane's compose `db` and one volume, as the real provider lists them.
    async fn lane_resources(&self, project: &str, lane: u32) -> Result<Value, InfraError> {
        self.query("lane_resources");
        if let Some(error) = self.fail_resources.lock().ok().and_then(|e| e.clone()) {
            return Err(error);
        }
        Ok(json!({
            "compose_project": format!("{project}-lane{lane}"),
            "containers": [{"name": format!("{project}-lane{lane}-db-1"), "kind": "compose"}],
            "volumes": [{"name": format!("{project}-lane{lane}_pgdata"), "bytes": 4096}],
        }))
    }
    /// Records `wait <docker names>`, waits for the gate when one is set and
    /// skips the containers that are down.
    async fn wait_healthy(
        &self,
        _: &InfraSpec,
        containers: &[InfraContainer],
        _: Duration,
    ) -> Result<Vec<String>, InfraError> {
        let names: Vec<&str> = containers.iter().map(|c| c.docker.as_str()).collect();
        self.record(format!("wait {}", names.join(" ")));
        let gate = self.wait_gate.lock().ok().and_then(|gate| gate.clone());
        if let Some(gate) = gate {
            gate.notified().await;
        }
        let cache_down = self.cache_down.lock().is_ok_and(|down| *down);
        let db_down = self
            .namespace_db_state
            .lock()
            .ok()
            .and_then(|state| state.clone())
            .is_some_and(|state| state.starts_with("exited"));
        Ok(containers
            .iter()
            .filter(|c| {
                if c.name == "cache" {
                    cache_down
                } else {
                    db_down
                }
            })
            .map(|c| c.docker.clone())
            .collect())
    }
    /// The stored lines (the last `tail`), then live ones while following.
    async fn container_logs(
        &self,
        docker: &str,
        options: ContainerLogOptions,
    ) -> Result<BoxStream<'static, Result<ContainerLogChunk, InfraError>>, InfraError> {
        if let Ok(mut requests) = self.log_requests.0.lock() {
            requests.push(format!(
                "{docker} tail={:?} follow={}",
                options.tail, options.follow
            ));
        }
        let format = move |n: usize, line: &str| {
            let text = if options.timestamps {
                format!("{} {line}\n", fake_timestamp(n))
            } else {
                format!("{line}\n")
            };
            Ok(ContainerLogChunk {
                stderr: false,
                bytes: Bytes::from(text),
            })
        };
        // The receiver is made under the lock `push_log` takes, so no line is
        // missed or sent twice between the stored ones and the live ones.
        let (stored, receiver) = {
            let logs = self
                .logs
                .lock()
                .map_err(|_| InfraError::new("poisoned", "the fake's log lock is poisoned"))?;
            (logs.clone(), self.live().subscribe())
        };
        let start = options
            .tail
            .map_or(0, |tail| stored.len().saturating_sub(tail));
        let chunks: Vec<_> = stored
            .iter()
            .enumerate()
            .skip(start)
            .map(|(n, line)| format(n, line))
            .collect();
        let stored = futures_util::stream::iter(chunks);
        if !options.follow {
            return Ok(stored.boxed());
        }
        let live = futures_util::stream::unfold(receiver, move |mut receiver| async move {
            loop {
                match receiver.recv().await {
                    Ok(Some((n, line))) => return Some((format(n, &line), receiver)),
                    Ok(None) | Err(broadcast::error::RecvError::Closed) => return None,
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                }
            }
        });
        Ok(stored.chain(live).boxed())
    }
    async fn adopt(&self, _: &[String]) -> Result<Value, InfraError> {
        Ok(Value::Null)
    }
    /// Records the pause; one container per lane.
    async fn pause_lane(&self, _: &str, lane: u32) -> Result<usize, InfraError> {
        self.record(format!("pause {lane}"));
        Ok(1)
    }
    /// Records the unpause.
    async fn unpause_lane(&self, _: &str, lane: u32) -> Result<usize, InfraError> {
        self.record(format!("unpause {lane}"));
        Ok(0)
    }
    async fn doctor(&self) -> Value {
        json!({"docker": {"reachable": true}})
    }
    async fn progress(&self, spec: &InfraSpec) -> Vec<PhaseContainer> {
        self.query(&format!("progress {}", spec.lane));
        let Ok(mut script) = self.progress.lock() else {
            return Vec::new();
        };
        if script.len() > 1 {
            return script.pop_front().unwrap_or_default();
        }
        // `notify_one` keeps a permit, so an `up` not waiting yet still sees it.
        self.progress_read.notify_one();
        script.front().cloned().unwrap_or_default()
    }
}
