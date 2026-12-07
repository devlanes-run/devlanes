//! Daemon access behind a trait, so rendering and key handling are testable with a fake.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use bytes::Bytes;
use devlanes_client::{Client, Frame, Paths};
use devlanes_proto::{
    Actor, ActorKind, AttachParams, AttachResult, AttachView, Context, Control, Event, Hello,
    LaneSummary, LogLine, LogQuery, Method, Outcome, Page, ResizeParams, RpcError, RunParams,
    Selection, events, remote::LogsParams,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};

/// Input and resize queues are small: a human cannot type faster than the socket drains.
const INPUT_QUEUE: usize = 256;
/// Output is forwarded per frame; the pump waits when the UI falls behind.
const OUTPUT_QUEUE: usize = 1024;
const EVENT_QUEUE: usize = 1024;

/// Where [`DaemonApi::stop_daemon`] and [`DaemonApi::restart_daemon`] send
/// their steps as they happen. Unbounded, so a busy UI never holds up a stop.
pub type ProgressSender = mpsc::UnboundedSender<devlanes_client::restart::Progress>;

/// Failures the TUI shows in its status line or reacts to by reconnecting.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ApiError {
    /// The socket closed or could not be opened; the TUI retries.
    #[error("daemon unreachable: {0}")]
    Disconnected(String),
    /// The daemon answered with a structured failure.
    #[error("{}", .0.code)]
    Rpc(RpcError),
    /// The daemon answered with data this client does not understand.
    #[error("unexpected daemon data: {0}")]
    Decode(String),
    /// The daemon speaks another protocol than this TUI; `peer` is its hello.
    #[error("the daemon runs devlanes {} with protocol {}", .peer.version, .peer.protocol)]
    Incompatible { peer: Hello },
}

impl ApiError {
    /// True when the connection is gone or unusable and a reconnect is
    /// needed; an incompatible daemon is one the TUI cannot talk to.
    pub fn is_disconnect(&self) -> bool {
        matches!(self, Self::Disconnected(_) | Self::Incompatible { .. })
    }
}

impl From<devlanes_client::Error> for ApiError {
    /// Keeps structured daemon errors and incompatible daemons, and folds
    /// every other transport failure into a disconnect. A stalled start
    /// becomes the CLI's `daemon_start_stalled`, so it names the step and
    /// points at the daemon log.
    fn from(error: devlanes_client::Error) -> Self {
        match error {
            devlanes_client::Error::Rpc(rpc) => Self::Rpc(rpc),
            devlanes_client::Error::StartupStalled { step, log } => Self::Rpc(
                devlanes_client::startup_stalled_error(step.as_deref(), &log),
            ),
            devlanes_client::Error::Incompatible { peer } => Self::Incompatible { peer },
            other => Self::Disconnected(other.to_string()),
        }
    }
}

/// The setup steps this machine misses that only the client can see, by the
/// names `daemon.status` gives them in `setup.missing` (`ca`): the trust
/// stores belong to the user, not to the daemon. Also the steps setup cannot
/// run on this machine, which the prompt leaves out of the daemon's report.
/// Read-only and bounded in time by whoever provides it.
pub type SetupCheck = Arc<
    dyn Fn() -> futures_util::future::BoxFuture<'static, devlanes_client::setup::LocalSetup>
        + Send
        + Sync,
>;

/// What the monitor asks `metrics` for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetricsQuery {
    /// How far back histories reach.
    pub range_ms: u64,
    /// Buckets per history; 0 sends every raw sample (one a second).
    pub points: usize,
}

/// One bucket of a history with its spread: `[start_ms, cpu_min, cpu_avg,
/// cpu_max, mem_min, mem_avg, mem_max]` on the wire.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Window {
    pub start_ms: u64,
    pub cpu_min: f64,
    pub cpu_avg: f64,
    pub cpu_max: f64,
    pub mem_min: u64,
    pub mem_avg: u64,
    pub mem_max: u64,
}

/// One unit's or container's resource usage from `Method::Metrics`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UnitMetrics {
    /// The lane, or `<project> (shared)` for a project-wide container.
    pub lane: String,
    pub unit: String,
    /// `service`, `task`, `exec` or `container`; empty from older daemons.
    pub kind: String,
    pub role: Option<String>,
    /// The Docker container name, on container rows.
    pub container: Option<String>,
    pub shared: bool,
    /// Lanes that use a container.
    pub lanes: Vec<String>,
    pub cpu_percent: Option<f64>,
    pub memory_bytes: Option<u64>,
    /// Highest CPU and memory since the lane started.
    pub peak_cpu_percent: Option<f64>,
    pub peak_memory_bytes: Option<u64>,
    /// `(ts_ms, cpu_percent, memory_bytes)`, oldest first; with buckets, the
    /// highest CPU and the average memory of each.
    pub history: Vec<(u64, f64, u64)>,
    pub windows: Vec<Window>,
    /// Typical memory of recent runs, when the daemon sends one.
    pub baseline_memory_bytes: Option<u64>,
    /// The daemon's key of the row's series (`unit:1:2:web`), unique per
    /// row; `None` from older daemons.
    pub series: Option<String>,
    /// Not running now; the row is sent while its history is in range, with
    /// no `cpu_percent` or `memory_bytes`.
    pub ended: bool,
    /// The row's lane no longer exists, so `lane` may name a newer lane.
    pub removed: bool,
}

impl UnitMetrics {
    /// True for an infra container row.
    pub fn is_container(&self) -> bool {
        self.kind == "container"
    }

    /// The name graph caches keep the row's columns under: the daemon's
    /// series key, else `<lane>:<unit>` for older daemons that send none.
    pub fn series_key(&self) -> String {
        self.series
            .clone()
            .unwrap_or_else(|| format!("{}:{}", self.lane, self.unit))
    }
}

/// A lane's totals from its `Lane` series: its units and its own containers,
/// without shared ones.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaneMetrics {
    pub lane: String,
    pub cpu_percent: Option<f64>,
    pub memory_bytes: Option<u64>,
    pub peak_cpu_percent: Option<f64>,
    pub peak_memory_bytes: Option<u64>,
    pub history: Vec<(u64, f64, u64)>,
    pub windows: Vec<Window>,
    /// The daemon's key of the lane's series (`lane:1:2`); `None` from
    /// older daemons.
    pub series: Option<String>,
    /// No lane sample in the latest tick; `cpu_percent` and `memory_bytes`
    /// are `None`.
    pub ended: bool,
    /// The lane no longer exists, so `lane` may name a newer lane.
    pub removed: bool,
}

/// The whole machine, when the daemon reads it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SystemMetrics {
    pub cpus: Option<u32>,
    pub memory_total_bytes: Option<u64>,
    pub available_memory_bytes: Option<u64>,
    /// Every process on the machine, 0 to 100.
    pub cpu_percent: Option<f64>,
    /// `normal`, `warn` or `critical`.
    pub memory_pressure: Option<String>,
    pub cpu_stall_percent: Option<f64>,
    /// Each CPU now, 0 to 100; empty from daemons that do not send it.
    pub core_percents: Vec<f64>,
    /// `(ts_ms, cpu_percent, available_memory_bytes)`, oldest first.
    pub history: Vec<(u64, f64, u64)>,
    /// `(ts_ms, available_memory_bytes)`, oldest first, including seconds
    /// without a CPU reading, which `history` skips.
    pub available_history: Vec<(u64, u64)>,
    /// `(ts_ms, level)` with 0 normal, 1 warn and 2 critical, oldest first;
    /// empty from daemons that do not send it.
    pub pressure_history: Vec<(u64, f64)>,
}

/// The devlanes daemon's own process, kept out of every lane and total.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DaemonMetrics {
    /// The daemon's process id.
    pub pid: Option<u32>,
    /// When the daemon started (Unix ms), for its uptime.
    pub started_at_ms: Option<u64>,
    /// Its readings in a unit row's shape: lane `devlanes`, unit `daemon`,
    /// kind `daemon`.
    pub metrics: UnitMetrics,
}

/// Everything one `metrics` call returns.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metrics {
    /// The range the histories cover; `None` from daemons that ignore `range_ms`.
    pub range_ms: Option<u64>,
    pub units: Vec<UnitMetrics>,
    pub lanes: Vec<LaneMetrics>,
    pub system: Option<SystemMetrics>,
    /// `None` from daemons that do not sample themselves.
    pub daemon: Option<Box<DaemonMetrics>>,
}

/// A number field as `u64`; JSON numbers may arrive as floats.
fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_f64).map(|n| n as u64)
}

/// `[[ts, cpu, bytes], ...]`, skipping points that do not parse.
fn points(value: &Value) -> Vec<(u64, f64, u64)> {
    value
        .get("history")
        .and_then(Value::as_array)
        .map(|points| {
            points
                .iter()
                .filter_map(|point| {
                    let point = point.as_array()?;
                    Some((
                        point.first()?.as_f64()? as u64,
                        point.get(1)?.as_f64()?,
                        point.get(2)?.as_f64()? as u64,
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Element `index` of each `history` row as a number, with the row's
/// timestamp; rows where either is missing or not a number are skipped.
fn column(value: &Value, index: usize) -> Vec<(u64, f64)> {
    value
        .get("history")
        .and_then(Value::as_array)
        .map(|points| {
            points
                .iter()
                .filter_map(|point| {
                    let point = point.as_array()?;
                    Some((point.first()?.as_f64()? as u64, point.get(index)?.as_f64()?))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `windows` rows, skipping ones that do not parse.
fn windows(value: &Value) -> Vec<Window> {
    value
        .get("windows")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let row = row.as_array()?;
                    let at = |i: usize| row.get(i).and_then(Value::as_f64);
                    Some(Window {
                        start_ms: at(0)? as u64,
                        cpu_min: at(1)?,
                        cpu_avg: at(2)?,
                        cpu_max: at(3)?,
                        mem_min: at(4)? as u64,
                        mem_avg: at(5)? as u64,
                        mem_max: at(6)? as u64,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Metrics {
    /// Parses a `metrics` reply leniently: a daemon without metrics yet
    /// returns `{}` or `null`, which is empty, and older daemons send only
    /// `units` with `lane`, `unit`, `cpu_percent`, `memory_bytes`, `history`.
    pub fn parse(value: &Value) -> Self {
        let text = |row: &Value, key: &str| row.get(key).and_then(Value::as_str).map(str::to_owned);
        let flag = |row: &Value, key: &str| row.get(key).and_then(Value::as_bool) == Some(true);
        let units = value
            .get("units")
            .and_then(Value::as_array)
            .map(|units| {
                units
                    .iter()
                    .filter_map(|unit| {
                        Some(UnitMetrics {
                            lane: text(unit, "lane")?,
                            unit: text(unit, "unit")?,
                            kind: text(unit, "kind").unwrap_or_default(),
                            role: text(unit, "role"),
                            container: text(unit, "container"),
                            shared: unit.get("shared").and_then(Value::as_bool) == Some(true),
                            lanes: unit
                                .get("lanes")
                                .and_then(Value::as_array)
                                .map(|lanes| {
                                    lanes
                                        .iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_owned)
                                        .collect()
                                })
                                .unwrap_or_default(),
                            cpu_percent: unit.get("cpu_percent").and_then(Value::as_f64),
                            memory_bytes: number(unit, "memory_bytes"),
                            peak_cpu_percent: unit.get("peak_cpu_percent").and_then(Value::as_f64),
                            peak_memory_bytes: number(unit, "peak_memory_bytes"),
                            history: points(unit),
                            windows: windows(unit),
                            baseline_memory_bytes: number(unit, "baseline_memory_bytes"),
                            series: text(unit, "series"),
                            ended: flag(unit, "ended"),
                            removed: flag(unit, "removed"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let lanes = value
            .get("lanes")
            .and_then(Value::as_array)
            .map(|lanes| {
                lanes
                    .iter()
                    .filter_map(|lane| {
                        Some(LaneMetrics {
                            lane: text(lane, "lane")?,
                            cpu_percent: lane.get("cpu_percent").and_then(Value::as_f64),
                            memory_bytes: number(lane, "memory_bytes"),
                            peak_cpu_percent: lane.get("peak_cpu_percent").and_then(Value::as_f64),
                            peak_memory_bytes: number(lane, "peak_memory_bytes"),
                            history: points(lane),
                            windows: windows(lane),
                            series: text(lane, "series"),
                            ended: flag(lane, "ended"),
                            removed: flag(lane, "removed"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let system = value
            .get("system")
            .filter(|s| s.is_object())
            .map(|system| SystemMetrics {
                cpus: number(system, "cpus").and_then(|n| u32::try_from(n).ok()),
                memory_total_bytes: number(system, "memory_total_bytes"),
                available_memory_bytes: number(system, "available_memory_bytes"),
                cpu_percent: system.get("cpu_percent").and_then(Value::as_f64),
                memory_pressure: text(system, "memory_pressure"),
                cpu_stall_percent: system.get("cpu_stall_percent").and_then(Value::as_f64),
                core_percents: system
                    .get("core_percents")
                    .and_then(Value::as_array)
                    .map(|cores| cores.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default(),
                history: points(system),
                available_history: column(system, 2)
                    .into_iter()
                    .map(|(ts, bytes)| (ts, bytes as u64))
                    .collect(),
                pressure_history: column(system, 3),
            });
        let daemon = value.get("daemon").filter(|d| d.is_object()).map(|daemon| {
            Box::new(DaemonMetrics {
                pid: number(daemon, "pid").and_then(|n| u32::try_from(n).ok()),
                started_at_ms: number(daemon, "started_at_ms"),
                metrics: UnitMetrics {
                    lane: "devlanes".into(),
                    unit: "daemon".into(),
                    kind: "daemon".into(),
                    cpu_percent: daemon.get("cpu_percent").and_then(Value::as_f64),
                    memory_bytes: number(daemon, "memory_bytes"),
                    peak_cpu_percent: daemon.get("peak_cpu_percent").and_then(Value::as_f64),
                    peak_memory_bytes: number(daemon, "peak_memory_bytes"),
                    history: points(daemon),
                    windows: windows(daemon),
                    ..UnitMetrics::default()
                },
            })
        });
        Self {
            range_ms: number(value, "range_ms"),
            units,
            lanes,
            system,
            daemon,
        }
    }
}

/// Live subscription events. An `Err` item says why the subscription ended;
/// a closed channel without one means the connection closed cleanly.
pub struct EventStream {
    events: mpsc::Receiver<Result<Event, ApiError>>,
    /// What the daemon of this stream's connection advertised in its `Hello`.
    features: Vec<String>,
}

impl EventStream {
    /// Wraps a channel, with no features; fakes push events into the sending half.
    pub fn new(events: mpsc::Receiver<Result<Event, ApiError>>) -> Self {
        Self {
            events,
            features: Vec::new(),
        }
    }

    /// The stream of a connection whose daemon advertised `features`.
    #[must_use]
    pub fn with_features(mut self, features: Vec<String>) -> Self {
        self.features = features;
        self
    }

    /// The features the daemon of this stream's connection advertised.
    pub fn features(&self) -> &[String] {
        &self.features
    }

    /// Waits for the next event; `None` means the subscription is gone.
    pub async fn next(&mut self) -> Option<Result<Event, ApiError>> {
        self.events.recv().await
    }
}

/// Requests sent from the UI to an attached terminal stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachInput {
    Bytes(Bytes),
    Resize {
        columns: u16,
        rows: u16,
    },
    /// Makes the stream the unit's interactive viewer, or an observer again.
    Role(bool),
}

/// What an attached stream delivers: terminal output, or a failure of input,
/// resize or the stream itself. The channel closes when the stream ends.
#[derive(Debug, Clone)]
pub enum AttachEvent {
    Output(Bytes),
    /// A redraw of a stream opened with `history`.
    View(Box<AttachView>),
    /// The stream failed; it closes next.
    Error(ApiError),
    /// The daemon refused a resize; the stream goes on (a pipe unit has no terminal).
    ResizeRefused(ApiError),
    /// The daemon refused a role change, as one too old for `attach.role`
    /// does; the stream goes on in its old role.
    RoleRefused(ApiError),
}

/// An open terminal stream. Dropping it detaches; the unit keeps running.
pub struct AttachSession {
    pub result: AttachResult,
    output: mpsc::Receiver<AttachEvent>,
    input: mpsc::Sender<AttachInput>,
}

impl AttachSession {
    /// Builds a session from channels; the real client and fakes both use this.
    pub fn new(
        result: AttachResult,
        output: mpsc::Receiver<AttachEvent>,
        input: mpsc::Sender<AttachInput>,
    ) -> Self {
        Self {
            result,
            output,
            input,
        }
    }

    /// Splits the session so output can be pumped while input stays with the executor.
    pub fn split(
        self,
    ) -> (
        AttachResult,
        mpsc::Receiver<AttachEvent>,
        mpsc::Sender<AttachInput>,
    ) {
        (self.result, self.output, self.input)
    }
}

/// What an attached `connect` delivers: its events (link states, warnings
/// and prompts), then how it ended.
#[derive(Debug)]
pub enum ConnectEvent {
    /// A `remote.state`, `remote.warning` or `remote.prompt` event.
    Event(Event),
    /// The daemon's answer: the box's status, or why the link stopped or
    /// waits for a person. Nothing follows it.
    Done(Result<Value, ApiError>),
}

/// A `connect` the TUI stays attached to, so the daemon asks it the link's
/// prompts. Dropping it detaches; the connection stays in the daemon.
pub struct ConnectSession {
    pub events: mpsc::Receiver<ConnectEvent>,
    /// `(stream_id, answer)` for a `remote.prompt`, sent as a binary frame
    /// on the same connection; an empty answer cancels the prompt.
    pub answers: mpsc::Sender<(u64, Bytes)>,
}

/// The lanes of the TUI's scope and its own lane, from the scoped `status`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Home {
    /// References of the lanes the scope covers.
    pub lanes: Vec<String>,
    /// The directory's own lane as the daemon resolves it (`status`'s `here`);
    /// `None` when it has none or the daemon is too old to say.
    pub here: Option<String>,
}

/// Everything the TUI asks of the daemon. Context.actor is always human here.
#[async_trait]
pub trait DaemonApi: Send + Sync {
    /// Lanes and units; the daemon picks the scope from the context (no lane or project).
    async fn status(&self) -> Result<Vec<LaneSummary>, ApiError>;
    /// What the daemon resolved for the TUI's directory and the CLI's `-p`,
    /// `--file` or `--lane`, known after the first [`DaemonApi::status`]; empty
    /// when it could not tell.
    fn home_scope(&self) -> Home {
        Home::default()
    }
    /// Opens the event subscription.
    async fn subscribe(&self) -> Result<EventStream, ApiError>;
    /// Opens a terminal stream on `params.unit`.
    async fn attach(&self, lane: String, params: AttachParams) -> Result<AttachSession, ApiError>;
    /// `Start`, `Stop`, `Restart` or `Reload` for a lane or some of its units.
    async fn control(
        &self,
        method: Method,
        lane: String,
        selection: Selection,
    ) -> Result<Value, ApiError>;
    /// Runs a task in a lane; `yes` answers the task's `confirm` after the user did.
    async fn run_task(&self, lane: String, params: RunParams, yes: bool)
    -> Result<Value, ApiError>;
    /// Reads persisted log lines for deep scrollback.
    async fn logs(&self, lane: String, query: LogQuery) -> Result<Page<LogLine>, ApiError>;
    /// Resource samples over `query`'s range; empty when the daemon has none.
    async fn metrics(&self, query: MetricsQuery) -> Result<Metrics, ApiError>;
    /// `daemon.status`: version, pid, uptime, socket, managed processes.
    async fn daemon_status(&self) -> Result<Value, ApiError>;
    /// `doctor`: the daemon's raw facts; the TUI words them as checks.
    async fn doctor(&self) -> Result<Value, ApiError>;
    /// `lane.clean` for one lane. Sends `yes`, so call it only after the user confirmed.
    async fn clean_lane(&self, lane: String) -> Result<Value, ApiError>;
    /// `lane.gc`. Sends `yes`, so call it only after the user confirmed.
    async fn lane_gc(&self) -> Result<Value, ApiError>;
    /// Stops the daemon and everything it manages and waits until it exited,
    /// sending each step to `progress`. Sends `yes`; confirm first.
    async fn stop_daemon(&self, progress: ProgressSender) -> Result<Value, ApiError>;
    /// Restarts the daemon, sending each step to `progress`; returns the new
    /// daemon's status once it answers, with the lanes it starts again as
    /// `resuming`. Sends `yes`; confirm first.
    async fn restart_daemon(&self, progress: ProgressSender) -> Result<Value, ApiError>;
    /// Starts the daemon when none is running; returns its status.
    async fn start_daemon(&self) -> Result<Value, ApiError>;
    /// `profile.list` for a lane: the profiles its config defines.
    async fn profile_list(&self, lane: String) -> Result<ProfileList, ApiError>;
    /// `task.list` for a lane: every task its config defines, run or not.
    async fn task_list(&self, _lane: String) -> Result<Vec<TaskInfo>, ApiError> {
        Ok(Vec::new())
    }
    /// `host.list`: the boxes this machine connects to, with their lanes and
    /// what is mirrored ([`crate::boxes::parse`] reads it).
    async fn host_list(&self) -> Result<Value, ApiError> {
        Ok(json!({"items": []}))
    }
    /// `connect` for `host` with `once`, attached: the daemon relays the
    /// link's prompts to this connection until it is dropped. A link this
    /// request opens makes one attempt and ends `failed` if it fails.
    async fn connect(&self, _host: String) -> Result<ConnectSession, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "connect"}),
            2,
        )))
    }
    /// `connect` with `{p2p_code, name, once}`, attached: pairs with the box
    /// the pairing code names, under `name` or its own name, then follows
    /// its link as [`DaemonApi::connect`] does. The first `remote.state`
    /// event names the box in `host` and `paired`.
    async fn pair_p2p(
        &self,
        _p2p_code: crate::connect::P2pCodeText,
        _name: Option<String>,
    ) -> Result<ConnectSession, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "connect"}),
            2,
        )))
    }
    /// `disconnect` for `host`: unmirrors it and forgets to connect it again.
    /// A throwaway box is forgotten with the folders synced from it, and the
    /// answer has `forgotten`, `removed_synced` and `kept_synced: [{host,
    /// reason}]`, each only when it has an entry. Call it only after the
    /// user confirmed.
    async fn disconnect(&self, _host: String) -> Result<Value, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "disconnect"}),
            2,
        )))
    }
    /// `disconnect` with `forget` for `host`, a box paired peer to peer: also
    /// deletes the pairing, so connecting it again needs a new pairing code.
    /// Answers `{disconnected, forgotten}`; other boxes fail with
    /// `box_not_p2p`. Call it only after the user confirmed.
    async fn forget(&self, _host: String) -> Result<Value, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "disconnect"}),
            2,
        )))
    }
    /// `remote.use`: makes box `host`'s lane `lane` (`acme@0`) the one this
    /// machine mirrors, or this machine's own lane when `host` is `None`.
    /// Answers `{lane, host, previous, mirrored, pending, waits_for}` once the
    /// mirrors applied it. `pending` is true for a box that is not connected,
    /// which gets the choice when it connects (`waits_for: connect`), and for
    /// a connected box whose lane is not mirrored here yet (`mirror`).
    async fn use_lane(&self, _lane: String, _host: Option<String>) -> Result<Value, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "remote.use"}),
            2,
        )))
    }
    /// `remote.pair` with `p2p_code`: a one-time pairing code for another
    /// machine, answered as `{p2p_code, expires_at_ms, valid_ms}`. Asking
    /// for one starts this machine's peer-to-peer networking, so only a
    /// person's request calls it.
    async fn pair(&self) -> Result<Value, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "remote.pair"}),
            2,
        )))
    }
    /// `remote.pair` without params: a one-time short pairing code, for a
    /// machine that reaches this one over SSH or through a command,
    /// answered as `{code, expires_at_ms, valid_ms}`. Fails with
    /// `pairing_paused` after wrong short codes.
    async fn mint_short_code(&self) -> Result<Value, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "remote.pair"}),
            2,
        )))
    }
    /// `remote.clients`: the clients paired with this machine as a box and
    /// the ones connected now ([`crate::clients::parse`] reads it), with
    /// `require_pairing` and `allow_connections` from the user config added,
    /// and `remote_invalid` when invalid remote settings turned them off.
    async fn remote_clients(&self) -> Result<Value, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "remote.clients"}),
            2,
        )))
    }
    /// `remote.revoke` for the client with id `client`: deletes its pairings
    /// and ends its connections. Call it only after the user confirmed.
    async fn revoke_client(&self, _client: String) -> Result<Value, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "remote.revoke"}),
            2,
        )))
    }
    /// `update.check`: has the daemon look for a newer release unless it
    /// checked within the hour (always with `force`). Replies with the release
    /// as `daemon.status` reports it in `update`, or `null`.
    async fn update_check(&self, _force: bool) -> Result<Value, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "update.check"}),
            2,
        )))
    }
    /// `infra.logs` with `follow` for one infra container of `lane`: its last
    /// `tail` lines, then new ones, as `log` events until the stream is dropped.
    async fn follow_container(
        &self,
        _lane: String,
        _container: String,
        _tail: usize,
    ) -> Result<EventStream, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "infra.logs"}),
            2,
        )))
    }
    /// `remote.logs` without `follow`: a page of a box unit's log, the
    /// lines before `params.cursor` when it is set.
    async fn box_logs(&self, _params: LogsParams) -> Result<Page<LogLine>, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "remote.logs"}),
            2,
        )))
    }
    /// `remote.logs` with `follow`: a box unit's last lines, then new ones,
    /// as `log` and `remote.logs.state` events until the stream is dropped.
    async fn follow_box_logs(&self, _params: LogsParams) -> Result<EventStream, ApiError> {
        Err(ApiError::Rpc(RpcError::new(
            "unknown_method",
            json!({"method": "remote.logs"}),
            2,
        )))
    }
    /// The setup steps missing on this machine that the daemon cannot see
    /// (see [`SetupCheck`]); `daemon.status` reports the others.
    async fn setup_missing(&self) -> devlanes_client::setup::LocalSetup {
        devlanes_client::setup::LocalSetup::default()
    }
    /// The daemon's own log file, read directly because the TUI runs on the
    /// same machine. `None` when there is no local file.
    fn daemon_log(&self) -> Option<PathBuf> {
        None
    }
    /// `DEVLANES_HOME` of the daemon this TUI talks to, where config.yaml and
    /// the dismissed notices live.
    fn home(&self) -> Option<PathBuf> {
        None
    }
    /// How this devlanes was installed and the notices to hold back: the
    /// dismissed dialogs (the welcome) and the notices shown in the last
    /// day. Reads the binary's path and the home's notice log; called on a
    /// blocking thread.
    fn notices(&self) -> (devlanes_update::InstallMethod, Vec<String>) {
        let method = devlanes_update::InstallMethod::current();
        let held = self
            .home()
            .map(|home| {
                let log = devlanes_update::NoticeLog::load(&home);
                let now = devlanes_update::now_ms();
                let recent = log
                    .shown
                    .keys()
                    .filter(|key| !log.due(key, now))
                    .cloned()
                    .collect::<Vec<_>>();
                log.dismissed.into_iter().chain(recent).collect()
            })
            .unwrap_or_default();
        (method, held)
    }
    /// The version the install's entry runs now
    /// ([`devlanes_update::installed_version`]), which a reload would open;
    /// `None` when it is unknown. Called on a blocking thread.
    fn installed_version(&self) -> Option<String> {
        None
    }
}

/// Forwards the events of request `id` on `client` until its terminal
/// response; an error response or a lost connection is the last item.
fn pump_events(mut client: Client, id: u64) -> EventStream {
    let (sender, receiver) = mpsc::channel(EVENT_QUEUE);
    tokio::spawn(async move {
        let ending = loop {
            // A replaced stream is dropped; stop at once instead of holding the
            // connection until the next event fails to send.
            let frame = tokio::select! {
                frame = client.next_frame() => frame,
                () = sender.closed() => return,
            };
            match frame {
                Ok(Frame::Control(Control::Event(event))) => {
                    if sender.send(Ok(event)).await.is_err() {
                        // The TUI dropped the stream; nobody is listening.
                        return;
                    }
                }
                // A terminal response ends the stream; an error says why.
                Ok(Frame::Control(Control::Response(response))) if response.id == id => {
                    match response.result {
                        Outcome::Ok { .. } => return,
                        Outcome::Error { error } => break ApiError::Rpc(error),
                    }
                }
                Ok(_) => {}
                Err(error) => break ApiError::from(error),
            }
        };
        if sender.send(Err(ending)).await.is_err() {
            // The TUI dropped the stream first; there is nobody left to tell.
        }
    });
    EventStream::new(receiver)
}

/// One profile from `profile.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ProfileInfo {
    pub name: String,
    /// Unit selectors the profile starts (names, globs, `+tag`).
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    /// The profile sets `infra: false`.
    #[serde(default)]
    pub skips_infra: bool,
    #[serde(default)]
    pub is_default: bool,
}

/// One task from `task.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct TaskInfo {
    pub name: String,
    /// The lifecycle hook that runs it (`lane.start`, `lane.create`, ...).
    #[serde(default)]
    pub when: Option<String>,
    #[serde(default)]
    pub steps: Option<Vec<String>>,
    /// The config asks before it runs.
    #[serde(default)]
    pub confirm: bool,
    #[serde(default)]
    pub interactive: bool,
    /// The newest run the daemon stored, across daemon restarts; `None`
    /// when the task never ran in this lane.
    #[serde(default)]
    pub last_run: Option<LastRun>,
}

/// A task's newest run from `task.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct LastRun {
    /// `running`, `exited`, `failed` or `stopped` (`done` and `interrupted`
    /// from older daemons).
    pub state: String,
    #[serde(default)]
    pub started_at_ms: Option<u64>,
    #[serde(default)]
    pub finished_at_ms: Option<u64>,
    #[serde(default)]
    pub exit_code: Option<i32>,
}

impl TaskInfo {
    /// Runs as part of every start or the first one.
    pub fn runs_at_start(&self) -> bool {
        matches!(self.when.as_deref(), Some("lane.start" | "lane.create"))
    }
}

/// `task.list`: `{items: [TaskInfo]}`.
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct TaskListResult {
    #[serde(default)]
    items: Vec<TaskInfo>,
}

/// `profile.list`: `{lane, items: [ProfileInfo]}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ProfileList {
    #[serde(default)]
    pub lane: String,
    #[serde(default)]
    pub items: Vec<ProfileInfo>,
}

/// What one frame on an attach connection means for the stream.
#[derive(Debug, PartialEq)]
pub enum StreamFrame {
    Output(Bytes),
    /// An [`events::ATTACH_VIEW`] for the stream.
    View(Box<AttachView>),
    /// The daemon's empty binary frame: the unit exited and the stream is closed.
    End,
    Failed(ApiError),
    /// Frames for other streams or control traffic the pump ignores.
    Other,
}

/// Classifies a frame read on an attach connection.
pub fn attach_frame(frame: devlanes_client::Result<Frame>, stream_id: u64) -> StreamFrame {
    match frame {
        Ok(Frame::Bytes {
            stream_id: id,
            data,
        }) if id == stream_id => {
            if data.is_empty() {
                StreamFrame::End
            } else {
                StreamFrame::Output(data)
            }
        }
        Ok(Frame::Control(Control::Response(response))) => match response.result {
            Outcome::Error { error } => StreamFrame::Failed(ApiError::Rpc(error)),
            Outcome::Ok { .. } => StreamFrame::Other,
        },
        Ok(Frame::Control(Control::Event(event))) if event.event == events::ATTACH_VIEW => {
            match serde_json::from_value::<AttachView>(event.data) {
                Ok(view) if view.stream_id == stream_id => StreamFrame::View(Box::new(view)),
                Ok(_) => StreamFrame::Other,
                Err(error) => StreamFrame::Failed(ApiError::Decode(error.to_string())),
            }
        }
        Ok(_) => StreamFrame::Other,
        Err(error) => StreamFrame::Failed(ApiError::from(error)),
    }
}

/// Codes an older daemon answers for a method it does not know.
pub fn is_unsupported(error: &ApiError) -> bool {
    matches!(
        error,
        ApiError::Rpc(rpc) if matches!(
            rpc.code.as_str(),
            "not_supported" | "not_supported_yet" | "unsupported" | "unsupported_method" | "unknown_method"
        )
    )
}

/// The environment lanes started from the TUI get: `vars` with names spelled
/// as given, as the CLI sends them, without what a relaunch or
/// `devlanes update` passed to this TUI alone.
fn lane_env(vars: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, String> {
    let own = [crate::REOPEN_ENV, crate::UPDATE_STEPS_ENV]
        .map(|name| devlanes_core::env::fold_name(name.to_owned()));
    vars.into_iter()
        .filter(|(name, _)| !own.contains(&devlanes_core::env::fold_name(name.clone())))
        .collect()
}

/// The real implementation over `devlanes-client`.
///
/// Short requests share one connection. Subscriptions, attaches and long
/// actions (`start` may wait for infra) each use their own connection, so a
/// slow action never blocks status refreshes or typing.
pub struct ClientApi {
    paths: Paths,
    cwd: PathBuf,
    env: BTreeMap<String, String>,
    shared: Mutex<Option<Client>>,
    /// Whether the cwd's project was looked up, which registers it with the daemon.
    cwd_seen: AtomicBool,
    setup_check: Option<SetupCheck>,
    /// The CLI's `-p`, `--file`, `--lane` and `DEVLANES_LANE_PROJECT`, sent with
    /// the first scoped `status` only.
    scope: Context,
    /// What the scoped `status` answered, for [`DaemonApi::home_scope`].
    home: std::sync::Mutex<Home>,
}

impl ClientApi {
    /// Connects once, spawning the daemon if needed, so startup errors surface
    /// before the terminal switches to the alternate screen. `setup_check`
    /// answers [`DaemonApi::setup_missing`]; `scope` is the CLI's context, whose
    /// cwd replaces the process's.
    pub async fn connect(
        paths: Paths,
        setup_check: Option<SetupCheck>,
        scope: Option<Context>,
    ) -> Result<Arc<Self>, devlanes_client::Error> {
        let client = Client::connect_or_spawn(&paths).await?;
        let scope = scope.unwrap_or_default();
        let cwd = if scope.cwd.as_os_str().is_empty() {
            std::env::current_dir().unwrap_or_default()
        } else {
            scope.cwd.clone()
        };
        Ok(Arc::new(Self {
            paths,
            cwd,
            // Captured once: start/run from the TUI use this shell's env as the lane
            // base env.
            env: lane_env(std::env::vars()),
            shared: Mutex::new(Some(client)),
            cwd_seen: AtomicBool::new(false),
            setup_check,
            scope,
            home: std::sync::Mutex::new(Home::default()),
        }))
    }

    /// Builds a request context; only start and run carry the environment.
    fn context(&self, lane: Option<String>, with_env: bool) -> Context {
        Context {
            cwd: self.cwd.clone(),
            env: with_env.then(|| self.env.clone()),
            actor: Actor {
                kind: ActorKind::Human,
                agent_id: None,
                session_id: None,
            },
            lane,
            ..Context::default()
        }
    }

    /// Reconnects without spawning: a daemon stopped on purpose stays stopped.
    async fn fresh(&self) -> Result<Client, ApiError> {
        Ok(Client::connect(&self.paths).await?)
    }

    /// `connect` with `params` on its own connection, pumping its events;
    /// prompt answers go back on that connection, whose stream ids they name.
    async fn attach_connect(&self, params: Value) -> Result<ConnectSession, ApiError> {
        let mut client = self.fresh().await?;
        let id = client
            .begin_request(Method::Connect, params, self.context(None, false))
            .await?;
        let (events_tx, events) = mpsc::channel(EVENT_QUEUE);
        let (answers, mut answers_rx) = mpsc::channel::<(u64, Bytes)>(INPUT_QUEUE);
        tokio::spawn(async move {
            let done = loop {
                // Both receives are cancel-safe, so losing the race drops nothing.
                tokio::select! {
                    answer = answers_rx.recv() => match answer {
                        Some((stream_id, data)) => {
                            if let Err(error) = client.send_bytes(stream_id, data).await {
                                break Err(ApiError::from(error));
                            }
                        }
                        // The TUI detached; dropping the connection is the detach.
                        None => return,
                    },
                    frame = client.next_frame() => match frame {
                        Ok(Frame::Control(Control::Event(event))) => {
                            if events_tx.send(ConnectEvent::Event(event)).await.is_err() {
                                return;
                            }
                        }
                        Ok(Frame::Control(Control::Response(response))) if response.id == id => {
                            break match response.result {
                                Outcome::Ok { data } => Ok(data),
                                Outcome::Error { error } => Err(ApiError::Rpc(error)),
                            };
                        }
                        Ok(_) => {}
                        Err(error) => break Err(ApiError::from(error)),
                    },
                }
            };
            if events_tx.send(ConnectEvent::Done(done)).await.is_err() {
                // The TUI detached first; there is nobody left to tell.
            }
        });
        Ok(ConnectSession { events, answers })
    }

    /// Sends a request on the shared connection, dropping it after transport errors.
    async fn shared_request(
        &self,
        method: Method,
        params: Value,
        context: Context,
    ) -> Result<Value, ApiError> {
        let mut guard = self.shared.lock().await;
        let reused = guard.is_some();
        if !reused {
            *guard = Some(self.fresh().await?);
        }
        let Some(client) = guard.as_mut() else {
            return Err(ApiError::Disconnected("no connection".into()));
        };
        let error = match client
            .request(method, params.clone(), context.clone())
            .await
        {
            Ok(value) => return Ok(value),
            Err(error) => ApiError::from(error),
        };
        if !error.is_disconnect() {
            return Err(error);
        }
        *guard = None;
        // A connection kept from before the daemon restarted is dead even
        // though a new daemon answers; one fresh try tells a lost daemon from that.
        if !reused {
            return Err(error);
        }
        let mut client = self.fresh().await?;
        let value = client.request(method, params, context).await?;
        *guard = Some(client);
        Ok(value)
    }

    /// Sends one request on its own connection.
    async fn oneshot(
        &self,
        method: Method,
        params: Value,
        context: Context,
    ) -> Result<Value, ApiError> {
        let mut client = self.fresh().await?;
        Ok(client.request(method, params, context).await?)
    }
}

/// Serializes params; proto types always serialize, so a failure is a decode error.
fn to_value<T: serde::Serialize>(value: &T) -> Result<Value, ApiError> {
    serde_json::to_value(value).map_err(|error| ApiError::Decode(error.to_string()))
}

/// Deserializes a response body into a proto type.
fn from_value<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ApiError> {
    serde_json::from_value(value).map_err(|error| ApiError::Decode(error.to_string()))
}

#[async_trait]
impl DaemonApi for ClientApi {
    /// Calls `status`.
    async fn status(&self) -> Result<Vec<LaneSummary>, ApiError> {
        // `all` never registers a project, so a repository with a devlanes.yaml
        // that no command ran in yet would be missing. A cwd-scoped status first
        // registers it, as a plain `devlanes status` there does. Its errors (no
        // or an invalid devlanes.yaml) leave the TUI as it was; only a lost
        // connection asks again.
        // Its lanes are the ones the daemon resolves for this directory and the
        // CLI's `-p`, `--file` or `--lane`, which pick the lane the TUI opens on.
        if !self.cwd_seen.load(Ordering::Relaxed) {
            let context = Context {
                project: self.scope.project.clone(),
                lane_project: self.scope.lane_project.clone(),
                file: self.scope.file.clone(),
                lane: self.scope.lane.clone(),
                ..self.context(None, false)
            };
            let scoped = self
                .shared_request(Method::Status, json!({}), context)
                .await;
            match scoped {
                Err(error) if error.is_disconnect() => return Err(error),
                Ok(value) => {
                    // An older daemon sends no `here`; the TUI then opens on a home lane.
                    let here = value["here"].as_str().map(str::to_owned);
                    if let Ok(page) = from_value::<Page<LaneSummary>>(value) {
                        let lanes = page.items.into_iter().map(|lane| lane.reference).collect();
                        *self.home.lock().unwrap_or_else(|e| e.into_inner()) = Home { lanes, here };
                    }
                    self.cwd_seen.store(true, Ordering::Relaxed);
                }
                Err(_) => self.cwd_seen.store(true, Ordering::Relaxed),
            }
        }
        let value = self
            // The TUI shows every project, not just the cwd's (cli-design 5).
            .shared_request(
                Method::Status,
                json!({"all": true}),
                self.context(None, false),
            )
            .await?;
        let page: Page<LaneSummary> = from_value(value)?;
        Ok(page.items)
    }

    fn home_scope(&self) -> Home {
        self.home.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Calls `subscribe` on a dedicated connection and pumps its events.
    async fn subscribe(&self) -> Result<EventStream, ApiError> {
        let mut client = self.fresh().await?;
        let id = client
            .begin_request(Method::Subscribe, json!({}), self.context(None, false))
            .await?;
        let features = client.peer.features.clone();
        Ok(pump_events(client, id).with_features(features))
    }

    /// Calls `infra.logs` with `follow` on a dedicated connection; dropping the
    /// stream closes it, which ends the daemon's `docker logs`.
    async fn follow_container(
        &self,
        lane: String,
        container: String,
        tail: usize,
    ) -> Result<EventStream, ApiError> {
        let mut client = self.fresh().await?;
        let params = json!({"container": container, "tail": tail, "follow": true, "styled": true});
        let id = client
            .begin_request(Method::InfraLogs, params, self.context(Some(lane), false))
            .await?;
        Ok(pump_events(client, id))
    }

    /// Calls `remote.logs` on the shared connection.
    async fn box_logs(&self, params: LogsParams) -> Result<Page<LogLine>, ApiError> {
        let value = self
            .shared_request(
                Method::RemoteLogs,
                to_value(&params)?,
                self.context(None, false),
            )
            .await?;
        from_value(value)
    }

    /// Calls `remote.logs` with `follow` on a dedicated connection; dropping
    /// the stream closes it, which the daemon takes as the follower leaving.
    async fn follow_box_logs(&self, params: LogsParams) -> Result<EventStream, ApiError> {
        let mut client = self.fresh().await?;
        let id = client
            .begin_request(
                Method::RemoteLogs,
                to_value(&params)?,
                self.context(None, false),
            )
            .await?;
        Ok(pump_events(client, id))
    }

    /// Calls `attach` on a dedicated connection; resize goes on the same
    /// connection because stream ids are scoped to it.
    async fn attach(&self, lane: String, params: AttachParams) -> Result<AttachSession, ApiError> {
        let mut client = self.fresh().await?;
        let context = self.context(Some(lane), false);
        let value = client
            .request(Method::Attach, to_value(&params)?, context.clone())
            .await?;
        let result: AttachResult = from_value(value)?;
        let stream_id = result.stream_id;
        let (output_tx, output_rx) = mpsc::channel(OUTPUT_QUEUE);
        let (input_tx, mut input_rx) = mpsc::channel(INPUT_QUEUE);
        tokio::spawn(async move {
            // One Step lives on the stack per loop iteration; boxing buys nothing.
            #[allow(clippy::large_enum_variant)]
            enum Step {
                Input(Option<AttachInput>),
                Frame(devlanes_client::Result<Frame>),
            }
            // Why the stream ended; `None` for the daemon's normal end of stream.
            let ending: Option<ApiError> = loop {
                // Both receives are cancel-safe, so losing the race drops nothing.
                let step = tokio::select! {
                    input = input_rx.recv() => Step::Input(input),
                    frame = client.next_frame() => Step::Frame(frame),
                };
                match step {
                    // The TUI detached; dropping the connection is the detach.
                    Step::Input(None) => return,
                    Step::Input(Some(AttachInput::Bytes(data))) => {
                        if let Err(error) = client.send_bytes(stream_id, data).await {
                            break Some(ApiError::from(error));
                        }
                    }
                    Step::Input(Some(AttachInput::Resize { columns, rows })) => {
                        let params = ResizeParams {
                            stream_id,
                            columns,
                            rows,
                        };
                        let params = match serde_json::to_value(params) {
                            Ok(params) => params,
                            Err(error) => break Some(ApiError::Decode(error.to_string())),
                        };
                        match client
                            .request(Method::Resize, params, context.clone())
                            .await
                        {
                            Ok(_) => {}
                            // A refused resize leaves the stream usable; report and go on.
                            Err(devlanes_client::Error::Rpc(error)) => {
                                let event = AttachEvent::ResizeRefused(ApiError::Rpc(error));
                                if output_tx.send(event).await.is_err() {
                                    return;
                                }
                            }
                            Err(error) => break Some(ApiError::from(error)),
                        }
                    }
                    Step::Input(Some(AttachInput::Role(interactive))) => {
                        let params = json!({"stream_id": stream_id, "interactive": interactive});
                        match client
                            .request(Method::AttachRole, params, context.clone())
                            .await
                        {
                            Ok(_) => {}
                            // An older daemon: the app reopens the stream instead.
                            Err(devlanes_client::Error::Rpc(error)) => {
                                let event = AttachEvent::RoleRefused(ApiError::Rpc(error));
                                if output_tx.send(event).await.is_err() {
                                    return;
                                }
                            }
                            Err(error) => break Some(ApiError::from(error)),
                        }
                    }
                    Step::Frame(frame) => match attach_frame(frame, stream_id) {
                        StreamFrame::Output(data) => {
                            if output_tx.send(AttachEvent::Output(data)).await.is_err() {
                                return;
                            }
                        }
                        StreamFrame::View(view) => {
                            if output_tx.send(AttachEvent::View(view)).await.is_err() {
                                return;
                            }
                        }
                        StreamFrame::Other => {}
                        StreamFrame::End => break None,
                        StreamFrame::Failed(error) => break Some(error),
                    },
                }
            };
            // Closing the output channel tells the TUI the stream ended.
            if let Some(error) = ending
                && output_tx.send(AttachEvent::Error(error)).await.is_err()
            {
                // The TUI already detached; there is nobody left to tell.
            }
        });
        Ok(AttachSession::new(result, output_rx, input_tx))
    }

    /// Calls `start`, `stop`, `restart` or `reload` on a dedicated connection.
    async fn control(
        &self,
        method: Method,
        lane: String,
        mut selection: Selection,
    ) -> Result<Value, ApiError> {
        // Restart and reload reuse the lane's stored env and `--env` values (plan
        // decision 7); start supplies this shell's and drops earlier `--env` values,
        // as `devlanes start` does.
        let with_env = method == Method::Start;
        if with_env {
            selection.env = Some(BTreeMap::new());
        }
        self.oneshot(
            method,
            to_value(&selection)?,
            self.context(Some(lane), with_env),
        )
        .await
    }

    /// Calls `run` on a dedicated connection.
    async fn run_task(
        &self,
        lane: String,
        params: RunParams,
        yes: bool,
    ) -> Result<Value, ApiError> {
        let mut context = self.context(Some(lane), true);
        context.yes = yes;
        self.oneshot(Method::Run, to_value(&params)?, context).await
    }

    /// Calls `logs` on the shared connection.
    async fn logs(&self, lane: String, query: LogQuery) -> Result<Page<LogLine>, ApiError> {
        let value = self
            .shared_request(
                Method::Logs,
                to_value(&query)?,
                self.context(Some(lane), false),
            )
            .await?;
        from_value(value)
    }

    /// Calls `metrics` on the shared connection.
    async fn metrics(&self, query: MetricsQuery) -> Result<Metrics, ApiError> {
        let params = json!({
            "range_ms": query.range_ms,
            "points": query.points,
            "windows": true,
            // The monitor shows every project, not the cwd's.
            "all": true,
        });
        let value = self
            .shared_request(Method::Metrics, params, self.context(None, false))
            .await?;
        Ok(Metrics::parse(&value))
    }

    /// Calls `daemon.status` on the shared connection.
    async fn daemon_status(&self) -> Result<Value, ApiError> {
        self.shared_request(Method::DaemonStatus, json!({}), self.context(None, false))
            .await
    }

    /// Calls `update.check` on its own connection: reading a registry can
    /// take seconds, which must not hold up requests on the shared one.
    async fn update_check(&self, force: bool) -> Result<Value, ApiError> {
        self.oneshot(
            Method::UpdateCheck,
            json!({"force": force}),
            self.context(None, false),
        )
        .await
    }

    /// Calls `doctor` on the shared connection.
    async fn doctor(&self) -> Result<Value, ApiError> {
        self.shared_request(Method::Doctor, json!({}), self.context(None, false))
            .await
    }

    /// Calls `lane.clean` on its own connection; cleaning waits for teardown.
    async fn clean_lane(&self, lane: String) -> Result<Value, ApiError> {
        let mut context = self.context(Some(lane.clone()), false);
        context.yes = true;
        self.oneshot(Method::LaneClean, json!({"lane": lane}), context)
            .await
    }

    /// Calls `lane.gc` on its own connection.
    async fn lane_gc(&self) -> Result<Value, ApiError> {
        let mut context = self.context(None, false);
        context.yes = true;
        self.oneshot(Method::LaneGc, json!({}), context).await
    }

    /// Stops the daemon as `devlanes daemon stop` does; the shared connection
    /// dies with it. `null` when none ran.
    async fn stop_daemon(&self, progress: ProgressSender) -> Result<Value, ApiError> {
        // A TUI that quit meanwhile no longer listens; the stop goes on.
        let mut report = move |step| {
            let _ = progress.send(step);
        };
        let result = devlanes_client::restart::stop(&self.paths, &mut report).await;
        *self.shared.lock().await = None;
        Ok(result?.unwrap_or(Value::Null))
    }

    /// Restarts the daemon as `devlanes daemon restart` does: the new daemon
    /// starts the lanes that ran with this TUI's environment, as ordinary
    /// starts whose events every client sees.
    async fn restart_daemon(&self, progress: ProgressSender) -> Result<Value, ApiError> {
        // The new daemon refuses an invalid user config, so check it before the old
        // one stops every lane, as `devlanes daemon restart` does.
        let path = self.paths.home.join("config.yaml");
        let checked = tokio::task::spawn_blocking(move || {
            if !path.exists() {
                return Ok(());
            }
            devlanes_config::load_user(&path)
                .map(drop)
                .map_err(|error| {
                    RpcError::new(
                        "config_error",
                        json!({
                            "message": error.message,
                            "file": path.display().to_string(),
                            "line": error.location.line,
                            "column": error.location.column,
                        }),
                        1,
                    )
                })
        })
        .await
        .map_err(|error| ApiError::Disconnected(error.to_string()))?;
        checked.map_err(ApiError::Rpc)?;
        let context = self.context(None, true);
        // A TUI that quit meanwhile no longer listens; the restart goes on.
        let mut report = move |step| {
            let _ = progress.send(step);
        };
        let restarted = devlanes_client::restart::restart(
            &self.paths,
            context.env.unwrap_or_default(),
            context.actor,
            &mut report,
        )
        .await;
        // The old daemon took the shared connection with it either way.
        *self.shared.lock().await = None;
        let restarted = restarted?;
        let mut status = restarted.status;
        if status.is_object() {
            let lanes: Vec<&str> = restarted
                .resuming
                .iter()
                .map(|lane| lane.lane.as_str())
                .collect();
            status["resuming"] = json!(lanes);
        }
        Ok(status)
    }

    /// Spawns the daemon if needed and keeps the connection as the shared one.
    async fn start_daemon(&self) -> Result<Value, ApiError> {
        let mut client = Client::connect_or_spawn(&self.paths).await?;
        let status = client
            .request(Method::DaemonStatus, json!({}), self.context(None, false))
            .await?;
        *self.shared.lock().await = Some(client);
        Ok(status)
    }

    /// Calls `profile.list` on the shared connection; the lane travels in the context.
    async fn profile_list(&self, lane: String) -> Result<ProfileList, ApiError> {
        let value = self
            .shared_request(
                Method::ProfileList,
                json!({}),
                self.context(Some(lane), false),
            )
            .await?;
        from_value(value)
    }

    async fn task_list(&self, lane: String) -> Result<Vec<TaskInfo>, ApiError> {
        let value = self
            .shared_request(Method::TaskList, json!({}), self.context(Some(lane), false))
            .await?;
        from_value::<TaskListResult>(value).map(|list| list.items)
    }

    /// Calls `host.list` on the shared connection.
    async fn host_list(&self) -> Result<Value, ApiError> {
        self.shared_request(Method::HostList, json!({}), self.context(None, false))
            .await
    }

    /// Calls `connect` on its own connection and pumps its events; prompt
    /// answers go back on that connection, whose stream ids they name.
    async fn connect(&self, host: String) -> Result<ConnectSession, ApiError> {
        self.attach_connect(json!({"host": host, "once": true}))
            .await
    }

    /// Calls `connect` with the pairing code on its own connection, as
    /// [`ClientApi::connect`] does with a host.
    async fn pair_p2p(
        &self,
        p2p_code: crate::connect::P2pCodeText,
        name: Option<String>,
    ) -> Result<ConnectSession, ApiError> {
        self.attach_connect(json!({"p2p_code": p2p_code.expose(), "name": name, "once": true}))
            .await
    }

    /// Calls `disconnect` on its own connection; it waits for the box's
    /// listeners to close.
    async fn disconnect(&self, host: String) -> Result<Value, ApiError> {
        self.oneshot(
            Method::Disconnect,
            json!({"host": host}),
            self.context(None, false),
        )
        .await
    }

    /// Calls `disconnect` with `forget` on its own connection, as
    /// [`ClientApi::disconnect`] does.
    async fn forget(&self, host: String) -> Result<Value, ApiError> {
        self.oneshot(
            Method::Disconnect,
            json!({"host": host, "forget": true}),
            self.context(None, false),
        )
        .await
    }

    /// Calls `remote.use` on its own connection: the reply waits for the
    /// mirrors to switch, which the shared connection should not wait behind.
    async fn use_lane(&self, lane: String, host: Option<String>) -> Result<Value, ApiError> {
        self.oneshot(
            Method::RemoteUse,
            json!({"lane": lane, "host": host}),
            self.context(None, false),
        )
        .await
    }

    /// Calls `remote.pair` with `p2p_code` on its own connection: the daemon
    /// may wait seconds for the pairing code, which the polls on the shared
    /// connection should not wait behind.
    async fn pair(&self) -> Result<Value, ApiError> {
        self.oneshot(
            Method::RemotePair,
            json!({"p2p_code": true}),
            self.context(None, false),
        )
        .await
    }

    /// Calls `remote.pair` without params on its own connection, as
    /// [`ClientApi::pair`] does.
    async fn mint_short_code(&self) -> Result<Value, ApiError> {
        self.oneshot(Method::RemotePair, json!({}), self.context(None, false))
            .await
    }

    /// Calls `remote.clients` on the shared connection and adds
    /// `require_pairing`, `allow_connections` and `remote_invalid`, which
    /// come from the user config `devlanes tunnel` reads at each connection,
    /// not from the daemon.
    async fn remote_clients(&self) -> Result<Value, ApiError> {
        let mut value = self
            .shared_request(Method::RemoteClients, json!({}), self.context(None, false))
            .await?;
        let path = self.paths.home.join("config.yaml");
        let (settings, invalid) = tokio::task::spawn_blocking(move || box_settings(&path))
            .await
            .unwrap_or((
                devlanes_config::BoxSettings {
                    allow_connections: false,
                    start_daemon: false,
                    require_pairing: true,
                },
                false,
            ));
        if value.is_object() {
            value["require_pairing"] = json!(settings.require_pairing);
            value["allow_connections"] = json!(settings.allow_connections);
            value["remote_invalid"] = json!(invalid);
        }
        Ok(value)
    }

    /// Calls `remote.revoke` on its own connection, by id, so no other
    /// client with the same name is revoked.
    async fn revoke_client(&self, client: String) -> Result<Value, ApiError> {
        self.oneshot(
            Method::RemoteRevoke,
            json!({"client": client}),
            self.context(None, false),
        )
        .await
    }

    /// Runs the binary's [`SetupCheck`]; nothing without one.
    async fn setup_missing(&self) -> devlanes_client::setup::LocalSetup {
        match &self.setup_check {
            Some(check) => check().await,
            None => devlanes_client::setup::LocalSetup::default(),
        }
    }

    /// `$DEVLANES_HOME/logs/daemon.log`.
    fn daemon_log(&self) -> Option<PathBuf> {
        Some(self.paths.logs.join("daemon.log"))
    }

    /// The home the client resolved, explicit or default.
    fn home(&self) -> Option<PathBuf> {
        Some(self.paths.home.clone())
    }

    /// Runs the install's entry with `--version`.
    fn installed_version(&self) -> Option<String> {
        devlanes_update::installed_version()
    }
}

/// The box settings of the user config at `path` as `devlanes tunnel` reads
/// them ([`devlanes_config::box_settings`]): a missing file is every default,
/// and a problem under `remote` or with the whole file falls to the safe
/// side, so the view never says clients get in, or get in without pairing,
/// when they do not. True with them when that problem is why. Blocking.
fn box_settings(path: &std::path::Path) -> (devlanes_config::BoxSettings, bool) {
    let (config, problems) = if path.exists() {
        devlanes_config::load_user_lenient(path)
    } else {
        (devlanes_config::UserConfig::default(), Vec::new())
    };
    let (settings, problems) = devlanes_config::box_settings(&config, problems);
    (settings, !problems.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a relaunch or `devlanes update` passed to this TUI never reaches
    /// the lanes it starts.
    #[test]
    fn lanes_get_the_shell_env_without_the_relaunch_variables() {
        let env = lane_env([
            ("HOME".to_owned(), "/home/a".to_owned()),
            (crate::REOPEN_ENV.to_owned(), "{}".to_owned()),
            (crate::UPDATE_STEPS_ENV.to_owned(), "{}".to_owned()),
        ]);
        assert_eq!(env.keys().cloned().collect::<Vec<_>>(), ["HOME"]);
        #[cfg(windows)]
        {
            assert!(lane_env([("devlanes_update_steps".to_owned(), "{}".to_owned())]).is_empty());
            assert!(lane_env([("Path".to_owned(), "a".to_owned())]).contains_key("Path"));
        }
    }

    /// Read as the tunnel reads them: pairing is off and connections are
    /// off only when set so and valid.
    #[test]
    fn box_settings_fall_to_the_safe_side() -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("config.yaml");
        let read = |path: &std::path::Path| {
            let (settings, invalid) = box_settings(path);
            (
                settings.require_pairing,
                settings.allow_connections,
                invalid,
            )
        };
        assert_eq!(read(&path), (true, true, false), "no file");
        std::fs::write(&path, "remote:\n  require_pairing: false\n")?;
        assert_eq!(read(&path), (false, true, false));
        std::fs::write(
            &path,
            "remote:\n  require_pairing: false\ntui:\n  thme: dark\n",
        )?;
        assert_eq!(read(&path), (false, true, false), "a problem elsewhere");
        std::fs::write(&path, "remote:\n  require_pairing: nope\n")?;
        assert_eq!(read(&path), (true, false, true), "an invalid value");
        std::fs::write(
            &path,
            "remote:\n  require_pairing: false\n  requre_pairing: false\n",
        )?;
        assert_eq!(
            read(&path),
            (true, false, true),
            "a misspelt key next to it"
        );
        std::fs::write(&path, "remote:\n  allow_connections: false\n")?;
        assert_eq!(read(&path), (true, false, false));
        Ok(())
    }

    #[test]
    fn metrics_parse_tolerates_missing_and_partial_data() {
        assert_eq!(Metrics::parse(&Value::Null), Metrics::default());
        assert_eq!(Metrics::parse(&json!({})), Metrics::default());
        let parsed = Metrics::parse(&json!({"units": [
            {"lane": "acme@0", "unit": "api", "cpu_percent": 12.5, "memory_bytes": 1024,
             "history": [[1, 1.0, 10], [2, 2.5, 20], ["bad"]]},
            {"lane": "acme@0"},
            {"lane": "acme@0", "unit": "web"}
        ]}));
        assert_eq!(parsed.units.len(), 2);
        assert_eq!(parsed.units[0].history, vec![(1, 1.0, 10), (2, 2.5, 20)]);
        assert_eq!(parsed.units[1].cpu_percent, None);
        assert_eq!(parsed.system, None);
        // Older daemons send no series key and no ended or removed flags.
        let api = &parsed.units[0];
        assert_eq!(
            (api.series.as_deref(), api.ended, api.removed),
            (None, false, false)
        );
    }

    #[test]
    fn metrics_parse_reads_series_keys_and_ended_and_removed_rows() {
        let parsed = Metrics::parse(&json!({
            "units": [
                {"lane": "acme@1", "unit": "web", "series": "unit:1:2:web",
                 "ended": true, "removed": true, "cpu_percent": null, "memory_bytes": null,
                 "history": [[1, 4.0, 10]]},
                {"lane": "acme@0", "unit": "api", "series": "unit:1:1:api",
                 "ended": false, "removed": "yes"}
            ],
            "lanes": [{"lane": "acme@1", "series": "lane:1:2", "ended": true, "removed": true,
                       "history": [[1, 4.0, 10]]}]
        }));
        let web = &parsed.units[0];
        assert_eq!(web.series.as_deref(), Some("unit:1:2:web"));
        assert!(web.ended && web.removed);
        assert_eq!((web.cpu_percent, web.memory_bytes), (None, None));
        assert_eq!(web.history, [(1, 4.0, 10)]);
        // A flag that is not a boolean reads as false.
        let api = &parsed.units[1];
        assert!(!api.ended && !api.removed);
        let lane = &parsed.lanes[0];
        assert_eq!(lane.series.as_deref(), Some("lane:1:2"));
        assert!(lane.ended && lane.removed);
    }

    #[test]
    fn metrics_parse_reads_containers_lanes_windows_and_the_system() {
        let parsed = Metrics::parse(&json!({
            "range_ms": 900000,
            "units": [{"lane": "acme (shared)", "unit": "postgres", "kind": "container",
                       "container": "acme-postgres-1", "shared": true, "lanes": ["acme@0", "acme@1"],
                       "cpu_percent": 6.0, "memory_bytes": 598000000.0,
                       "windows": [[1, 0.5, 2.0, 9.0, 10, 20, 30], [2, "bad"]]}],
            "lanes": [{"lane": "acme@0", "cpu_percent": 395.0, "memory_bytes": 7000,
                       "peak_cpu_percent": 410.0, "history": [[1, 300.0, 6000]]}],
            "system": {"cpus": 10, "memory_total_bytes": 34359738368u64, "cpu_percent": 80.0,
                       "memory_pressure": "normal",
                       "history": [[1, 70.0, 9000, 0], [2, null, 8000, 1], [3, 60.0, 7000]],
                       "core_percents": [12.5, 90.0, "bad"]},
            "daemon": {"pid": 42, "started_at_ms": 5, "cpu_percent": 1.5,
                       "memory_bytes": 50000000, "peak_memory_bytes": 60000000,
                       "history": [[1, 1.0, 49000000]]}
        }));
        let system = parsed.system.as_ref().expect("system");
        // A second without a CPU reading still has its memory and pressure;
        // a row from an older daemon has no level.
        assert_eq!(system.history.len(), 2);
        assert_eq!(system.available_history, [(1, 9000), (2, 8000), (3, 7000)]);
        assert_eq!(system.pressure_history, [(1, 0.0), (2, 1.0)]);
        let daemon = parsed.daemon.as_ref().expect("daemon");
        assert_eq!((daemon.pid, daemon.started_at_ms), (Some(42), Some(5)));
        assert_eq!(daemon.metrics.memory_bytes, Some(50_000_000));
        assert_eq!(daemon.metrics.history, [(1, 1.0, 49_000_000)]);
        assert_eq!(parsed.range_ms, Some(900_000));
        let postgres = &parsed.units[0];
        assert!(postgres.is_container() && postgres.shared);
        assert_eq!(postgres.lanes, ["acme@0", "acme@1"]);
        assert_eq!(postgres.memory_bytes, Some(598_000_000));
        assert_eq!(postgres.windows.len(), 1);
        assert_eq!(postgres.windows[0].cpu_max, 9.0);
        assert_eq!(parsed.lanes[0].peak_cpu_percent, Some(410.0));
        let system = parsed
            .system
            .as_ref()
            .map(|s| (s.cpus, s.memory_pressure.as_deref()));
        assert_eq!(system, Some((Some(10), Some("normal"))));
        assert_eq!(
            parsed.system.map(|s| s.core_percents),
            Some(vec![12.5, 90.0])
        );
    }

    #[test]
    fn an_empty_binary_frame_ends_the_stream() {
        let bytes = |id, data: &'static [u8]| {
            Ok(Frame::Bytes {
                stream_id: id,
                data: Bytes::from_static(data),
            })
        };
        assert_eq!(
            attach_frame(bytes(7, b"hello"), 7),
            StreamFrame::Output(Bytes::from_static(b"hello"))
        );
        assert_eq!(attach_frame(bytes(7, b""), 7), StreamFrame::End);
        // Another stream's frames, empty or not, are not this stream's end.
        assert_eq!(attach_frame(bytes(8, b""), 7), StreamFrame::Other);
        assert!(matches!(
            attach_frame(Err(devlanes_client::Error::Timeout), 7),
            StreamFrame::Failed(ApiError::Disconnected(_))
        ));
    }
}
