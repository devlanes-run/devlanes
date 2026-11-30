//! The engine: one [`Handler`] that owns projects, lanes, units and the event bus.
//! Concrete integrations arrive through [`Integrations`]; this module only
//! dispatches methods and resolves lane and unit references.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use bytes::Bytes;
use devlanes_config::UserConfig;
use devlanes_core::{ProjectId, refs::ReferenceError};
use devlanes_proto::{Context, Method, Request, RpcError, StoppingStep};
use devlanes_state::Store;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    Handler, Session, Shutdown, ShutdownReason,
    bus::EventBus,
    integrations::Integrations,
    model::{LaneRt, ProjectRt, StartCtl, lock},
    stopping::StopSteps,
};

/// How many grace periods ([`EngineOptions::idle_exit`]) a daemon that no
/// subscriber ever watched waits before it exits: one only commands used has
/// no TUI whose closing would mark the end of the work.
pub const UNWATCHED_IDLE_FACTOR: u32 = 20;

/// Paths and policy the engine needs; supplied by the composition root.
#[derive(Clone)]
pub struct EngineOptions {
    pub home: PathBuf,
    pub socket: PathBuf,
    pub db_path: PathBuf,
    pub logs: PathBuf,
    pub user: UserConfig,
    /// Watch worktrees and config files; tests that only need RPCs may turn it off.
    pub watch: bool,
    /// Default wait for `start` when the selection has no timeout.
    pub start_timeout: Duration,
    /// Where the embedded DNS server listens under the `resolver` hostname
    /// strategy; port 0 picks an ephemeral port (tests).
    pub dns_listen: std::net::SocketAddr,
    /// Release checks (see `update`); never downloads or installs anything.
    pub update_check: crate::update::UpdateCheckOptions,
    /// Exit this long after the last event subscriber (a TUI) left while
    /// nothing runs; a daemon no subscriber ever watched waits
    /// [`UNWATCHED_IDLE_FACTOR`] times as long. `None` keeps the daemon up.
    /// Only for a daemon a client spawned: a service manager would not start
    /// it again.
    pub idle_exit: Option<Duration>,
    /// Lane activity shared with the proxy, which records requests in it and
    /// waits on it for frozen lanes to thaw.
    pub idle: Arc<crate::idle::IdleBoard>,
    /// Box round trips the proxy reads for `Server-Timing`; the engine binds it.
    pub round_trips: Arc<crate::remote::BoxRoundTrips>,
    /// The lanes a replacing daemon starts once it announced readiness (a
    /// `daemon restart`). Kept in memory only and dropped once used: it
    /// carries the restarting client's environment.
    pub resume: Option<devlanes_proto::ResumePlan>,
    /// The daemon runs under CI: whichever lane holds lane 0 keeps it and no
    /// other moves onto it, so a job's lane numbers never shift under it.
    /// Off in [`EngineOptions::new`] so tests behave the same in and out of CI.
    pub ci: bool,
    /// How GUI services (`gui: true`) get their GUI hosts; no backend in
    /// [`EngineOptions::new`], so they run without one.
    pub gui: crate::gui::GuiOptions,
}

impl std::fmt::Debug for EngineOptions {
    /// Every field but the resume plan's environment, which is never logged.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineOptions")
            .field("home", &self.home)
            .field("socket", &self.socket)
            .field("db_path", &self.db_path)
            .field("logs", &self.logs)
            .field("user", &self.user)
            .field("watch", &self.watch)
            .field("start_timeout", &self.start_timeout)
            .field("dns_listen", &self.dns_listen)
            .field("update_check", &self.update_check)
            .field("idle_exit", &self.idle_exit)
            .field("idle", &self.idle)
            .field("round_trips", &self.round_trips)
            .field("resume", &self.resume.as_ref().map(|plan| plan.lanes.len()))
            .field("ci", &self.ci)
            .field("gui", &self.gui)
            .finish()
    }
}

impl EngineOptions {
    /// Options rooted at `home` with the documented layout and defaults.
    pub fn new(home: impl Into<PathBuf>, socket: impl Into<PathBuf>) -> Self {
        let home = home.into();
        Self {
            db_path: home.join("state.db"),
            logs: home.join("logs"),
            socket: socket.into(),
            home,
            user: UserConfig::default(),
            watch: true,
            start_timeout: Duration::from_secs(180),
            dns_listen: devlanes_resolver_dns::default_listen(),
            update_check: crate::update::UpdateCheckOptions::from_env(),
            idle_exit: None,
            idle: Arc::default(),
            round_trips: Arc::default(),
            resume: None,
            ci: false,
            gui: crate::gui::GuiOptions::default(),
        }
    }
}

/// Shared engine state. Methods live in sibling modules as `impl Inner` blocks.
pub(crate) struct Inner {
    /// This engine, for work a `&self` caller starts in the background, such as
    /// a drift pass an event asks for.
    pub me: std::sync::Weak<Inner>,
    /// Counts changes to the facts lanes' drift is computed from ([`crate::drift`]).
    pub clock: crate::units::FactsClock,
    /// The port the proxy's HTTPS listener bound, read once when the engine is
    /// built; every reader in the daemon (plans, layouts, routes, remote,
    /// `daemon.status`) uses this copy.
    pub https_port: Option<u16>,
    pub opts: EngineOptions,
    pub store: Store,
    pub integ: Integrations,
    pub bus: EventBus,
    pub projects: Mutex<BTreeMap<ProjectId, Arc<ProjectRt>>>,
    /// Held while a project file is matched to a project by name, so two first
    /// requests for one project cannot both register it.
    pub registering: tokio::sync::Mutex<()>,
    pub shutdown: CancellationToken,
    pub started: Instant,
    pub background: AtomicBool,
    pub attach: Mutex<crate::attach::AttachTable>,
    /// One PTY resize at a time, so a closing stream and a reopening one
    /// cannot apply their sizes out of order.
    pub attach_resize: tokio::sync::Mutex<()>,
    pub metrics: Mutex<crate::sampler::MetricsState>,
    pub next_stream: AtomicU64,
    /// Next `start_id` for `lane.phase` events and start results.
    pub next_start: AtomicU64,
    pub remote: crate::remote::Remotes,
    pub pacing: crate::pacing::Pacing,
    /// Embedded DNS server state for `doctor` (`null` without the resolver strategy).
    pub dns: Mutex<Value>,
    /// When `daemon.status`'s `setup` last read whether the resolver file
    /// (NRPT rule) routes `hostnames.tld`, and whether it does not; `None`
    /// until read, and again after `hosts.retry`, which `devlanes setup`
    /// sends once it changed the file. The answer is read again after
    /// `setup::RESOLVER_CHECK_TTL`, since a person or another tool
    /// may change the file too.
    pub resolver_check: Mutex<Option<(Instant, bool)>>,
    /// The latest state.db retention pass, for `doctor`.
    pub last_prune: Mutex<Option<crate::maintenance::LastPrune>>,
    /// The latest release the background check read.
    pub update: crate::update::UpdateState,
    /// Coalesces route snapshots for the proxy and `/etc/hosts`.
    pub route_publisher: crate::routes::RoutePublisher,
    /// An event subscriber (a TUI) was seen; until then the idle exit waits
    /// [`UNWATCHED_IDLE_FACTOR`] grace periods.
    pub watched: AtomicBool,
    /// [`EngineOptions::resume`], taken out of the options so it can be
    /// dropped once [`Handler::on_ready`] used it.
    pub resume: Mutex<Option<devlanes_proto::ResumePlan>>,
    /// The GUI viewers auto-open started and its bookkeeping.
    pub gui_viewers: Mutex<crate::gui::auto_open::AutoOpen>,
}

/// Cheap handle implementing [`Handler`].
#[derive(Clone)]
pub struct Engine {
    pub(crate) inner: Arc<Inner>,
}

impl Engine {
    /// Builds an engine. Background work (watchers, sampler, retention) starts in
    /// [`Handler::reconcile`], which the server calls before accepting clients.
    pub fn new(
        mut opts: EngineOptions,
        store: Store,
        integ: Integrations,
        shutdown: CancellationToken,
    ) -> Self {
        let resume = opts.resume.take();
        // The listener bound before the engine was built, so its port is fixed.
        let https_port = integ.routes.https_port();
        let engine = Self {
            inner: Arc::new_cyclic(|me| Inner {
                me: me.clone(),
                clock: crate::units::FactsClock::default(),
                https_port,
                opts,
                store,
                integ,
                bus: EventBus::default(),
                projects: Mutex::new(BTreeMap::new()),
                registering: tokio::sync::Mutex::new(()),
                shutdown,
                started: Instant::now(),
                background: AtomicBool::new(false),
                attach: Mutex::new(crate::attach::AttachTable::default()),
                attach_resize: tokio::sync::Mutex::new(()),
                metrics: Mutex::new(crate::sampler::MetricsState::default()),
                next_stream: AtomicU64::new(1),
                next_start: AtomicU64::new(1),
                remote: crate::remote::Remotes::default(),
                pacing: crate::pacing::Pacing::default(),
                dns: Mutex::new(Value::Null),
                resolver_check: Mutex::new(None),
                last_prune: Mutex::new(None),
                update: crate::update::UpdateState::default(),
                route_publisher: crate::routes::RoutePublisher::default(),
                watched: AtomicBool::new(false),
                resume: Mutex::new(resume),
                gui_viewers: Mutex::default(),
            }),
        };
        let inner = &engine.inner;
        inner.opts.round_trips.bind(inner.me.clone());
        engine
    }
}

#[async_trait]
impl Handler for Engine {
    /// Counts live units in every lane.
    fn managed_processes(&self) -> usize {
        self.inner
            .all_lanes()
            .iter()
            .map(|(_, lane)| {
                lane.st()
                    .units()
                    .values()
                    .filter(|unit| unit.host.is_alive())
                    .count()
            })
            .sum()
    }

    /// Reloads known projects, records a previous daemon's units whose identity
    /// still verifies as orphaned (left running, never killed here) and starts
    /// background work.
    async fn reconcile(&self) -> Result<(), RpcError> {
        self.inner.reconcile().await
    }

    /// Canonicalizes the cwd, then dispatches.
    async fn handle(&self, mut request: Request, session: Session) -> Result<Value, RpcError> {
        request.context.cwd = canonical(&request.context.cwd).await;
        // A project's file is recorded relative to its repository, which only one
        // spelling of the path (no `..`, symlink or `subst` drive) gives.
        if let Some(file) = &request.context.file {
            request.context.file = Some(canonical(file).await);
        }
        self.inner.dispatch(request, session).await
    }

    /// Routes bytes to the unit only for a stream this session opened.
    async fn input(&self, stream_id: u64, data: Bytes, session: Session) -> Result<(), RpcError> {
        if self.inner.remote_input(stream_id, &data, &session).await {
            return Ok(());
        }
        self.inner.input(stream_id, data, &session).await
    }

    /// Stops every unit with its stop policy; containers keep running. An
    /// explicit shutdown first runs the `lane.stop` tasks of each lane with live
    /// units. Records the exits, then closes state.db so its WAL is checkpointed
    /// before exit. Returns `{reason, stopped: [{lane, unit}], tasks: [{lane,
    /// task, exit_code | error}]}`.
    /// Each step is reported as a `daemon.stopping` event and logged with its
    /// time.
    async fn shutdown(&self, request: Shutdown) -> Result<Value, RpcError> {
        // Usually the server's token already fired; an embedder may call this
        // directly. Either way, new mutations and spawns are refused from here on.
        self.inner.shutdown.cancel();
        // A stop for good ends the viewers auto-open started first: a box's
        // would otherwise reconnect to a mirror that is gone with this
        // daemon. A restart leaves them to the next daemon.
        if !request.restart {
            let inner = self.inner.clone();
            let _ = tokio::task::spawn_blocking(move || inner.end_viewers()).await;
        }
        let steps = StopSteps::new(&self.inner.bus, request.reason, request.restart);
        self.inner.remote_shutdown(&steps).await;
        let hooks = (request.reason == ShutdownReason::Explicit).then_some(&request.interrupt);
        let (stopped, tasks) = self
            .inner
            .stop_everything(hooks, &steps, request.restart)
            .await;
        tracing::info!(
            reason = request.reason.as_str(),
            stopped = stopped.len(),
            tasks = tasks.len(),
            "daemon shutdown stopped units"
        );
        let state = steps.started(StoppingStep::State, None, None);
        self.inner.finish_stopped_runs().await;
        if let Err(error) = self.inner.store.close().await {
            tracing::warn!(%error, "state.db did not close cleanly");
        }
        steps.done(&state);
        Ok(json!({
            "reason": request.reason.as_str(),
            "stopped": stopped,
            "tasks": tasks,
        }))
    }

    /// Waits for every subscriber to receive the events emitted so far.
    async fn flush_events(&self) {
        self.inner.bus.flushed().await;
    }

    /// With `idle_exit`, resolves once no subscriber that keeps the daemon
    /// awake is left and nothing ran or was in flight for the whole grace
    /// period, or for [`UNWATCHED_IDLE_FACTOR`] grace periods when no such
    /// subscriber ever came. Quiet subscribers count as none.
    async fn idle(&self) {
        let Some(grace) = self.inner.opts.idle_exit else {
            return std::future::pending().await;
        };
        let mut tick = tokio::time::interval(grace.min(Duration::from_secs(1)));
        let mut quiet_since: Option<Instant> = None;
        loop {
            tick.tick().await;
            if self.inner.bus.awake_subscribers() > 0 {
                self.inner.watched.store(true, Ordering::Relaxed);
                quiet_since = None;
                continue;
            }
            if !self.inner.is_idle() {
                quiet_since = None;
                continue;
            }
            let wait = if self.inner.watched.load(Ordering::Relaxed) {
                grace
            } else {
                grace * UNWATCHED_IDLE_FACTOR
            };
            let since = *quiet_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= wait {
                return;
            }
        }
    }

    /// Starts the lanes of the resume plan, if any, in the background.
    fn on_ready(&self) {
        let Some(plan) = lock(&self.inner.resume).take() else {
            return;
        };
        let inner = self.inner.clone();
        tokio::spawn(async move { inner.resume_planned(plan).await });
    }
}

/// Resolves symlinks (macOS `/tmp`) so cwd matches the paths git reports. dunce
/// keeps Windows paths in the `C:\...` form Git prints, not `\\?\C:\...`.
async fn canonical(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        return PathBuf::new();
    }
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || dunce::canonicalize(&owned).unwrap_or(owned))
        .await
        .unwrap_or_else(|_| path.to_path_buf())
}

/// Decodes method parameters; `null` means defaults.
pub(crate) fn params<T: DeserializeOwned + Default>(value: Value) -> Result<T, RpcError> {
    if value.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(value)
        .map_err(|error| RpcError::new("bad_request", json!({"message": error.to_string()}), 2))
}

/// Decodes required parameters without a default.
pub(crate) fn required<T: DeserializeOwned>(value: Value) -> Result<T, RpcError> {
    serde_json::from_value(value)
        .map_err(|error| RpcError::new("bad_request", json!({"message": error.to_string()}), 2))
}

/// Converts reference failures into `not_found`/`ambiguous`/`invalid_reference`.
pub(crate) fn reference_error(error: ReferenceError) -> RpcError {
    match error {
        ReferenceError::Invalid(reference) => {
            RpcError::new("invalid_reference", json!({"reference": reference}), 2)
        }
        ReferenceError::NotFound {
            reference,
            candidates,
        } => RpcError::new(
            "not_found",
            json!({"reference": reference, "candidates": candidates}),
            3,
        ),
        ReferenceError::Ambiguous {
            reference,
            candidates,
        } => RpcError::new(
            "ambiguous",
            json!({"reference": reference, "candidates": candidates}),
            3,
        ),
    }
}

/// Methods that change lanes, units, infra or state; refused once shutdown began.
pub(crate) fn mutating(method: &Method) -> bool {
    matches!(
        method,
        Method::DaemonResetState
            | Method::Start
            | Method::Stop
            | Method::Restart
            | Method::Reload
            | Method::Resume
            | Method::StartCancel
            | Method::LaneNew
            | Method::LaneClean
            | Method::LaneGc
            | Method::Exec
            | Method::Run
            | Method::InfraUp
            | Method::InfraDown
            | Method::Connect
            | Method::Disconnect
            | Method::RemoteUse
            | Method::RemotePair
            | Method::RemotePairingClaim
            | Method::RemoteRevoke
            | Method::HostsRetry
            | Method::DebugFreeze
            | Method::DebugThaw
    )
}

/// The daemon is shutting down: it stops everything itself and takes no new work.
pub(crate) fn daemon_stopping() -> RpcError {
    RpcError::new(
        "daemon_stopping",
        json!({"message": "the daemon is shutting down; retry once it is gone"}),
        4,
    )
}

/// Error for operations that need `--yes`.
pub(crate) fn confirmation(data: Value) -> RpcError {
    RpcError::new("confirmation_required", data, 2)
}

/// A resolved lane with its project.
pub(crate) type LanePair = (Arc<ProjectRt>, Arc<LaneRt>);

impl Inner {
    /// Nothing runs and nothing is under way: no live unit or orphan, no
    /// start, stop, clean, task or spawn in flight, no connected box or
    /// tunnel. Infra containers do not count; they outlive the daemon.
    pub(crate) fn is_idle(&self) -> bool {
        self.remote.is_idle()
            && self.all_lanes().iter().all(|(_, lane)| {
                // `op` is held by starts, stops, cleans and infra changes.
                let Ok(_op) = lane.op.try_write() else {
                    return false;
                };
                let st = lane.st();
                let Ok(_adhoc) = st.adhoc_gate.try_write() else {
                    return false;
                };
                !st.any_running()
                    && st.starts.is_empty()
                    && !st.stopping
                    && st.spawning == 0
                    && st.closing == crate::model::Closing::No
                    && !st.sweeping
            })
    }

    /// `daemon.status`'s `idle_exit`: `null` for a daemon that never exits on
    /// its own, else `{after_ms, idle, watchers}`: how long it waits once the
    /// last event subscriber left, whether nothing but subscribers keeps it up
    /// ([`Self::is_idle`]), and how many subscribers keep it awake now.
    fn idle_exit_status(&self) -> Value {
        let Some(grace) = self.opts.idle_exit else {
            return Value::Null;
        };
        let watchers = self.bus.awake_subscribers();
        let after = if watchers > 0 || self.watched.load(Ordering::Relaxed) {
            grace
        } else {
            grace * UNWATCHED_IDLE_FACTOR
        };
        json!({
            "after_ms": after.as_millis(),
            "idle": self.is_idle(),
            "watchers": watchers,
        })
    }

    /// Every lane of every project.
    pub(crate) fn all_lanes(&self) -> Vec<LanePair> {
        let projects: Vec<_> = lock(&self.projects).values().cloned().collect();
        projects
            .into_iter()
            .flat_map(|project| {
                project
                    .lanes()
                    .into_iter()
                    .map(move |lane| (project.clone(), lane))
            })
            .collect()
    }

    /// Every project.
    pub(crate) fn all_projects(&self) -> Vec<Arc<ProjectRt>> {
        lock(&self.projects).values().cloned().collect()
    }

    /// Finds a project by id.
    pub(crate) fn project(&self, id: ProjectId) -> Option<Arc<ProjectRt>> {
        lock(&self.projects).get(&id).cloned()
    }

    /// Routes one request to its method implementation.
    async fn dispatch(
        self: &Arc<Self>,
        request: Request,
        session: Session,
    ) -> Result<Value, RpcError> {
        let Request {
            method,
            params,
            context,
            ..
        } = request;
        if self.shutdown.is_cancelled() && mutating(&method) {
            return Err(daemon_stopping());
        }
        match method {
            Method::DaemonStatus => Ok(self.with_update(json!({
                "version": devlanes_version::VERSION,
                "pid": std::process::id(),
                "uptime_ms": self.started.elapsed().as_millis(),
                "release_check": self.release_check(),
                // As loaded at startup, so `daemon restart` shows what it applied. A file
                // with errors stops the daemon from starting, so only warnings remain.
                "user_config": {
                    "path": self.opts.home.join("config.yaml"),
                    "warnings": self.opts.user.warnings(),
                },
                // What `devlanes tunnel` tells connected clients about this box.
                "https_port": self.https_port,
                "ports_range": self.opts.user.ports.range,
                "setup": self.setup_status().await,
                "idle_exit": self.idle_exit_status(),
            }))),
            Method::DaemonShutdown => Ok(json!({"stopping": true})),
            Method::DaemonResetState => self.reset_state(&context).await,
            Method::Doctor => self.doctor().await,
            Method::ConfigCheck => self.config_check(&context).await,
            Method::ConfigShow => self.config_show(&context).await,
            Method::Start => self.start_method(params, &context, &session).await,
            Method::Stop => self.stop_method(params, &context).await,
            Method::Restart => self.restart_method(params, &context, &session).await,
            Method::Reload => self.reload_method(params, &context, &session).await,
            Method::Resume => self.resume_method(params, &context, &session).await,
            Method::StartCancel => self.start_cancel_method(params),
            Method::Status => self
                .remote_status(params, &context, &session)
                .await
                .map(|result| self.with_update(result)),
            Method::LaneList => self.lane_list(&context).await,
            Method::LaneNew => self.lane_new(params, &context).await,
            Method::LaneClean => self.lane_clean_method(params, &context).await,
            Method::LaneCleanPlan => self.lane_clean_plan_method(params, &context).await,
            Method::LaneGc => self.lane_gc(&context).await,
            Method::Exec => self.exec_method(params, &context).await,
            Method::Run => self.run_method(params, &context, &session).await,
            Method::TaskList => self.task_list(&context).await,
            Method::ProfileList => self.profile_list(&context).await,
            Method::Logs => self.logs_method(params, &context, &session).await,
            Method::Wait => self.wait_method(params, &context, &session).await,
            Method::Attach => self.attach_method(params, &context, &session).await,
            Method::Input => Err(RpcError::new(
                "bad_request",
                json!({"message": "input travels as binary frames on an attach stream"}),
                2,
            )),
            Method::Resize => self.resize_method(params, &session).await,
            Method::AttachRole => self.attach_role_method(params, &session).await,
            Method::InfraUp => self.infra_up_method(&context).await,
            Method::InfraDown => self.infra_down_method(&context).await,
            Method::InfraStatus => self.infra_status_method(&context).await,
            Method::InfraLogs => self.infra_logs_method(params, &context, &session).await,
            Method::Hosts => self.hosts_method(params, &context).await,
            Method::Env => self.env_method(params, &context).await,
            Method::Errors => self.errors_method(params, &context).await,
            Method::Why => self.why_method(params, &context).await,
            Method::DebugFreeze => self.debug_freeze_method(&context).await,
            Method::DebugThaw => self.debug_thaw_method(&context).await,
            Method::Url => self.url_method(params, &context).await,
            Method::Metrics => self.metrics_method(params, &context).await,
            Method::Subscribe => self.subscribe_method(params, &session).await,
            Method::RemoteRegistry => self.remote_registry(params, &session).await,
            Method::RemoteReport => self.remote_report(params),
            Method::RemotePair => self.pair_method().await,
            Method::RemotePairingVerify => self.verify_pairing(params).await,
            Method::RemotePairingClaim => self.claim_pairing(params).await,
            Method::RemoteClients => self.clients_method().await,
            Method::RemoteRevoke => self.revoke_method(params).await,
            Method::SyncStatus => self.sync_status_method(params).await,
            Method::Connect => self.connect_method(params, &session).await,
            Method::Disconnect => self.disconnect_method(params).await,
            Method::HostList => self.host_list().await,
            Method::RemoteUse => self.use_method(params).await,
            Method::HostsRetry => self.hosts_retry().await,
            Method::UpdateCheck => self.update_check_method(params).await,
            // A newer client's method: answer instead of dropping the connection.
            Method::Unknown => Err(RpcError::new("unknown_method", json!({}), 2)),
        }
    }
}

/// Replaces each selector that is the plain name of a configured service with
/// replicas by its replica units, from `(service name, unit)` pairs of the lane
/// view, so `worker` selects `worker.1` and `worker.2`. Globs, `+tag`s, unit
/// names and names of other units (an exec unit `job` never has replicas) pass
/// through unchanged.
pub(crate) fn expand_replicas<'a>(
    selectors: &[String],
    services: impl Iterator<Item = (&'a str, &'a str)> + Clone,
) -> Vec<String> {
    let mut expanded = Vec::new();
    for selector in selectors {
        let plain = !selector.starts_with('+') && !selector.contains(['*', '?', '[', '{']);
        let replicas: Vec<String> = if plain {
            services
                .clone()
                .filter(|(name, unit)| name == selector && unit != selector)
                .map(|(_, unit)| unit.to_owned())
                .collect()
        } else {
            Vec::new()
        };
        if replicas.is_empty() {
            expanded.push(selector.clone());
        } else {
            expanded.extend(replicas);
        }
    }
    expanded
}

/// Matches name, glob or `+tag` selectors against `(name, tags)` candidates.
/// Every selector must match something; results keep candidate order. Callers
/// expand service names with [`expand_replicas`] first.
pub(crate) fn match_units(
    selectors: &[String],
    candidates: &[(String, Vec<String>)],
    lane: &str,
) -> Result<Vec<String>, RpcError> {
    let mut chosen = vec![false; candidates.len()];
    for selector in selectors {
        let mut any = false;
        let glob = if selector.starts_with('+') {
            None
        } else {
            Some(
                globset::Glob::new(selector)
                    .map_err(|_| {
                        RpcError::new("invalid_reference", json!({"reference": selector}), 2)
                    })?
                    .compile_matcher(),
            )
        };
        for (index, (name, tags)) in candidates.iter().enumerate() {
            let hit = match (&glob, selector.strip_prefix('+')) {
                (_, Some(tag)) => tags.iter().any(|t| t == tag),
                (Some(glob), None) => glob.is_match(name),
                (None, None) => false,
            };
            if hit {
                chosen[index] = true;
                any = true;
            }
        }
        if !any {
            let mut names: Vec<_> = candidates
                .iter()
                .map(|(name, _)| format!("{lane}:{name}"))
                .collect();
            names.sort();
            return Err(RpcError::new(
                "not_found",
                json!({"reference": selector, "candidates": names}),
                3,
            ));
        }
    }
    Ok(candidates
        .iter()
        .zip(chosen)
        .filter(|(_, chosen)| *chosen)
        .map(|((name, _), _)| name.clone())
        .collect())
}

/// Adds what the start `ctl` brought up to its error: `lane`, `started`, `ran`
/// and `whole_lane`, as in [`devlanes_proto::StartResult`], so `devlanes with`
/// can tear down. `reference` is the lane's canonical reference.
pub(crate) fn with_ownership(mut error: RpcError, reference: &str, ctl: &StartCtl) -> RpcError {
    if !error.data.is_object() {
        error.data = json!({"detail": error.data});
    }
    let brought = ctl.brought();
    let canonical = |units: Vec<String>| -> Vec<String> {
        units.iter().map(|u| format!("{reference}:{u}")).collect()
    };
    if let Some(map) = error.data.as_object_mut() {
        map.entry("lane").or_insert_with(|| json!(reference));
        map.insert("started".into(), json!(canonical(brought.started)));
        map.insert("ran".into(), json!(canonical(brought.ran)));
        map.insert("whole_lane".into(), json!(brought.whole_lane));
    }
    error
}

/// The `Arc<Inner>` behind an [`Engine`], for in-crate tests.
impl Engine {
    /// Subscribes to engine events (tests and in-process clients).
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<devlanes_proto::Event> {
        self.inner.bus.subscribe()
    }

    /// Runs state.db retention now, as of `now_ms` (Unix milliseconds), with the
    /// policy from the user config. The maintenance loop does this hourly.
    pub async fn prune_state_at(
        &self,
        now_ms: i64,
    ) -> Result<devlanes_state::PruneReport, devlanes_state::Error> {
        self.inner.prune_state(now_ms).await
    }
}

/// Requests counted as attempts to use the client environment (decision 7).
/// The variables `devlanes mcp` sets for one command stay out, so no unit
/// inherits them from an older client that still sends them.
#[cfg(unix)]
pub(crate) fn carries_env(context: &Context) -> Option<Arc<crate::model::EnvMap>> {
    context.env.as_ref().map(|env| {
        let mut env = env.clone();
        env.retain(|name, _| !devlanes_proto::CALL_ENV.contains(&name.as_str()));
        Arc::new(env)
    })
}

/// Requests counted as attempts to use the client environment (decision 7).
/// The askpass relay variable of an ssh run and the variables `devlanes mcp`
/// sets for one command stay out, so no unit inherits them from a client, in
/// any spelling.
#[cfg(windows)]
pub(crate) fn carries_env(context: &Context) -> Option<Arc<crate::model::EnvMap>> {
    context.env.as_ref().map(|env| {
        let mut env = env.clone();
        env.retain(|name, _| {
            !std::iter::once(devlanes_proto::remote::ASKPASS_ENV)
                .chain(devlanes_proto::CALL_ENV)
                .any(|own| name.eq_ignore_ascii_case(own))
        });
        Arc::new(env)
    })
}

/// Sets the daemon-wide flag once; true for the first caller.
pub(crate) fn once(flag: &AtomicBool) -> bool {
    !flag.swap(true, Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client environment reaches units without the variables of one
    /// `devlanes mcp` command.
    #[test]
    fn client_environments_lose_the_mcp_call_variables() {
        let context = Context {
            env: Some(
                [
                    ("PATH", "/usr/bin"),
                    ("DEVLANES_JSON_OUT", "/tmp/devlanes-mcp-1.json"),
                    ("DEVLANES_ENV_FROM_LANE", "1"),
                    ("DEVLANES_HOME", "/tmp/dl"),
                ]
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .into(),
            ),
            ..Context::default()
        };
        let env = carries_env(&context).unwrap_or_default();
        let names: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(names, ["DEVLANES_HOME", "PATH"]);
    }

    /// A client environment reaches units without the askpass relay variable.
    #[cfg(windows)]
    #[test]
    fn client_environments_lose_the_askpass_relay() {
        let context = Context {
            env: Some(
                [
                    ("PATH", r"C:\Windows"),
                    ("DEVLANES_ASKPASS_SOCKET", r"\\.\pipe\devlanes-askpass-1-x"),
                    ("devlanes_askpass_socket", r"\\.\pipe\devlanes-askpass-2-x"),
                    ("DEVLANES_HOME", r"C:\dl"),
                ]
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .into(),
            ),
            ..Context::default()
        };
        let env = carries_env(&context).unwrap_or_default();
        let names: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(names, ["DEVLANES_HOME", "PATH"]);
        assert!(carries_env(&Context::default()).is_none());
    }
}

#[cfg(test)]
mod selector_tests {
    use super::*;

    /// Only a configured service's plain name expands, and only when it has replicas.
    #[test]
    fn service_names_expand_to_their_replicas() {
        let services = [
            ("worker", "worker.1"),
            ("worker", "worker.2"),
            ("api", "api"),
        ];
        let cases: &[(&str, &[&str])] = &[
            ("worker", &["worker.1", "worker.2"]),
            ("api", &["api"]),
            // Exec units `job.1` and `job.2` are not in the view.
            ("job", &["job"]),
            ("worker.*", &["worker.*"]),
            ("+worker", &["+worker"]),
            ("worker.2", &["worker.2"]),
            ("missing", &["missing"]),
        ];
        for (selector, expected) in cases {
            let expanded = expand_replicas(&[(*selector).to_owned()], services.iter().copied());
            assert_eq!(expanded, *expected, "selector {selector}");
        }
    }
}
