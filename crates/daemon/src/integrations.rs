//! Daemon-side contracts for injected integrations. The composition root implements
//! them over concrete crates (PTY runner, Compose/Docker, the proxy, metrics
//! collectors); tests implement them with in-memory fakes.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use devlanes_core::{
    ExitOutcome, LaunchSpec, OutputChunk, ProcessIdentity, StopPolicy, TerminalSize, Unit,
    contrib::{Contributor, ScriptRunner},
};
use futures_util::{future::BoxFuture, stream::BoxStream};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;

/// A spawned process that also reports its identity and listening ports.
#[async_trait]
pub trait ManagedUnit: Unit {
    /// Leader identity recorded in `unit_runs`; `None` when the runner cannot tell.
    fn identity(&self) -> Option<ProcessIdentity>;
    /// TCP ports the unit's process tree listens on (diagnostics only).
    async fn listening_ports(&self) -> Vec<u16>;
    /// How the unit ended, once it has; `None` while it runs or when the runner
    /// keeps no more than the [`ExitOutcome`] that [`Unit::wait`] returns.
    fn exit_details(&self) -> Option<ExitDetails> {
        None
    }
}

/// A finished unit's status plus the processes it left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitDetails {
    pub outcome: ExitOutcome,
    /// Daemons a task started outside its session, kept running on purpose
    /// ([`UnitRunner::spawn_task`]).
    pub left_running: Vec<devlanes_proto::LeftProcess>,
    /// Processes that survived the final sweep or still hold the unit's terminal
    /// or output pipe.
    pub escaped: Vec<devlanes_proto::LeftProcess>,
}

/// Spawns daemon-owned units.
#[async_trait]
pub trait UnitRunner: Send + Sync {
    /// Starts `spec` in its own session. The returned unit's first `output()`
    /// subscriber must receive everything since launch.
    async fn spawn(&self, spec: LaunchSpec) -> Result<Arc<dyn ManagedUnit>, devlanes_core::Error>;

    /// Starts a task. Unlike services, tasks may legitimately start daemons
    /// (`pg_ctl start`, `redis-server --daemonize yes`), so runners that sweep
    /// leftovers after a natural exit should spare descendants that left the task's
    /// session. Defaults to [`UnitRunner::spawn`].
    async fn spawn_task(
        &self,
        spec: LaunchSpec,
    ) -> Result<Arc<dyn ManagedUnit>, devlanes_core::Error> {
        self.spawn(spec).await
    }
}

/// Adapts any core [`devlanes_core::Runner`]; identity comes from the first subject.
pub struct CoreRunner<R>(pub R);

#[async_trait]
impl<R: devlanes_core::Runner> UnitRunner for CoreRunner<R> {
    /// Wraps the spawned unit and captures its leader identity once.
    async fn spawn(&self, spec: LaunchSpec) -> Result<Arc<dyn ManagedUnit>, devlanes_core::Error> {
        let unit = self.0.spawn(spec).await?;
        let identity = unit
            .subjects()
            .await
            .ok()
            .and_then(|s| s.into_iter().next());
        Ok(Arc::new(CoreUnit { unit, identity }))
    }
}

/// A core unit plus the identity captured right after spawn.
struct CoreUnit {
    unit: Arc<dyn Unit>,
    identity: Option<ProcessIdentity>,
}

#[async_trait]
impl Unit for CoreUnit {
    /// Delegates to the wrapped unit.
    async fn input(&self, bytes: Bytes) -> Result<(), devlanes_core::Error> {
        self.unit.input(bytes).await
    }
    /// Delegates to the wrapped unit.
    async fn resize(&self, size: TerminalSize) -> Result<(), devlanes_core::Error> {
        self.unit.resize(size).await
    }
    /// Delegates to the wrapped unit.
    async fn stop(&self, policy: StopPolicy) -> Result<(), devlanes_core::Error> {
        self.unit.stop(policy).await
    }
    /// Delegates to the wrapped unit.
    async fn wait(&self) -> Result<ExitOutcome, devlanes_core::Error> {
        self.unit.wait().await
    }
    /// Delegates to the wrapped unit.
    fn output(&self) -> broadcast::Receiver<OutputChunk> {
        self.unit.output()
    }
    /// Delegates to the wrapped unit.
    async fn subjects(&self) -> Result<Vec<ProcessIdentity>, devlanes_core::Error> {
        self.unit.subjects().await
    }
    /// Delegates to the wrapped unit.
    fn renders_screen(&self) -> bool {
        self.unit.renders_screen()
    }
    /// Delegates to the wrapped unit.
    async fn set_power(&self, power: devlanes_core::Power) -> Result<(), devlanes_core::Error> {
        self.unit.set_power(power).await
    }
}

#[async_trait]
impl ManagedUnit for CoreUnit {
    /// Identity captured at spawn.
    fn identity(&self) -> Option<ProcessIdentity> {
        self.identity
    }
    /// Core units expose no socket inspection.
    async fn listening_ports(&self) -> Vec<u16> {
        Vec::new()
    }
}

/// Lines of a failed command's stderr kept in errors; the end explains most failures.
pub const STDERR_TAIL_LINES: usize = 40;

/// Infra failures carry a machine code (`docker_unavailable`, `compose_failed`, ...)
/// and, when a command or API call failed, what ran, how it ended and its stderr.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{code}: {message}")]
pub struct InfraError {
    pub code: String,
    pub message: String,
    /// Full command line (`docker compose -p acme up ...`) or API call description.
    pub command: Option<String>,
    /// Exit status or signal (`exit status: 1`), HTTP status, or health state.
    pub status: Option<String>,
    /// Last [`STDERR_TAIL_LINES`] lines of stderr (or the engine's message), ANSI stripped.
    pub stderr: Option<String>,
}

impl InfraError {
    /// Builds an error with a stable code and a diagnostic message.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            command: None,
            status: None,
            stderr: None,
        }
    }

    /// Adds what failed. `stderr` is ANSI-stripped and cut to its last lines here, so
    /// every adapter reports the same shape.
    pub fn with_command(
        mut self,
        command: impl Into<String>,
        status: Option<String>,
        stderr: Option<&str>,
    ) -> Self {
        self.command = Some(command.into());
        self.status = status;
        self.stderr = stderr.map(stderr_tail);
        self
    }

    /// Error data for clients: `{message, command, status, stderr}`; unknown fields are null.
    pub fn data(&self) -> Value {
        serde_json::json!({
            "message": self.message,
            "command": self.command,
            "status": self.status,
            "stderr": self.stderr,
        })
    }
}

impl From<InfraError> for devlanes_proto::RpcError {
    /// Keeps the infra code; exit code 1.
    fn from(error: InfraError) -> Self {
        let data = error.data();
        devlanes_proto::RpcError::new(error.code, data, 1)
    }
}

/// ANSI-stripped last [`STDERR_TAIL_LINES`] lines of `text`.
fn stderr_tail(text: &str) -> String {
    let plain = strip_ansi_escapes::strip_str(text);
    let lines: Vec<&str> = plain.trim_end().lines().collect();
    let start = lines.len().saturating_sub(STDERR_TAIL_LINES);
    lines[start..].join("\n")
}

/// A plain container from `infra.containers`, after expression evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContainerDecl {
    pub name: String,
    pub image: String,
    pub command: Option<Vec<String>>,
    pub volumes: Vec<String>,
    /// Port name to container port, in declaration order.
    pub ports: Vec<(String, u16)>,
    pub per_lane: bool,
    pub env: BTreeMap<String, String>,
    /// Checked by the daemon after `up`; the infra phase waits for it.
    #[serde(skip)]
    pub ready: Option<devlanes_resolve::ContainerReady>,
}

/// Everything an infra provider needs for one lane, with expressions evaluated.
/// `infra.env` values may come from `.env` files; never log them.
#[derive(Debug, Clone)]
pub struct InfraSpec {
    pub project: String,
    pub lane: u32,
    /// Directory of `devlanes.yaml` in the lane's worktree.
    pub lane_dir: PathBuf,
    /// Directory of `devlanes.yaml` in the primary worktree.
    pub primary_dir: PathBuf,
    pub compose_files: Vec<PathBuf>,
    pub project_name: Option<String>,
    pub exclude: Vec<String>,
    pub per_lane: Vec<String>,
    pub profiles: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub containers: Vec<ContainerDecl>,
    /// The lane's port block, `(first, size)`.
    pub block: (u16, u16),
    /// The project's shared block for shared plain containers, if allocated.
    pub shared_block: Option<(u16, u16)>,
    /// Host ports allocated for [`InfraPortNeed`]s, keyed by `<unit>/<name>`.
    pub ports: BTreeMap<String, u16>,
    /// devlanes-owned directory for generated files such as compose overrides:
    /// `compose` in the lane's data folder, so `lane clean` deletes it.
    pub state_dir: PathBuf,
}

impl InfraSpec {
    /// True when the config declares no infra at all.
    pub fn is_empty(&self) -> bool {
        self.compose_files.is_empty() && self.containers.is_empty()
    }

    /// The part of the spec that names and finds the project's shared containers.
    pub fn shared(&self) -> SharedInfraSpec {
        SharedInfraSpec {
            project: self.project.clone(),
            primary_dir: self.primary_dir.clone(),
            compose_files: self.compose_files.clone(),
            project_name: self.project_name.clone(),
            exclude: self.exclude.clone(),
            per_lane: self.per_lane.clone(),
            profiles: self.profiles.clone(),
            env: self.env.clone(),
            containers: self
                .containers
                .iter()
                .filter(|container| !container.per_lane)
                .map(|container| container.name.clone())
                .collect(),
        }
    }
}

/// What names and finds a project's shared Compose project and its shared plain
/// containers, with expressions evaluated: what stopping them needs, without a
/// lane or a port block. `env` values may come from `.env` files; never log them.
#[derive(Debug, Clone)]
pub struct SharedInfraSpec {
    pub project: String,
    /// Directory of `devlanes.yaml` in the primary worktree.
    pub primary_dir: PathBuf,
    pub compose_files: Vec<PathBuf>,
    pub project_name: Option<String>,
    pub exclude: Vec<String>,
    pub per_lane: Vec<String>,
    pub profiles: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The plain containers of `infra.containers` whose `per_lane` is false.
    pub containers: Vec<String>,
}

/// Which block a requested infra port comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PortScope {
    Lane,
    Shared,
}

/// A host port an infra provider needs; `unit`/`name` become a stable offset key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InfraPortNeed {
    pub scope: PortScope,
    pub unit: String,
    pub name: String,
}

impl InfraPortNeed {
    /// Key used in [`InfraSpec::ports`].
    pub fn key(&self) -> String {
        format!("{}/{}", self.unit, self.name)
    }
}

/// Result of bringing a lane's infra up.
#[derive(Debug, Clone, Default)]
pub struct InfraUp {
    /// The `infra` expression namespace: `{name: {port, ports: {...}}}`.
    pub namespace: Value,
    /// `COMPOSE_PROJECT_NAME`, `COMPOSE_FILE`, `DEVLANES_COMPOSE_LANE_PROJECT`.
    pub setup_env: BTreeMap<String, String>,
    /// Structured report for clients (services, health, adopted containers).
    pub report: Value,
    /// Running containers behind the namespace entries, sampled for Docker stats.
    pub containers: Vec<InfraContainer>,
}

/// One running container behind an `infra` namespace entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfraContainer {
    /// The namespace key: compose service or `infra.containers` name.
    pub name: String,
    /// Container name or id the Docker API accepts.
    pub docker: String,
    /// Shared project infra rather than the lane's own container.
    pub shared: bool,
    /// The Compose project the container belongs to, as `docker compose -p`
    /// takes it, or `None` for a plain `infra.containers` container.
    pub compose_project: Option<String>,
    /// Whether it publishes a host port. Only such a container can hold a
    /// port a box lane needs here.
    pub publishes: bool,
    /// `ContainerSummary.state` as the provider last saw it; container events
    /// keep it current. `None` when the provider cannot tell.
    pub state: Option<String>,
}

impl InfraContainer {
    /// Whether it holds a host port of its lane's block: the lane's own
    /// container, publishing a port, in a state that binds it. A state
    /// nobody reported counts as down, since a plain container listed from
    /// its spec may never have run. `oom` counts as up, since running out of
    /// memory doesn't stop it.
    pub fn holds_port(&self) -> bool {
        !self.shared
            && self.publishes
            && matches!(
                self.state.as_deref(),
                Some(
                    "running"
                        | "starting"
                        | "healthy"
                        | "unhealthy"
                        | "restarting"
                        | "paused"
                        | "oom"
                )
            )
    }
}

/// What [`InfraProvider::container_logs`] asks the engine for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContainerLogOptions {
    /// The last N lines of stored output; `None` sends all of it.
    pub tail: Option<usize>,
    /// Keep the stream open for new output until the container stops.
    pub follow: bool,
    /// Only output from this Unix second on.
    pub since: Option<i64>,
    /// Prefix every line with its RFC 3339 nanosecond timestamp and a space, as
    /// `docker logs --timestamps` does.
    pub timestamps: bool,
}

/// Container output as the engine sent it. A line can span several chunks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerLogChunk {
    /// From stderr. A container with a TTY reports everything as stdout.
    pub stderr: bool,
    pub bytes: Bytes,
}

/// Docker's `State.StartedAt` text of one container run. Docker gives every
/// run its own, so equal values are the same run. They come from the engine's
/// clock, so they are compared for equality only, never ordered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedAt(String);

/// The zero time Docker reports for a container that never started.
#[derive(Debug, thiserror::Error)]
#[error("the container never started")]
pub struct NeverStarted;

impl std::str::FromStr for StartedAt {
    type Err = NeverStarted;

    /// Rejects an empty value and Docker's zero time.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() || text.starts_with("0001-01-01T00:00:00") {
            return Err(NeverStarted);
        }
        Ok(Self(text.to_owned()))
    }
}

impl std::fmt::Display for StartedAt {
    /// The text as Docker sent it, as setup records keep it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// One running container of a namespace key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerRun {
    /// The Docker container name.
    pub docker: String,
    pub started_at: StartedAt,
}

/// What the engine says now about one namespace key ([`InfraProvider::observe`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observation {
    /// Its running containers, at least one, sorted by Docker name.
    Running(Vec<ContainerRun>),
    /// None of its containers runs; `state` is the display word (`exited 1`,
    /// `missing`, `restarting`).
    NotRunning { state: String },
    /// The engine's endpoint refused the connection or does not exist, so no
    /// container runs.
    EngineStopped,
    /// The engine did not answer for this key: a timeout, a permission
    /// problem, an engine error.
    Unknown,
}

/// A container lifecycle change, as published on the bus by its snake-case name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InfraEventKind {
    /// `start` and `restart`.
    Started,
    HealthStarting,
    Healthy,
    Unhealthy,
    /// The main process exited; `stop` and `kill` also end in this.
    Died,
    Stopped,
    OutOfMemory,
    Removed,
}

/// A container lifecycle change for the event bus.
#[derive(Debug, Clone, Serialize)]
pub struct InfraEvent {
    pub project: String,
    pub lane: Option<u32>,
    /// The Docker container name.
    pub container: String,
    #[serde(rename = "state")]
    pub kind: InfraEventKind,
    /// The main process's exit code with `died`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
}

impl InfraEvent {
    /// The `ContainerSummary.state` this event leaves the container in.
    pub fn container_state(&self) -> String {
        match (self.kind, self.exit_code) {
            (InfraEventKind::Started, _) => "running".into(),
            (InfraEventKind::HealthStarting, _) => "starting".into(),
            (InfraEventKind::Healthy, _) => "healthy".into(),
            (InfraEventKind::Unhealthy, _) => "unhealthy".into(),
            (InfraEventKind::Died, Some(code)) => format!("exited {code}"),
            (InfraEventKind::Died | InfraEventKind::Stopped, _) => "exited".into(),
            (InfraEventKind::OutOfMemory, _) => "oom".into(),
            (InfraEventKind::Removed, _) => "removed".into(),
        }
    }
}

/// An item of [`InfraProvider::events`].
#[derive(Debug, Clone)]
pub enum InfraWatch {
    /// A container lifecycle change.
    Container(InfraEvent),
    /// Events may have been lost (the engine's stream ended or came back), so
    /// what lanes store must be checked again.
    Resync,
}

/// Containers: shared and per-lane Compose services plus plain Docker containers.
/// Implementations never stop containers implicitly; only the explicit calls do.
/// The one implicit action is [`InfraProvider::pause_lane`] while a lane is frozen,
/// and it never touches shared containers.
#[async_trait]
pub trait InfraProvider: Send + Sync {
    /// Host ports the lane's infra needs from the lane or project block.
    async fn port_needs(&self, spec: &InfraSpec) -> Result<Vec<InfraPortNeed>, InfraError>;
    /// Starts shared and per-lane infra and waits until healthy. Containers that
    /// already run healthy with their current config are left alone, so a call
    /// with everything up only reads state.
    async fn up(&self, spec: &InfraSpec) -> Result<InfraUp, InfraError>;
    /// The `infra` namespace, its containers with their state and the setup env,
    /// without starting anything. Reads the containers from Docker.
    async fn namespace(&self, spec: &InfraSpec) -> Result<InfraUp, InfraError>;
    /// What the engine says now about each of `keys` (namespace keys of
    /// `spec`): the runs of its running containers, or why none runs. Asks the
    /// engine only, never Compose, within a bound of its own. A key missing
    /// from the answer is [`Observation::Unknown`].
    async fn observe(&self, spec: &InfraSpec, keys: &[String]) -> BTreeMap<String, Observation>;
    /// Every name the lane's `infra` namespace can hold: the plain containers,
    /// the shared Compose services and the lane's own ones. Read from the files,
    /// never from the engine.
    async fn declared(&self, spec: &InfraSpec) -> Result<BTreeSet<String>, InfraError>;
    /// The env `infra.setup` entries get (`COMPOSE_PROJECT_NAME`,
    /// `COMPOSE_FILE` and the rest), as [`InfraUp::setup_env`] carries it.
    /// Read from the files, never from the engine, so no container needs to
    /// run. Empty when the provider cannot tell.
    async fn setup_env(&self, _spec: &InfraSpec) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
    /// Health and endpoints of a project's infra.
    async fn status(&self, spec: &InfraSpec) -> Result<Value, InfraError>;
    /// Stops the project's shared containers, keeping their data (`infra down`,
    /// and the clean of a project's last lane).
    async fn down(&self, spec: &SharedInfraSpec) -> Result<Value, InfraError>;
    /// What `spec` declares as shared: the shared plain containers
    /// (`spec.containers`) and, with Compose files, the services left after
    /// `exclude` and `per_lane`. Read from the files, never from the engine.
    /// [`InfraProvider::down`] stops more than this: every running plain
    /// container with the project's shared label, including ones the file no
    /// longer declares.
    async fn shared_names(&self, spec: &SharedInfraSpec) -> Result<BTreeSet<String>, InfraError>;
    /// Removes the lane's own containers and volumes (`lane clean`).
    async fn remove_lane(&self, project: &str, lane: u32) -> Result<Value, InfraError>;
    /// What [`InfraProvider::remove_lane`] would remove, removing nothing
    /// (`lane clean --dry-run`): `{compose_project, containers: [{name, kind}],
    /// volumes: [{name, bytes}]}`, with `kind` `container` or `compose` and
    /// `bytes` null when the engine does not say. Providers without containers
    /// answer `{}`.
    async fn lane_resources(&self, _project: &str, _lane: u32) -> Result<Value, InfraError> {
        Ok(Value::Object(serde_json::Map::new()))
    }
    /// Waits until each of `containers` that runs now is healthy, or running when
    /// it has no healthcheck, at most `timeout`; they are waited for together.
    /// Never starts, creates or recreates anything. A container that does not
    /// run when the call begins is skipped, and its Docker name returned. One
    /// that turns unhealthy, exits during the wait or is not healthy in time
    /// fails the call.
    async fn wait_healthy(
        &self,
        _spec: &InfraSpec,
        _containers: &[InfraContainer],
        _timeout: std::time::Duration,
    ) -> Result<Vec<String>, InfraError> {
        Ok(Vec::new())
    }
    /// Output of the container `docker` ([`InfraContainer::docker`]), plain or compose,
    /// for `ready: {log}` and `infra.logs`. Nothing is stored; the engine keeps the logs.
    async fn container_logs(
        &self,
        _docker: &str,
        _options: ContainerLogOptions,
    ) -> Result<BoxStream<'static, Result<ContainerLogChunk, InfraError>>, InfraError> {
        Err(InfraError::new(
            "not_supported_yet",
            "this infra provider cannot read container logs",
        ))
    }
    /// Lists labelled containers after a daemon restart. Never stops anything.
    async fn adopt(&self, projects: &[String]) -> Result<Value, InfraError>;
    /// Docker reachability and Compose version for `doctor`.
    async fn doctor(&self) -> Value;
    /// Container events and resyncs; `None` when the provider has no event source.
    fn events(&self) -> Option<broadcast::Receiver<InfraWatch>> {
        None
    }
    /// Each container `up` brings up for `spec`, as it is now. Polled about once a
    /// second while `up` runs, alongside it, for start progress, so it should only
    /// list containers; empty when the provider cannot tell.
    async fn progress(&self, _spec: &InfraSpec) -> Vec<devlanes_proto::PhaseContainer> {
        Vec::new()
    }
    /// Pauses the running containers that belong to this lane alone, while the lane
    /// is frozen. Shared containers are never paused. Returns how many were paused.
    async fn pause_lane(&self, _project: &str, _lane: u32) -> Result<usize, InfraError> {
        Ok(0)
    }
    /// Unpauses the lane's own paused containers. Also called for every lane found
    /// at daemon start, so containers a crashed daemon paused come back.
    async fn unpause_lane(&self, _project: &str, _lane: u32) -> Result<usize, InfraError> {
        Ok(0)
    }
}

/// Provider used when no Docker integration is registered: every call reports
/// `docker_unavailable` and lanes without infra are unaffected.
pub struct NoInfra;

#[async_trait]
impl InfraProvider for NoInfra {
    /// No ports without an engine.
    async fn port_needs(&self, _: &InfraSpec) -> Result<Vec<InfraPortNeed>, InfraError> {
        Ok(Vec::new())
    }
    /// Fails for projects that declare infra.
    async fn up(&self, spec: &InfraSpec) -> Result<InfraUp, InfraError> {
        if spec.is_empty() {
            return Ok(InfraUp::default());
        }
        Err(unavailable())
    }
    /// Empty namespace.
    async fn namespace(&self, _: &InfraSpec) -> Result<InfraUp, InfraError> {
        Ok(InfraUp::default())
    }
    /// No engine runs.
    async fn observe(&self, _: &InfraSpec, keys: &[String]) -> BTreeMap<String, Observation> {
        keys.iter()
            .map(|key| (key.clone(), Observation::EngineStopped))
            .collect()
    }
    /// The plain containers; Compose files need the provider that runs Compose.
    async fn declared(&self, spec: &InfraSpec) -> Result<BTreeSet<String>, InfraError> {
        if !spec.compose_files.is_empty() {
            return Err(unavailable());
        }
        Ok(spec.containers.iter().map(|c| c.name.clone()).collect())
    }
    /// Reports the missing engine.
    async fn status(&self, _: &InfraSpec) -> Result<Value, InfraError> {
        Err(unavailable())
    }
    /// Reports the missing engine.
    async fn down(&self, _: &SharedInfraSpec) -> Result<Value, InfraError> {
        Err(unavailable())
    }
    /// The plain containers; Compose files need the provider that runs Compose.
    async fn shared_names(&self, spec: &SharedInfraSpec) -> Result<BTreeSet<String>, InfraError> {
        if !spec.compose_files.is_empty() {
            return Err(unavailable());
        }
        Ok(spec.containers.iter().cloned().collect())
    }
    /// Nothing to remove without an engine.
    async fn remove_lane(&self, _: &str, _: u32) -> Result<Value, InfraError> {
        Ok(Value::Null)
    }
    /// No containers.
    async fn adopt(&self, _: &[String]) -> Result<Value, InfraError> {
        Ok(Value::Null)
    }
    /// Reports the missing engine.
    async fn doctor(&self) -> Value {
        serde_json::json!({"docker": {"reachable": false, "reason": "docker_unavailable"}})
    }
}

/// Error used by [`NoInfra`] and by adapters whose engine is unreachable.
pub fn unavailable() -> InfraError {
    InfraError::new("docker_unavailable", "no Docker engine is reachable")
}

/// What the proxy should show for a route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum RouteStatus {
    Ready,
    Idle,
    Starting,
    Failed {
        log_tail: String,
    },
    /// A mirrored route whose box connection is down and retrying.
    Reconnecting,
    /// A mirrored route whose box connection waits for a person to sign in
    /// again with `devlanes remote connect`.
    SignInNeeded,
    /// A mirrored route whose box serves only paired clients and took no
    /// token or code from this machine: a person pairs it again with a code
    /// from `devlanes daemon pair` on the box.
    PairingNeeded,
}

/// One hostname route, independent of the proxy crate's types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouteEntry {
    pub host: String,
    pub port: u16,
    pub fallback: bool,
    pub host_header_upstream: bool,
    pub status: RouteStatus,
    /// Command shown on idle and failed pages, e.g. `devlanes start --lane acme@2`.
    pub start_hint: String,
    pub project: String,
    pub lane: String,
    pub unit: String,
    /// Extra certificate names, normally the lane apex domain.
    pub certificate_names: Vec<String>,
    /// The route mirrors a lane on a remote box.
    pub remote: bool,
    /// For a box route, the port the box's proxy serves HTTPS on, which the URLs
    /// the box generated carry. A port opened with [`RouteSink::open_box_port`]
    /// serves the routes naming it.
    pub box_https_port: Option<u16>,
    /// The one loopback address to dial, for an `infra.external` entry that
    /// names it; otherwise the proxy tries `127.0.0.1`, then `::1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<std::net::IpAddr>,
    /// For a box route, what the proxy keeps its idle upstream connections
    /// by: the box that serves it and the remote assignment version
    /// (`alpha#3`). After a switch no request reuses a connection that leads
    /// to the box the lane left, and after a switch back none reuses one the
    /// first switch left draining.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_key: Option<String>,
}

/// Receives complete routing snapshots.
pub trait RouteSink: Send + Sync {
    /// Replaces every route at once.
    fn publish(&self, routes: Vec<RouteEntry>);
    /// Listener ports, fallbacks and TLS state for `doctor` and `hosts`.
    fn status(&self) -> Value {
        Value::Null
    }
    /// Port the HTTPS listener bound (443, its fallback or `proxy.https_port`),
    /// read from [`Self::status`]'s `https: {bound, port}`; public URLs carry it.
    /// The engine reads it once, when it is built.
    fn https_port(&self) -> Option<u16> {
        let status = self.status();
        let https = status.get("https")?;
        if https.get("bound").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        https
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|port| u16::try_from(port).ok())
    }
    /// Serves HTTPS on `127.0.0.1` and `::1` at `port` as well, with the local CA,
    /// for the routes whose `box_https_port` is `port` only; other hosts there
    /// are unknown. Used when a box's proxy port differs from [`Self::https_port`].
    fn open_box_port(&self, port: u16) -> std::io::Result<()> {
        let _ = port;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this proxy serves no extra ports",
        ))
    }
    /// Stops serving a port [`Self::open_box_port`] opened. The future resolves
    /// once its listeners are closed, so the port can be opened again right after.
    fn close_box_port(&self, port: u16) -> BoxFuture<'static, ()> {
        let _ = port;
        Box::pin(async {})
    }
}

/// Sink that drops routes, for tests and proxy-less setups.
pub struct NoRoutes;

impl RouteSink for NoRoutes {
    /// Discards the snapshot.
    fn publish(&self, _: Vec<RouteEntry>) {}
}

/// Finds which process holds a TCP port (diagnostics only).
#[async_trait]
pub trait PortInspector: Send + Sync {
    /// PID listening on `port`, if any can be identified.
    async fn holder(&self, port: u16) -> Option<u32>;

    /// Every PID listening on `port`. Windows lets a wildcard and a loopback
    /// listener of different processes share one port.
    async fn holders(&self, port: u16) -> Vec<u32> {
        self.holder(port).await.into_iter().collect()
    }
}

/// How long a lookup waits for the process holding a port. Every lookup only
/// names the process in an answer or a warning, some run while a request,
/// a lane's `op` or a box's mirror waits for them, and on macOS the lookup
/// runs `lsof`, which can hang.
const HOLDER_WAIT: Duration = Duration::from_secs(2);

/// The engine's [`PortInspector`]: the wrapped one's lookups, given up after
/// [`HOLDER_WAIT`]. Through the trait a lookup given up finds no holder;
/// diagnostics that must not say so use [`Self::holder_within`] and
/// [`Self::holders_within`].
pub(crate) struct BoundedPorts(pub(crate) Arc<dyn PortInspector>);

/// A lookup of a port's holder that [`HOLDER_WAIT`] cut short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HolderUnknown;

impl BoundedPorts {
    /// The holder of `port`, or [`HolderUnknown`] once [`HOLDER_WAIT`] passed.
    pub(crate) async fn holder_within(&self, port: u16) -> Result<Option<u32>, HolderUnknown> {
        within(port, self.0.holder(port)).await
    }

    /// The holders of `port`, or [`HolderUnknown`] once [`HOLDER_WAIT`] passed.
    pub(crate) async fn holders_within(&self, port: u16) -> Result<Vec<u32>, HolderUnknown> {
        within(port, self.0.holders(port)).await
    }
}

/// `lookup` of `port`'s holders, given up after [`HOLDER_WAIT`] with a warning.
async fn within<T>(
    port: u16,
    lookup: impl std::future::Future<Output = T>,
) -> Result<T, HolderUnknown> {
    tokio::time::timeout(HOLDER_WAIT, lookup)
        .await
        .map_err(|_| {
            tracing::warn!(
                port,
                wait_ms = HOLDER_WAIT.as_millis() as u64,
                "gave up looking for the process that holds a port"
            );
            HolderUnknown
        })
}

#[async_trait]
impl PortInspector for BoundedPorts {
    /// The holder, or `None` once [`HOLDER_WAIT`] passed.
    async fn holder(&self, port: u16) -> Option<u32> {
        self.holder_within(port).await.ok().flatten()
    }

    /// The holders, or none once [`HOLDER_WAIT`] passed.
    async fn holders(&self, port: u16) -> Vec<u32> {
        self.holders_within(port).await.unwrap_or_default()
    }
}

/// Inspector that never identifies a holder.
pub struct NoPortInspector;

#[async_trait]
impl PortInspector for NoPortInspector {
    /// Always unknown.
    async fn holder(&self, _: u16) -> Option<u32> {
        None
    }
}

/// Identity-checked process control for reconciliation after a daemon crash.
#[async_trait]
pub trait ProcessTable: Send + Sync {
    /// True when the PID still belongs to the recorded process (same start time).
    async fn alive(&self, identity: ProcessIdentity) -> bool;
    /// Terminates the recorded leader and its session members, escalating to
    /// SIGKILL after `grace`. Only processes whose identity matches are signalled,
    /// and the session is swept only while the leader itself still verifies.
    async fn terminate(&self, identity: ProcessIdentity, grace: Duration);
    /// Stops one orphaned unit: its recorded `leader` and the `members`
    /// recorded with it. The default terminates each of them through
    /// [`Self::terminate`] at once; Windows asks the unit as a whole first.
    async fn terminate_unit(
        &self,
        leader: ProcessIdentity,
        members: &[ProcessIdentity],
        grace: Duration,
    ) {
        futures_util::future::join_all(
            std::iter::once(leader)
                .chain(members.iter().copied())
                .map(|identity| self.terminate(identity, grace)),
        )
        .await;
    }
    /// Continues the recorded process and its session members if a crashed
    /// daemon left them frozen. Only verified identities are touched; a running
    /// process is unaffected.
    async fn resume(&self, _identity: ProcessIdentity) {}
    /// [`Self::resume`] for one orphaned unit: its recorded `leader` and the
    /// `members` recorded with it.
    async fn resume_unit(&self, leader: ProcessIdentity, members: &[ProcessIdentity]) {
        for identity in std::iter::once(leader).chain(members.iter().copied()) {
            self.resume(identity).await;
        }
    }
}

/// [`ProcessTable`] over `devlanes-sys`; blocking reads run off the executor.
pub struct SysProcesses;

#[async_trait]
impl ProcessTable for SysProcesses {
    /// Compares PID and start time.
    async fn alive(&self, identity: ProcessIdentity) -> bool {
        tokio::task::spawn_blocking(move || devlanes_sys::matches(&identity).unwrap_or(false))
            .await
            .unwrap_or(false)
    }

    /// Terminates the process with exit code 1 if it still verifies, checking
    /// its start time on the handle that terminates it. Asking a whole unit to
    /// stop first (one console event per unit) needs the console helper, so
    /// the composition root's table does that in `terminate_unit`.
    #[cfg(windows)]
    async fn terminate(&self, identity: ProcessIdentity, _grace: Duration) {
        let result =
            tokio::task::spawn_blocking(move || devlanes_sys::terminate_verified(&identity, 1))
                .await;
        match result {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, pid = identity.pid, "terminating an orphaned process failed");
            }
            Err(error) => {
                tracing::warn!(%error, pid = identity.pid, "terminating an orphaned process failed");
            }
        }
    }

    /// SIGTERM to the verified session, then SIGKILL to verified survivors.
    #[cfg(unix)]
    async fn terminate(&self, identity: ProcessIdentity, grace: Duration) {
        let signal_all = move |signal: devlanes_sys::Signal| {
            let mut alive = 0;
            for target in session_targets(identity) {
                if matches!(
                    devlanes_sys::signal_verified(&target, signal),
                    Ok(devlanes_sys::SignalOutcome::Sent)
                ) {
                    alive += 1;
                    // A process a crashed daemon left frozen acts on SIGTERM only
                    // once continued.
                    if signal != devlanes_sys::Signal::KILL {
                        let _ = devlanes_sys::signal_verified(&target, devlanes_sys::Signal::CONT);
                    }
                }
            }
            alive
        };
        let sent = tokio::task::spawn_blocking(move || signal_all(devlanes_sys::Signal::TERM))
            .await
            .unwrap_or(0);
        if sent == 0 {
            return;
        }
        let deadline = tokio::time::Instant::now() + grace;
        while tokio::time::Instant::now() < deadline {
            if !self.alive(identity).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = tokio::task::spawn_blocking(move || signal_all(devlanes_sys::Signal::KILL)).await;
    }

    /// SIGCONT to the verified session and the identity itself.
    #[cfg(unix)]
    async fn resume(&self, identity: ProcessIdentity) {
        self.resume_unit(identity, &[]).await;
    }

    /// SIGCONT to the leader's and each member's verified session, from one
    /// process snapshot; members first, so a job-control parent in the
    /// leader's group never sees its children still stopped.
    #[cfg(unix)]
    async fn resume_unit(&self, leader: ProcessIdentity, members: &[ProcessIdentity]) {
        let members = members.to_vec();
        let _ = tokio::task::spawn_blocking(move || {
            let snapshot = devlanes_sys::processes().unwrap_or_default();
            for identity in members.into_iter().chain(std::iter::once(leader)) {
                for target in session_targets_in(&snapshot, identity) {
                    let _ = devlanes_sys::signal_verified(&target, devlanes_sys::Signal::CONT);
                }
            }
        })
        .await;
    }

    /// Resumes the process if it still verifies; a process that is not
    /// suspended is left as it is.
    #[cfg(windows)]
    async fn resume(&self, identity: ProcessIdentity) {
        let result =
            tokio::task::spawn_blocking(move || devlanes_sys::resume_verified(&identity)).await;
        if let Ok(Err(error)) = result {
            tracing::debug!(%error, pid = identity.pid, "resuming a left-over process failed");
        }
    }
}

/// The recorded process followed by the other members of its session. The
/// session is listed only while the leader itself still verifies: a dead
/// leader's session ID may name someone else's session. Blocking.
#[cfg(unix)]
fn session_targets(identity: ProcessIdentity) -> Vec<ProcessIdentity> {
    session_targets_in(&devlanes_sys::processes().unwrap_or_default(), identity)
}

/// [`session_targets`] from a snapshot the caller already took. Blocking.
#[cfg(unix)]
fn session_targets_in(
    snapshot: &[devlanes_sys::ProcessInfo],
    identity: ProcessIdentity,
) -> Vec<ProcessIdentity> {
    let mut targets = vec![identity];
    targets.extend(
        devlanes_sys::session_members(snapshot, &identity)
            .into_iter()
            .filter(|p| p.pid != identity.pid)
            .map(|p| p.identity()),
    );
    targets
}

/// Validates a preset's opaque option block; `None` when the service has none.
pub type PresetParser = dyn Fn(Option<&Value>) -> Result<(), String> + Send + Sync;

/// A registered preset: its config key and option parser. The option schemas are
/// generated into the config crate's schema files at build time.
#[derive(Clone)]
pub struct PresetEntry {
    pub name: &'static str,
    pub parse: Arc<PresetParser>,
}

/// A unit about to start or already running, for cross-lane preflight checks.
#[derive(Clone)]
pub struct PlannedUnit {
    /// Display label, `project@lane:unit`.
    pub label: String,
    pub preset: Option<String>,
    /// Files the unit's contributors prepared (paths and contents, no secrets).
    pub files: Vec<devlanes_core::contrib::PreparedFile>,
}

/// Checks a project's starting units against its running ones before any spawn
/// (for example distinct per-lane app identifiers).
pub trait LaunchCheck: Send + Sync {
    /// Returns a message when `starting` conflicts with `running` or itself.
    fn check(&self, starting: &[PlannedUnit], running: &[PlannedUnit]) -> Result<(), String>;
}

/// Every injected integration. Constructed by the composition root.
#[derive(Clone)]
pub struct Integrations {
    pub runner: Arc<dyn UnitRunner>,
    pub contributors: Vec<Arc<dyn Contributor>>,
    pub script_runners: Vec<Arc<dyn ScriptRunner>>,
    pub infra: Arc<dyn InfraProvider>,
    pub routes: Arc<dyn RouteSink>,
    pub metrics: Vec<Arc<dyn devlanes_metrics::MetricsSource>>,
    pub ports: Arc<dyn PortInspector>,
    pub processes: Arc<dyn ProcessTable>,
    /// CA trust variables keyed by `devlanes_core::contrib::CA_CERT_ENV` and
    /// `CA_BUNDLE_ENV`; empty when no CA is available.
    pub ca_env: BTreeMap<String, String>,
    /// CA facts for `doctor` (`present`, `path`).
    pub ca_status: Value,
    /// DNS names the CA's name constraints permit (subtrees such as `localhost`);
    /// `None` when it has none (mkcert) or there is no CA. Routed hosts outside
    /// them get a warning, since browsers reject their certificates.
    pub ca_permitted: Option<Vec<String>>,
    /// Preset option parsers that `config check` uses.
    pub presets: Vec<PresetEntry>,
    pub launch_checks: Vec<Arc<dyn LaunchCheck>>,
    /// Transports to boxes for `connect`.
    pub remote: Arc<dyn RemoteConnector>,
    /// This machine's peer-to-peer endpoint. It dials boxes paired peer to
    /// peer. With `box_serving`, it also serves clients paired that way.
    /// `None` turns peer-to-peer pairing off both ways.
    pub peer: Option<Arc<dyn devlanes_transport::PeerEndpoint>>,
    /// What the box serves clients paired peer to peer with; needed with `peer`.
    pub box_serving: Option<Arc<dyn BoxServing>>,
    /// The `/etc/hosts` fallback; `None` leaves the hosts file alone.
    pub hosts: Option<Arc<crate::hosts::HostsFile>>,
    /// What Windows reports instead of the fallback, which it never needs:
    /// the startup probe of `*.localhost`. `doctor` shows it.
    #[cfg(windows)]
    pub native_hosts: Option<crate::hosts::NativeHosts>,
    /// The machine-wide start gate; `None` spawns every service at once.
    pub start_gate: Option<Arc<dyn devlanes_core::gate::StartGate>>,
    /// System pressure, for the upfront memory warning.
    pub pressure: Option<Arc<dyn devlanes_core::gate::PressureSource>>,
    /// System CPU and memory for `metrics.system`, read by the sampler. Its own
    /// instance: a source measures CPU since its previous reading, so sharing
    /// the gate's would split that interval between two readers.
    pub system_pressure: Option<Arc<dyn devlanes_core::gate::PressureSource>>,
    /// Checks the OS resolver file for the `resolver` hostname strategy.
    pub resolver_files: Option<Arc<dyn ResolverFiles>>,
    /// Git for Windows' `sh.exe`, found once at daemon start, which runs
    /// `ready.cmd` probes as it runs `run:` strings; `None` fails those
    /// probes with `shell_missing`. Unix runs them with `/bin/sh`.
    #[cfg(windows)]
    pub shell: Option<PathBuf>,
}

/// Reports whether the OS forwards the devlanes TLD to the embedded DNS server.
/// OS-specific file locations live in the implementation, not the engine.
pub trait ResolverFiles: Send + Sync {
    /// `{path, installed, matches}` for the file that routes `tld` to `server`.
    /// Called on a blocking thread.
    fn status(&self, tld: &str, server: std::net::SocketAddr) -> Value;
}

/// What ssh (or another transport) asks the user while connecting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePrompt {
    pub host: String,
    pub prompt: String,
    /// `secret`, `confirm` or `notify`, as the CLI renders them.
    pub kind: &'static str,
}

/// Relays connection prompts to the CLI attached to `connect`.
#[async_trait]
pub trait RemotePrompter: Send + Sync {
    /// The answer, or `None` when nobody is attached or the user cancelled.
    async fn ask(&self, prompt: RemotePrompt) -> Option<String>;
}

/// A transport to one box, from [`RemoteConnector::transport`].
pub struct RemoteTransport {
    /// Opens one pipe to the box per connect.
    pub transport: Arc<dyn devlanes_transport::Transport>,
    /// Transport name recorded in `remote_hosts` and shown by `remote ls`,
    /// such as `ssh` or `command`.
    pub kind: &'static str,
}

/// Builds transports to boxes; the composition root wires SSH and commands,
/// tests an in-memory pipe.
#[async_trait]
pub trait RemoteConnector: Send + Sync {
    /// A transport to `host`; prompts during authentication go to `prompts`.
    /// `connected_before` is set for a box an earlier daemon connected, which
    /// this daemon restores: its failures count as after a first connection,
    /// so rejected credentials wait for a sign-in instead of failing for good,
    /// and a box that no longer resolves is retried until `remote disconnect`.
    async fn transport(
        &self,
        host: &str,
        prompts: Arc<dyn RemotePrompter>,
        connected_before: bool,
    ) -> Result<RemoteTransport, devlanes_proto::RpcError>;

    /// Loopback addresses that mirrored ports bind; each port is bound on all of them.
    fn mirror_addresses(&self) -> Vec<std::net::IpAddr> {
        vec![
            std::net::Ipv4Addr::LOCALHOST.into(),
            std::net::Ipv6Addr::LOCALHOST.into(),
        ]
    }

    /// Reconnect delays.
    fn backoff(&self) -> devlanes_transport::Backoff {
        devlanes_transport::Backoff::default()
    }
}

/// The protocol services the daemon serves a client paired peer to peer with:
/// the tunnel's, answered by this daemon over its own socket. The
/// composition root wires it.
pub trait BoxServing: Send + Sync {
    /// Services for one session with `client`; the daemon replaces
    /// `pairing` with its own check of the client's key.
    fn services(
        &self,
        client: devlanes_proto::remote::RemoteClient,
    ) -> devlanes_transport::BoxServices;

    /// The handshake label, such as `devlanes 0.16.0 (linger off)`. May
    /// block, so the daemon asks for it on a blocking thread.
    fn label(&self) -> String;
}

/// Connector used when no transport is registered: `connect` is unsupported.
pub struct NoRemote;

#[async_trait]
impl RemoteConnector for NoRemote {
    /// Refuses with `not_supported_yet`.
    async fn transport(
        &self,
        _: &str,
        _: Arc<dyn RemotePrompter>,
        _: bool,
    ) -> Result<RemoteTransport, devlanes_proto::RpcError> {
        Err(devlanes_proto::RpcError::new(
            "not_supported_yet",
            serde_json::json!({"feature": "remote transport"}),
            1,
        ))
    }
}

impl Integrations {
    /// Integrations with only a runner; everything else is a no-op.
    pub fn with_runner(runner: Arc<dyn UnitRunner>) -> Self {
        Self {
            runner,
            contributors: Vec::new(),
            script_runners: Vec::new(),
            infra: Arc::new(NoInfra),
            routes: Arc::new(NoRoutes),
            metrics: Vec::new(),
            ports: Arc::new(NoPortInspector),
            processes: Arc::new(SysProcesses),
            ca_env: BTreeMap::new(),
            ca_status: Value::Null,
            ca_permitted: None,
            presets: Vec::new(),
            launch_checks: Vec::new(),
            remote: Arc::new(NoRemote),
            peer: None,
            box_serving: None,
            hosts: None,
            #[cfg(windows)]
            native_hosts: None,
            start_gate: None,
            pressure: None,
            system_pressure: None,
            resolver_files: None,
            #[cfg(windows)]
            shell: None,
        }
    }
}
