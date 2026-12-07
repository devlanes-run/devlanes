//! Data shared by daemon and clients; presentation belongs to the clients.

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod release;

/// Changes only when an older peer cannot safely interpret this protocol.
pub const PROTOCOL_VERSION: u32 = 1;

/// Bounds allocation before decoding an untrusted local or tunneled frame.
pub const MAX_FRAME_SIZE: usize = 16 * 1024 * 1024;

/// Negotiation remains decodable even when ordinary request schemas change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hello {
    pub protocol: u32,
    pub version: String,
    pub build_id: String,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub managed_processes: usize,
}

impl Hello {
    /// Uses the build identifier supplied at release time, falling back for local builds.
    pub fn current(managed_processes: usize) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            version: devlanes_version::VERSION.into(),
            build_id: devlanes_version::BUILD_ID.into(),
            features: Vec::new(),
            managed_processes,
        }
    }
}

/// Names a daemon lists in [`Hello::features`].
pub mod features {
    /// `start`, `restart`, `resume` and `wait` given
    /// `"events": true` stream their lanes' `lane.phase` (own starts only, by
    /// `start_id`), `task`, `unit.changed` and `lane.changed` events on the
    /// request itself, all before its response. Older daemons ignore the flag.
    pub const START_EVENTS: &str = "start_events";
    /// The daemon reads [`super::Context::file`]. An older one ignores it and would
    /// act on the cwd's `devlanes.yaml` project instead, so clients refuse to send it.
    pub const PROJECT_FILE: &str = "project_file";
    /// The daemon answers [`super::Method::Reload`] and restarts the whole lane for a
    /// `restart` without units, which an older one refuses as `units_required`.
    pub const RELOAD: &str = "reload";
    /// `status` answers the request's own lane as `here` or `here_error`, for the
    /// command named by its `here_for` param ([`super::Method::Status`]).
    pub const STATUS_HERE: &str = "status_here";
    /// The daemon sends [`super::events::START_ENDED`] for every start.
    pub const START_ENDED: &str = "start_ended";
    /// `start`, `restart` and `reload` with [`super::Selection::accepted`] send
    /// [`super::events::START_ACCEPTED`], and [`super::Method::StartCancel`]
    /// ends a start by its id.
    pub const START_ACCEPTED: &str = "start_accepted";
    /// [`super::Method::Subscribe`] reads `keeps_awake`, which defaults to
    /// `true`. With `false` the subscriber neither holds the daemon past its
    /// idle exit nor keeps the sampler fast. Send it only when the daemon
    /// advertises this feature. An older daemon ignores it and counts every
    /// subscriber.
    pub const QUIET_SUBSCRIBE: &str = "quiet_subscribe";
    /// [`super::Method::Hosts`] reads `all`. With `true` it lists the routes of
    /// every project, whatever the cwd. Send it only when the daemon advertises
    /// this feature. An older daemon ignores it and answers with the cwd's
    /// scope.
    pub const HOSTS_ALL: &str = "hosts_all";
    /// The daemon answers [`super::Method::RemoteLogs`]. A method of its own,
    /// so an older daemon answers `unknown_method` instead of reading a local
    /// unit of the same name.
    pub const REMOTE_LOGS: &str = "remote_logs";
}

/// Attribution is supplied by clients and never inferred by the daemon.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Actor {
    pub kind: ActorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// The daemon stores this classification without applying presentation policy.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    #[default]
    Human,
    Agent,
}

/// Per-request context must not be logged or persisted: it can contain secrets.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Context {
    #[serde(default)]
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub actor: Actor,
    #[serde(default)]
    pub project: Option<String>,
    /// The project of the lane that started the client (`DEVLANES_LANE_PROJECT`). It
    /// applies only without `project` and `file`, when the cwd is in one of that
    /// project's lane folders or in no project. Older daemons ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_project: Option<String>,
    /// Absolute path of a project file given with `--file`; otherwise the nearest
    /// `devlanes.yaml` above the cwd is used. Commands that act on lanes (`start`,
    /// `status`, ...) register the project it names; reads in a project nobody
    /// registered answer `project_not_started`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    #[serde(default)]
    pub lane: Option<String>,
    #[serde(default)]
    pub yes: bool,
    /// Ask the daemon for its diagnostics of this request as
    /// [`events::DIAGNOSTIC`] events: 1 debug, 2 trace, 0 none. Older daemons
    /// ignore it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub verbose: u8,
}

/// Leaves `verbose: 0` out of the wire form.
fn is_zero(value: &u8) -> bool {
    *value == 0
}

/// Stable method names allow clients to distinguish unsupported operations.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Method {
    #[serde(rename = "daemon.status")]
    DaemonStatus,
    #[serde(rename = "daemon.shutdown")]
    DaemonShutdown,
    #[serde(rename = "daemon.reset-state")]
    DaemonResetState,
    /// The daemon's facts for `devlanes doctor`. Params: `{p2p}` (default
    /// false). The answer's `p2p` is present on a daemon that pairs peer to
    /// peer. It holds `report` and its `outlook`, `reason` and
    /// `ports_unknown` (why changing ports could not be told, or null) while
    /// the endpoint is bound, so they are absent after an idle release. It
    /// also holds `clients` (the number of paired clients), `listening`,
    /// `listen_error` and `load_failed`. With `p2p: true` the daemon first
    /// binds the endpoint and waits for its first check of the network,
    /// which contacts the relays and the router. Then it compares what the
    /// relays see of a new IPv4 socket (`report.probed_v4`,
    /// `report.probed_relays`, `report.probe_finished` and
    /// `report.probe_running`). Both steps take 10 s at most. The answer
    /// then adds `checked_now`, and `check_error` when binding failed.
    #[serde(rename = "doctor")]
    Doctor,
    #[serde(rename = "config.check")]
    ConfigCheck,
    /// The lane's project config after `extends`, local files and templates, with
    /// expressions left as `${{ ... }}` text: `{project, lane, files, config}`,
    /// where `files` lists the merged files in merge order.
    #[serde(rename = "config.show")]
    ConfigShow,
    #[serde(rename = "start")]
    Start,
    #[serde(rename = "stop")]
    Stop,
    #[serde(rename = "restart")]
    Restart,
    /// Applies the lane's drift: stops removed units, restarts changed ones and
    /// starts added ones (or restarts the whole lane when infra or ports changed).
    #[serde(rename = "reload")]
    Reload,
    #[serde(rename = "resume")]
    Resume,
    /// Ends the start (or restart) whose [`events::START_ACCEPTED`] named
    /// `start_id` ([`StartCancelParams`]), on any lane; the start answers its
    /// own request with `start_cancelled` and what it brought up. Reply
    /// `{cancelled}`: `false` when no start has that id any more, because it
    /// already answered. Advertised as [`features::START_ACCEPTED`].
    #[serde(rename = "start.cancel")]
    StartCancel,
    /// Lane summaries of the request's scope: a [`Page`] of [`LaneSummary`].
    /// With a `here_for` param (a method name), or without `all`, the reply also
    /// has `here`, the reference of the request's own lane as that method (default
    /// `status`) would resolve it, or `here_error` with the error it would give
    /// (`no_config`, `project_ambiguous`, `project_not_started`, `not_found`,
    /// `lane_required`). Finding `here` registers and claims nothing, so with
    /// `all` the request changes nothing. Advertised as [`features::STATUS_HERE`].
    #[serde(rename = "status")]
    Status,
    #[serde(rename = "lane.list")]
    LaneList,
    #[serde(rename = "lane.new")]
    LaneNew,
    #[serde(rename = "lane.clean")]
    LaneClean,
    /// What `lane.clean` with the same `{lane}` params would do, doing none of
    /// it and needing no `yes` (`lane clean --dry-run`). A method of its own
    /// rather than a flag, so an older daemon answers `unknown_method` instead
    /// of cleaning. Reply `{lane, project, index, branch, path, worktree,
    /// running, tasks, teardown, hooks_skipped, containers, compose_project,
    /// volumes, infra_error, data_dir, logs_bytes, ports}`: `worktree` is
    /// `present` or `missing`; `running` the live units as `{unit, actor}`;
    /// `tasks` the `lane.clean` tasks and `teardown` the `infra.teardown`
    /// entries it would run, as `{name, run}` (teardown adds `container`), with
    /// `run` as the config writes it; `hooks_skipped` why neither runs
    /// (`worktree_missing`, `needs_env` or a config error code), else `null`;
    /// `containers` the lane's own containers as `{name, kind}` (`container` or
    /// `compose`), `compose_project` the lane's Compose project when it has
    /// containers or volumes, `volumes` as `{name, bytes}`; `infra_error` the
    /// message when the containers could not be listed; `data_dir` `{path,
    /// bytes}` or `null` without a lane record; `logs_bytes` the size of the
    /// logs it deletes; `ports` the block it frees as `{start, size}`. Sizes are
    /// `null` when unknown. Optional: `history: true` when the lane's run and
    /// task history goes with it; `shared_infra`, for the project's last lane,
    /// `"stop"` or `{skipped, message}` when what to stop is unknown.
    #[serde(rename = "lane.clean.plan")]
    LaneCleanPlan,
    #[serde(rename = "lane.gc")]
    LaneGc,
    #[serde(rename = "exec")]
    Exec,
    #[serde(rename = "run")]
    Run,
    /// Tasks of the lane's project: `{lane, items, sources}`, with `lane` `null` in
    /// a project nobody started.
    #[serde(rename = "task.list")]
    TaskList,
    /// Profiles of the lane's project: `{lane, items: [ProfileSummary]}`.
    #[serde(rename = "profile.list")]
    ProfileList,
    #[serde(rename = "logs")]
    Logs,
    #[serde(rename = "wait")]
    Wait,
    #[serde(rename = "attach")]
    Attach,
    #[serde(rename = "input")]
    Input,
    #[serde(rename = "resize")]
    Resize,
    /// Makes an attach stream an interactive viewer or an observer again,
    /// without reopening it ([`AttachRoleParams`]). Reply `{interactive}`.
    #[serde(rename = "attach.role")]
    AttachRole,
    #[serde(rename = "infra.up")]
    InfraUp,
    #[serde(rename = "infra.down")]
    InfraDown,
    #[serde(rename = "infra.status")]
    InfraStatus,
    /// Docker logs of one infra container of the lane ([`InfraLogsParams`]):
    /// a [`Page`] of [`LogLine`]s, or with `follow` [`events::LOG`] events
    /// until the client leaves.
    #[serde(rename = "infra.logs")]
    InfraLogs,
    #[serde(rename = "hosts")]
    Hosts,
    #[serde(rename = "env")]
    Env,
    #[serde(rename = "errors")]
    Errors,
    #[serde(rename = "why")]
    Why,
    /// Freezes the context's lane now, whatever its idle timers say. Reply
    /// [`LanePower`] fields `{lane, level}`. Errors: `lane_not_running`,
    /// `lane_busy` (a start, stop or clean in flight, or a service starting or
    /// stopping), `lane_runs_task` (`{units}`, running tasks and exec units),
    /// `lane_keep_awake` (`{units, services}`, with `services` the configured
    /// service names behind `units`), `lane_has_orphans`.
    #[serde(rename = "debug.freeze")]
    DebugFreeze,
    /// Thaws the context's lane and counts as activity: `{lane, thawed}`, where
    /// `thawed` is false when the lane was not throttled or frozen.
    #[serde(rename = "debug.thaw")]
    DebugThaw,
    #[serde(rename = "url")]
    Url,
    /// Reply `{units, lanes, range_ms, system?, daemon?}`, or `{lane, peaks}`
    /// ([`UnitPeak`] each) with `peaks: true`. Unit and lane rows have
    /// `history` rows of `[ts_ms, cpu_percent, memory_bytes]`, plus `windows`
    /// when asked for or past the raw ring.
    ///
    /// Rows cover the request's scope as `status` does (the `--lane`, the `-p`
    /// project, the cwd's project, else every project), or every project with
    /// `all: true`.
    ///
    /// Every unit and lane row also has `series`, the stable key of its
    /// history (unique per row; `null` for a unit of a lane that has no
    /// record yet), `ended` and `removed`. `ended` rows belong to units,
    /// containers and lanes that are not running now; they have no
    /// `cpu_percent` or `memory_bytes` and are sent only while their newest
    /// sample is inside the range, so a client's graphs keep their past. Lane
    /// rows of existing lanes are the exception and always go out. `removed`
    /// rows belong to a lane that no longer exists, whose reference may
    /// already name a new lane.
    ///
    /// `system.history` rows are `[ts_ms, cpu_percent?, available_memory_bytes?,
    /// level?]`, where `level` is the memory pressure at that tick: 0 normal,
    /// 1 warn, 2 critical, `null` when unknown.
    ///
    /// `daemon` is the daemon's own process, sent once it has been sampled:
    /// `{pid, started_at_ms, cpu_percent?, memory_bytes?, peak_cpu_percent?,
    /// peak_memory_bytes?, history, windows?}` with the unit row formats and
    /// peaks since the daemon started. It is never counted in a lane or unit.
    #[serde(rename = "metrics")]
    Metrics,
    #[serde(rename = "subscribe")]
    Subscribe,
    #[serde(rename = "sync.status")]
    SyncStatus,
    /// Client side, for `devlanes remote connect`: keeps a reconnecting link
    /// to a box and mirrors it, streaming `remote.state` events until the
    /// client detaches, or with `background` answering once the first
    /// attempt settled. Any of the params below may add `once?`. With
    /// `once: true`, a link the request opens makes one attempt. If that
    /// attempt fails, the link ends `failed` with the attempt's error. A
    /// sign-in or pairing prompt still waits for an answer. After one
    /// connection the link retries as usual. `once: true` never changes a
    /// link that already exists. A request without `once` turns retrying
    /// back on for a link still on its one attempt.
    ///
    /// Params are `{host, background?, code?}`. To pair with a box peer to
    /// peer first, they are `{p2p_code, name?, background?}`, with a pairing
    /// code ([`remote::P2P_CODE_PREFIX`]). A box paired before keeps the name
    /// it has here, and `name` is ignored. Otherwise the box is kept under
    /// `name`, or under its own host name made safe. A taken host name gets
    /// `-2` to `-9`. The answer has `host` and `paired: {name, kept,
    /// name_ignored, held_by_pairing}`. `kept` is true when an earlier
    /// pairing's name was kept. `name_ignored` is true when a `name` was
    /// given then. `held_by_pairing` is the name the box would have had when
    /// another paired box holds it and this one got a suffix, spelled as
    /// that pairing stores it. It may be this box before its key changed.
    /// Otherwise it is `null`. Without `background`, the first
    /// `remote.state` event has `paired` too.
    ///
    /// Pairing fails with these errors:
    /// - `bad_p2p_code` (`{message}`): the text is not a usable pairing code.
    /// - `box_name_taken` (`{name, taken_by, message, p2p_code_used?}`): the
    ///   name asked for is taken, compared without case. `taken_by` is one
    ///   of `p2p`, `ssh_or_command`, `user_config` and `synced_folder`.
    ///   `p2p_code_used: true` means the box used the pairing code up, so
    ///   pairing again needs a new one. With `synced_folder`, `folder` is
    ///   the path of the folders an earlier box left, as the message prints
    ///   it.
    /// - `pairing_refused` (`{message, retry_after_ms}`): the box refused,
    ///   with its own reason. The wait is at most a day.
    /// - `remote_failed` (`{host, message, pairing: true}`): the box cannot
    ///   be reached. `host` is the name, or `p2p:` and the first 8 hex
    ///   digits of the box's key.
    /// - `not_supported_yet` (`{feature: "peer-to-peer pairing"}`): this
    ///   machine has no peer-to-peer endpoint.
    /// - `bad_request`: `p2p_code` came with `host` or `code`, `name` came
    ///   without `p2p_code`, or `name` is not 1 to 63 letters, digits, `-`
    ///   and `_`, starts with `-` or starts with the pairing code prefix.
    ///
    /// Connecting a box paired peer to peer fails with these errors:
    /// - `box_name_ambiguous` (`{name, paired_name, message}`): `remote.boxes`
    ///   has an entry of that name too, or `host` differs from a paired
    ///   box's name only in case. `name` is the name asked for and
    ///   `paired_name` the paired box's. Such a name is never dialed over
    ///   SSH, with or without a `code`.
    /// - `box_pairing_missing` (`{host, message}`): its pairing is gone.
    /// - `not_supported_yet` (`{feature: "peer-to-peer boxes"}`): this
    ///   machine has no peer-to-peer endpoint.
    /// - `bad_request`: the request has a `code`.
    ///
    /// Its `remote_needs_pairing` has `transport: "p2p"`.
    ///
    /// A `host` that holds a pairing code or most of one (the prefix and 60
    /// base32 characters, or 64 base32 characters in a row), or is longer
    /// than 253 bytes, fails with `bad_p2p_code` before it is dialed or
    /// echoed.
    #[serde(rename = "connect")]
    Connect,
    /// Client side: `{host?, forget?}`, one box or every box, answering
    /// `{disconnected: [host]}`. A throwaway box (paired with `--ephemeral`)
    /// is also forgotten, whether it has a link or is only listed. Its name
    /// goes in `forgotten: [host]`. A box whose synced folders were deleted
    /// goes in `removed_synced: [host]`. A box whose folders were kept goes
    /// in `kept_synced: [{host, reason}]`, `reason` being `name_held` or
    /// `removal_failed`. Each list is absent when empty.
    ///
    /// With `forget: true`, `host` must be a box paired peer to peer, and
    /// its pairing is deleted. Connecting it again then needs a new pairing
    /// code. An ordinary box keeps its synced folders. A `host` that differs
    /// only in case from such a box fails with `box_name_ambiguous`
    /// (`{name, paired_name, message}`). Any other `host` fails with
    /// `box_not_p2p` (`{host, message}`).
    #[serde(rename = "disconnect")]
    Disconnect,
    /// Client side, for `devlanes remote ls` and the TUI: every known box with
    /// its link state, registry and what this machine mirrors of it.
    ///
    /// Each item has `chosen_lanes`, the lanes `remote.use` chose this box
    /// for, mirrored or not. Each `skipped_lanes[]` entry has `lane`, `hosts`
    /// (its hostnames that clash), `box` and `reason`, plus `cause`
    /// (`local_running`, `local_stopped`, `box_chosen` or `box_earlier`),
    /// `winner` (the box whose lane serves the hostnames, null when a lane of
    /// this machine does), `winner_lane` (the lane in use) and `can_use`,
    /// false while a running local lane wins. With cause `local_running` the
    /// entry also has `holds` (`processes` or `containers`), and
    /// `compose_project` and `containers` while the local lane's own
    /// containers hold ports. The reply's top level has
    /// `yielded_local_lanes`, a list of `{lane, winner}`: this machine's
    /// stopped lanes whose hostnames a chosen box lane took.
    ///
    /// A connected box has `ping_ms`, the round trip of the session's latest
    /// ping (one every 10 s), null before the first answer. A connected box
    /// paired peer to peer also has `path`, how its connection runs now:
    /// `{kind, address, scope, relay, rtt_ms}`. `path` is absent while the
    /// connection has no selected path. `kind` is `direct` or `relay`. A direct path has `address`
    /// (the box's IP and port), `scope` (`same_machine`, `local_network`,
    /// `cgnat` or `public`) and `rtt_ms`, and `relay: null`. A relay path,
    /// as after a network change until the connection is made again, has
    /// `relay` (the relay's host) and null for the other three. `ping_ms`
    /// and `rtt_ms` are whole milliseconds rounded down, so `0` means under
    /// 1 ms. Both fields are read when the list is asked for and never sent
    /// in `remote.state` events.
    #[serde(rename = "host.list")]
    HostList,
    /// Client side, for `devlanes remote use` and the TUI: chooses which lane
    /// serves hostnames that several lanes clash on ([`remote::UseParams`]).
    /// A box lane is chosen by `{lane, host}`, and `host: null` gives the
    /// hostnames back to this machine's lane. `host` is required, and a
    /// request without it is a `bad_request`. The choice is kept across
    /// reconnects and restarts until another one replaces it, the box is
    /// disconnected, or a local lane it clashes with starts. The latest
    /// choice wins: choices of other lanes it clashes with are deleted.
    ///
    /// Replies once the routes and listeners lead to the chosen lane:
    /// `{lane, host, previous, mirrored, pending, waits_for,
    /// nothing_to_mirror, replaced}`, where `previous` is the box that served
    /// the hostnames before (null for this machine), `mirrored` whether the
    /// chosen lane serves them now and `replaced` the deleted choices as
    /// `[{lane, host}]`. For `host: null` these are the choices that took the
    /// lane's hostnames. Clients read the reply with
    /// [`remote::UseOutcome::of_reply`].
    ///
    /// A box known here but not connected keeps the choice until it
    /// connects, and a connected box whose lane this machine has not mirrored
    /// yet, such as right after `connect`, until it is: the reply then has
    /// `mirrored: false`, `pending: true`, `waits_for` `connect` or `mirror`
    /// ([`remote::WaitsFor`], null when not pending) and as `previous` the
    /// box that serves the hostnames meanwhile. A daemon from before
    /// `waits_for` leaves it out, and only a box that is not connected made
    /// its choices pending. `nothing_to_mirror` is true when the chosen box
    /// lane has nothing this machine mirrors (no service, container or
    /// external port). The choice is kept, and applies once the lane has
    /// such a unit. A switch emits one `remote.warning` notice with code
    /// `lane_switched`, also a choice that applies later (unless the daemon
    /// restarted meanwhile). Errors, each with a
    /// `message`: `box_unknown`, `lane_not_on_box` (the connected box has no
    /// such lane), `local_lane_running` (a running local lane, named by
    /// `local_lane`, keeps the hostnames or has the same reference. Its
    /// `holds` is `processes` when units run there, or `containers` when
    /// only the lane's own containers that publish a host port do. While
    /// such containers are up, with processes or not, it also has
    /// `compose_project` and the plain `containers` by Docker name, so the
    /// message can name every command that frees the ports) and
    /// `local_lane_unknown` (`host: null` for a lane this machine does not
    /// have). Calls run one at a time, and never during `remote disconnect`.
    #[serde(rename = "remote.use")]
    RemoteUse,
    /// Client side, for `devlanes logs --box` and the TUI: the log of one
    /// service or task of a connected box ([`remote::LogsParams`]). Advertised
    /// as [`features::REMOTE_LOGS`].
    ///
    /// Without `follow` the reply is a [`Page`] of [`LogLine`]s, oldest
    /// first, with `unit` the unit's name. `truncated` means older lines
    /// exist, and `next_cursor` (`before:<unit>#<seq>`) reads them as
    /// `cursor`. A box has at most 8 log streams for this machine, and
    /// followed logs leave one of them to reads. With `follow` the page goes
    /// out as [`events::LOG`] events
    /// (`{unit, line, host, lane}`), then new lines as more of them, until
    /// the client leaves or the box ends the log; the reply is then an empty
    /// page. While following, [`remote::LOGS_STATE_EVENT`]s say what the
    /// stream waits for. Followers of the same unit share one stream from the
    /// box, which survives a reconnect of the box and continues after the
    /// last line it sent.
    ///
    /// Errors, each with `host` and a `message`: `box_unknown`,
    /// `box_not_connected` (`state`, the link's), `box_logs_unsupported`
    /// (`version` and `label` of the box, `null` when unknown),
    /// `box_unit_unknown` (`lane`, `unit`: the box lists no such service or
    /// task to this machine, hidden ones included),
    /// `box_log_streams_full` (`limit`, the logs one box may follow at
    /// once), `remote_failed` (another failure on the box). A follow that already sent lines ends with the same errors.
    #[serde(rename = "remote.logs")]
    RemoteLogs,
    /// Box side, for `devlanes tunnel`: the registry a connected client mirrors,
    /// streamed as [`remote::REGISTRY_SNAPSHOT_EVENT`] and then
    /// [`remote::REGISTRY_CHANGE_EVENT`]s until the request's connection
    /// closes. Params: [`remote::RegistryParams`]. The tunnel's client is
    /// listed by `status` while the request lasts.
    #[serde(rename = "remote.registry")]
    RemoteRegistry,
    /// Box side, for `devlanes tunnel`: stores a connected client's
    /// [`remote::MirrorReport`] with its `status` entry, which `status` shows as
    /// `clients[].mirror` and `url` turns into the URLs that client opens.
    /// Params: [`remote::ReportParams`]. Reply `{stored}`, false when no
    /// client with that id is listed.
    #[serde(rename = "remote.report")]
    RemoteReport,
    /// Box side, for `devlanes daemon pair`. Without params it mints a short
    /// pairing code, valid once for [`remote::PAIRING_CODE_TTL_MS`] and kept
    /// in memory. Reply `{code, expires_at_ms, valid_ms}`. `valid_ms` is how
    /// long the code is valid from the reply, for a countdown that needs no
    /// clock. Error `pairing_paused` with `retry_after_ms` while wrong short
    /// codes refuse every short code. Error `connections_off` while
    /// `remote.allow_connections` is off.
    ///
    /// Params `{p2p_code?, ephemeral?}`, both false by default. With
    /// `p2p_code` it mints a pairing code ([`remote::P2P_CODE_PREFIX`])
    /// instead, valid once for the same time. The box listens for peers
    /// until the pairing code is used or expires. Reply `{p2p_code,
    /// expires_at_ms, valid_ms}`, with no short code. Wrong short codes do
    /// not stop it. `ephemeral` marks the pairing code for a client that
    /// forgets the box once it stays away. Error `p2p_unavailable`
    /// (`{message}`) when the box cannot listen for peers, tell its address
    /// or fit its relay URL in a pairing code, or has no network address.
    /// Error `not_supported_yet` (`{feature}`) from a daemon built without a
    /// peer-to-peer endpoint.
    #[serde(rename = "remote.pair")]
    RemotePair,
    /// Box side, for `devlanes tunnel`: whether a client's remote token is
    /// valid ([`remote::VerifyParams`]). Reply `{paired}`, with `reason`
    /// (`missing` or `invalid`) when not.
    #[serde(rename = "remote.pairing.verify")]
    RemotePairingVerify,
    /// Box side, for `devlanes tunnel`: trades a one-time code for a remote
    /// token ([`remote::ClaimParams`]). Reply `{token}`. Error
    /// `pairing_refused` (`{message, retry_after_ms?}`) for a wrong, expired
    /// or used code, which also invalidates every outstanding code, and while
    /// too many failures refuse every code.
    #[serde(rename = "remote.pairing.claim")]
    RemotePairingClaim,
    /// Box side, for `devlanes daemon clients` and the TUI: paired and
    /// connected clients, connected ones first, then by name, `{items: [{id, name, paired, pairings,
    /// paired_at_ms, last_paired_at_ms, last_seen_ms, connections: [{transport,
    /// address, since_ms, version, mirror}]}], now_ms}`; a client connected without pairing
    /// (`remote.require_pairing: false`) has `paired: false` and no times.
    /// `pairings` counts each token pairing and each key paired peer to
    /// peer. `paired_at_ms` is its first pairing and `last_paired_at_ms` its
    /// newest, which has `last_paired_transport: "p2p"` when it is a key
    /// paired peer to peer; daemons before them send neither. A client with
    /// a key also has `transport: "p2p"` and `key`, the
    /// first 8 hex digits of the key it used last. A connection's
    /// `transport` says how it reached this box: `p2p` for a session paired
    /// peer to peer, `ssh` for a tunnel with `$SSH_CONNECTION`, `command`
    /// for any other; daemons before it send none. A connection paired
    /// peer to peer has `path`, as in [`Method::HostList`] (absent while it
    /// has no selected path), and its `address` is the IP of a direct path.
    /// `now_ms` is the daemon's clock, which the times are measured against.
    /// [`remote::CLIENTS_EVENT`] announces changes.
    #[serde(rename = "remote.clients")]
    RemoteClients,
    /// Box side, for `devlanes daemon revoke`: deletes the pairings of the
    /// client named by `{client}` (its name, its id or a unique start of the
    /// id) and ends its sessions. A client paired peer to peer loses every
    /// pinned key, so the box no longer lets it connect. Reply
    /// `{revoked: [{id, name}], ended}`.
    /// Errors `client_not_found` (`{client, candidates}`) and
    /// `client_ambiguous` (`{client, candidates}`).
    #[serde(rename = "remote.revoke")]
    RemoteRevoke,
    /// Sent by `devlanes setup` and `devlanes setup --remove` after changing the
    /// helper: the daemon drops its sudo backoff and reapplies `/etc/hosts` now.
    #[serde(rename = "hosts.retry")]
    HostsRetry,
    /// Looks for a newer release now ([`release::UpdateCheckParams`]): without
    /// `force` only when the last check is over an hour old. Replies once the
    /// check ended with the newer release as in `daemon.status.update`
    /// ([`release::UpdateInfo`]), or `null` when there is none or checks are off.
    /// Errors `update_failed` (`{title, hint}`) when a forced check cannot
    /// read the registry.
    #[serde(rename = "update.check")]
    UpdateCheck,
    /// Any method name this build does not know, so a request from a newer client
    /// decodes and gets an `unknown_method` answer instead of a dropped connection.
    #[serde(rename = "unknown", other)]
    Unknown,
}

/// Context is deliberately not `Debug` to prevent accidental environment traces.
#[derive(Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: Method,
    #[serde(default)]
    pub params: Value,
    #[serde(default)]
    pub context: Context,
}

/// Structured errors are rendered with wording and hints by the receiving client.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcError {
    pub code: String,
    #[serde(default)]
    pub data: Value,
    pub exit_code: u8,
}

impl RpcError {
    /// Keeps failure details machine-readable without embedding CLI instructions.
    pub fn new(code: impl Into<String>, data: Value, exit_code: u8) -> Self {
        Self {
            code: code.into(),
            data,
            exit_code,
        }
    }
}

/// One terminal response belongs to exactly one request identifier.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(flatten)]
    pub result: Outcome,
}

/// The tagged outcome avoids ambiguous combinations of result and error fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Ok { data: Value },
    Error { error: RpcError },
}

/// Events are sequenced so a subscriber can request a fresh state after a gap.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub event: String,
    #[serde(default)]
    pub data: Value,
}

/// JSON control frames; PTY bytes use a separate binary frame kind.
// Like `devlanes_ipc::Frame`: built and consumed once per message and never stored in
// bulk, so boxing `Request` would add an allocation per request for no memory win.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Serialize)]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
pub enum Control {
    Hello(Hello),
    Request(Request),
    Response(Response),
    Event(Event),
    /// A frame type this build does not know; receivers skip it instead of
    /// closing the connection.
    Unknown,
}

impl<'de> Deserialize<'de> for Control {
    /// `{type, body}` like the derived form, except that an unknown `type` (with any
    /// body) becomes [`Control::Unknown`]; serde's `other` only takes bodiless variants.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        #[derive(Deserialize)]
        struct Raw {
            #[serde(rename = "type")]
            kind: String,
            #[serde(default)]
            body: Value,
        }
        let raw = Raw::deserialize(deserializer)?;
        let body = raw.body;
        Ok(match raw.kind.as_str() {
            "hello" => Self::Hello(serde_json::from_value(body).map_err(D::Error::custom)?),
            "request" => Self::Request(serde_json::from_value(body).map_err(D::Error::custom)?),
            "response" => Self::Response(serde_json::from_value(body).map_err(D::Error::custom)?),
            "event" => Self::Event(serde_json::from_value(body).map_err(D::Error::custom)?),
            _ => Self::Unknown,
        })
    }
}

/// List cursors are opaque to clients and scoped to the requested collection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub truncated: bool,
    pub next_cursor: Option<String>,
}

impl<T> Page<T> {
    /// Marks a collection complete when no backing items were omitted.
    pub fn complete(items: Vec<T>) -> Self {
        Self {
            items,
            truncated: false,
            next_cursor: None,
        }
    }
}

/// Shared selectors and start options, independent of CLI argument syntax.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Selection {
    #[serde(default)]
    pub units: Vec<String>,
    /// Single profile from clients that predate `profiles`; counts as the first entry.
    #[serde(default)]
    pub profile: Option<String>,
    /// Profiles to start together, in the order given (later env wins).
    ///
    /// With neither `units` nor profiles, `start` and `resume` bring back the
    /// services the lane ran and nobody stopped, with its saved profiles (on a
    /// running lane, together with what those profiles select); a lane without
    /// saved services, such as one stopped as a whole, uses its default. To go back to the default anyway, send [`DEFAULT_PROFILE`]: it
    /// selects the config's `default` profile, or every `autostart` service when
    /// the config defines none.
    #[serde(default)]
    pub profiles: Vec<String>,
    /// `--env` values for the processes this request starts. `Some` (also
    /// empty) replaces the values the lane keeps from earlier requests, `None`
    /// keeps them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub mine: bool,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Start every selected service at once, bypassing the start gate for this
    /// request only (`start --all-at-once`).
    #[serde(default)]
    pub all_at_once: bool,
    /// Stream the start's lane events on this request (see [`features::START_EVENTS`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub events: bool,
    /// A short-lived `start` or `stop` (`devlanes with`): the lane's saved
    /// profiles, services and desired state stay as they were, so the next plain
    /// start does not bring back what this request ran.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transient: bool,
    /// The caller runs something against the lane under these profiles
    /// (`devlanes with`). On a lane that is up, the start refuses with
    /// `profile_not_applied` before it changes anything when the lane's profiles
    /// give units other settings than these. Older daemons ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_profile_settings: bool,
    /// Send [`events::START_ACCEPTED`] on this request once the start is
    /// installed, whatever `events` says (`start`, `restart` and `reload`; see
    /// [`features::START_ACCEPTED`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accepted: bool,
}

/// Params of [`Method::StartCancel`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartCancelParams {
    pub start_id: u64,
}

/// Profile name that resets a lane to its default selection (see [`Selection::profiles`]).
pub const DEFAULT_PROFILE: &str = "default";

/// Params of `daemon.shutdown`. Every protocol accepts the method; a daemon
/// from before these fields ignores them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShutdownParams {
    /// A new daemon takes over once this one exits (`daemon restart`); the
    /// [`events::DAEMON_STOPPING`] events say so, so other clients wait for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restart: bool,
}

/// A step of a daemon's shutdown, in the order it runs them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoppingStep {
    /// Closing the links to remote boxes; `total` boxes.
    Remote,
    /// Waking throttled and frozen lanes so their processes can stop; `total` lanes.
    Thaw,
    /// Running the `lane.stop` tasks of an explicit shutdown; `total` tasks.
    Tasks,
    /// Stopping the managed processes; `total` processes in `lanes` lanes, `left` still running.
    Units,
    /// Recording the exits and closing state.db.
    State,
    /// A step of a newer daemon this client does not know.
    #[serde(other)]
    Other,
}

/// How far a [`StoppingStep`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoppingState {
    Started,
    /// Sent while the step runs, each time `left` changes.
    Progress,
    /// The step ended; `elapsed_ms` is how long it took.
    Done,
    /// Nothing to do in this step; clients draw nothing for it.
    Skipped,
    /// A state of a newer daemon this client does not know.
    #[serde(other)]
    Other,
}

/// Payload of [`events::DAEMON_STOPPING`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStopping {
    /// `explicit`, `idle` or `signal`.
    pub reason: String,
    /// A new daemon takes over afterwards ([`ShutdownParams::restart`]).
    #[serde(default)]
    pub restart: bool,
    pub step: StoppingStep,
    pub state: StoppingState,
    /// How many boxes, lanes, tasks or processes the step handles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    /// Of `total`, how many are not finished yet (`units` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<u64>,
    /// The lanes the processes of the `units` step belong to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lanes: Option<u64>,
    /// How long the step took, on `done`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
}

/// One lane a restart starts again: its services that were running and the
/// profiles of its last start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeLane {
    /// `project@index`.
    pub lane: String,
    /// Its services that were starting, queued or up.
    pub units: Vec<String>,
    /// The profiles of its last start, in order.
    pub profiles: Vec<String>,
}

/// What a replacing daemon (`daemon run` with [`REPLACE_ENV`]) starts once it
/// runs: the client that spawned it writes this as one JSON document on the
/// daemon's stdin. The daemon keeps it in memory only, since it carries the
/// restarting client's environment. Deliberately not `Debug`, like
/// [`Context`].
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ResumePlan {
    pub lanes: Vec<ResumeLane>,
    /// The environment of the client that asked for the restart, for these starts.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub actor: Actor,
}

/// Set to the pid of the daemon being replaced in the environment of a
/// `daemon run` that takes over after it exits: that daemon waits for the
/// singleton lock instead of reporting `already-running`. Its stdin carries
/// the [`ResumePlan`] as one line, then [`REPLACE_GO`] once the client asked
/// the old daemon to stop; stdin closing without it abandons the restart.
pub const REPLACE_ENV: &str = "DEVLANES_REPLACE_PID";

/// The readiness step a replacing daemon reports once clients wait for it
/// instead of spawning one: its client asks the old daemon to stop only after
/// reading this step.
pub const REPLACE_STEP: &str = "waiting for the old daemon";

/// The line a restarting client writes on the replacing daemon's stdin, after
/// the plan, right before it asks the old daemon to stop.
pub const REPLACE_GO: &str = "go";

/// Set by `devlanes mcp` for each command it runs: the file that also gets
/// what `--output json` would print.
pub const JSON_OUT_ENV: &str = "DEVLANES_JSON_OUT";

/// Set to `1` by `devlanes mcp` for each command it runs: the command sends
/// no shell environment, so the daemon uses the one the lane already has.
pub const ENV_FROM_LANE_ENV: &str = "DEVLANES_ENV_FROM_LANE";

/// Set to `1` by `devlanes mcp` for the commands its cards poll with: the
/// command never starts the daemon and fails with `daemon_not_running` when
/// none runs.
pub const NO_SPAWN_ENV: &str = "DEVLANES_NO_SPAWN";

/// Variables that belong to the one devlanes process `devlanes mcp` started
/// with them. They never reach an auto-spawned daemon, a client environment
/// sent to the daemon, or the command `with` runs.
pub const CALL_ENV: [&str; 3] = [JSON_OUT_ENV, ENV_FROM_LANE_ENV, NO_SPAWN_ENV];

impl Selection {
    /// Requested profiles: `profile` first, then `profiles`, without repeats and
    /// blank names. Empty means "the lane's saved profiles".
    pub fn profile_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for name in self.profile.iter().chain(&self.profiles) {
            if !name.trim().is_empty() && !names.contains(name) {
                names.push(name.clone());
            }
        }
        names
    }
}

/// Ad-hoc commands are argv to avoid an additional implicit shell interpretation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecParams {
    pub name: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub pty: bool,
}

/// Kind, role and state of an `infra.external` entry's unit: a port devlanes
/// routes and mirrors but does not run anything for.
pub const EXTERNAL_KIND: &str = "external";

/// Existing clients default to terminal-backed units when the field is absent.
fn default_true() -> bool {
    true
}

/// Limits apply before transfer; clients may apply tighter presentation budgets.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LogQuery {
    #[serde(default)]
    pub units: Vec<String>,
    pub tail: Option<usize>,
    /// The first N lines of the selected range, oldest first; not with `tail`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<usize>,
    pub max_bytes: Option<usize>,
    pub cursor: Option<String>,
    pub since: Option<String>,
    pub grep: Option<String>,
    pub level: Option<String>,
    pub around: Option<String>,
    #[serde(default)]
    pub context_lines: usize,
    #[serde(default)]
    pub follow: bool,
    #[serde(default)]
    pub mine: bool,
    /// Also send [`LogLine::styled`]: for a client that shows colors.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub styled: bool,
}

/// `infra.logs` parameters. The daemon reads Docker's logs and stores nothing.
/// Lines carry `unit` = `container`, a `seq` counted per request and Docker's
/// timestamp. A compose service with several replicas merges them, each line
/// prefixed with `<container>-<n> | `.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InfraLogsParams {
    /// A compose service or `infra.containers` name, as in [`ContainerSummary::name`].
    pub container: String,
    /// The last N lines; the daemon defaults to 200.
    #[serde(default)]
    pub tail: Option<usize>,
    /// After the tail, stream new lines as [`events::LOG`] events until the client
    /// disconnects. A container restart does not end it.
    #[serde(default)]
    pub follow: bool,
    /// Also send [`LogLine::styled`].
    #[serde(default)]
    pub styled: bool,
}

/// Persistent log sequence numbers remain useful after reconnect and rotation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogLine {
    pub unit: String,
    pub seq: u64,
    pub timestamp_ms: u64,
    /// The line without terminal escapes; what `grep` and `level` look at.
    pub text: String,
    pub level: Option<String>,
    /// `text` with the unit's SGR color sequences, ending in a reset so nothing
    /// carries into the next line. Sent only when the query asked for it and the
    /// line had colors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub styled: Option<String>,
}

/// Public service state is separate from an OS-specific process handle.
/// States: `idle`, `queued`, `starting`, `ready`, `running`, `failed`, `stopping`,
/// `stopped`, `exited`. `running` is an exec command, task or infra command whose
/// process runs; it has no ready check. `exited` is one of those that ended on its
/// own with 0. `queued` units wait for a start slot; their `reason` has code `queued` with
/// `{position, queued, in_flight, window, hold, memory_need_bytes,
/// available_memory_bytes?, cpu_percent?, memory_pressure?}`; `hold` is
/// `window_full`, `memory_critical` or `memory` (waiting for memory to fit).
///
/// `orphaned`: the process was started by a previous daemon and still runs (its
/// identity verified). It is not supervised: no output, attach or readiness. `pid`,
/// `started_at_ms` (its original start) and `orphaned_since_ms` are set; its lane
/// reads `running`. `stop`, lane stop, `restart` and `lane clean` terminate it;
/// `start` refuses it with `unit_orphaned`. A stop result lists a terminated
/// orphan as `stopped` and keeps `orphaned_since_ms`, so clients can say so.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnitSummary {
    pub name: String,
    pub lane: String,
    pub state: String,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub ports: BTreeMap<String, u16>,
    pub urls: Vec<String>,
    pub actor: Actor,
    pub reason: Option<RpcError>,
    /// `service`, `task`, `exec` or `external` (an `infra.external` entry: a
    /// port devlanes routes but runs nothing for); clients group and filter on it.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Palette name from `devlanes_core::color::unit_color`; clients reserve red
    /// for failures. Absent from older daemons; omitted from JSON when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default)]
    pub started_at_ms: Option<u64>,
    /// When the run ended (Unix ms), with `exit_code`; for "done 3m ago".
    /// Absent while it runs and for units this daemon did not supervise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    /// Filled by the metrics sampler when it has a recent sample for the unit.
    #[serde(default)]
    pub cpu_percent: Option<f64>,
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    /// When this daemon found the process left running by a previous one (Unix
    /// ms); set only for `orphaned` units and orphans a stop just terminated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orphaned_since_ms: Option<u64>,
    /// After the run ended: daemons a task started that were kept running.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_running: Vec<LeftProcess>,
    /// After the run ended: processes that survived the final sweep or still hold
    /// the unit's terminal or output pipe.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escaped: Vec<LeftProcess>,
    /// `services.<name>.name`: what the TUI and human output show instead of
    /// `name`. Everything else (references, selectors, JSON consumers) uses `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// The readiness check of a service run: `started`, `tcp`, `http`, `log` or
    /// `cmd`. With `started` a live process counts as `ready` without any probe,
    /// so human clients show such a unit as `running`; `state` stays `ready`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_check: Option<String>,
    /// The run has a PTY. Pipe units (tasks by default, `pty: false`) have no
    /// terminal, so clients never resize them. Sent only when `false`: absent
    /// means `true`, which is also what a daemon that predates the field meant.
    #[serde(default = "pty_default", skip_serializing_if = "is_true")]
    pub pty: bool,
    /// What the unit is: `service`, `task`, `setup` or `teardown` (an
    /// `infra.setup` or `infra.teardown` entry, listed as kind `task`), `exec`
    /// or `external`. Absent from older daemons; clients then fall back to `kind`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Where the unit is declared in `devlanes.yaml`, counted from 0 within its
    /// list (`services`, `tasks`, `infra.setup`, `infra.teardown`); replicas share
    /// their service's place. Absent for exec units and undeclared names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
    /// `https://<first non-wildcard host>`, with the proxy's HTTPS port unless it
    /// is 443: the URL a browser opens. Also the second entry of `urls`, after the
    /// loopback `http://127.0.0.1:<port>`. Absent without hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    /// `throttled` or `frozen` while the lane is idle; absent when the unit runs
    /// normally. `state` stays `ready`: a frozen unit keeps its ports and the
    /// next request or connection thaws it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<String>,
    /// How the project file changed this unit since it started; `devlanes reload`
    /// applies it. Absent while the unit matches the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift: Option<UnitDrift>,
}

/// A unit's difference from the current project file.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnitDrift {
    /// `changed` (runs, but the file would start it differently), `removed` (runs,
    /// but the file no longer has it) or `added` (the lane's profiles select it now,
    /// and it is not running).
    pub kind: String,
    /// For `changed`: what differs, such as `run`, `cwd`, `ports`, `pty`, `ready`,
    /// `stop`, `files` or `env API_URL`. Environment variables are named, never
    /// their values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
}

/// Older daemons sized every attached unit, so a missing `pty` keeps doing that.
fn pty_default() -> bool {
    true
}

/// Leaves the common case out of the JSON.
fn is_true(value: &bool) -> bool {
    *value
}

impl Default for UnitSummary {
    /// An empty summary; `pty` is `true`, as for a summary without the field.
    fn default() -> Self {
        Self {
            name: String::new(),
            lane: String::new(),
            state: String::new(),
            pid: None,
            exit_code: None,
            ports: BTreeMap::new(),
            urls: Vec::new(),
            actor: Actor::default(),
            reason: None,
            kind: String::new(),
            autostart: false,
            hidden: false,
            tags: Vec::new(),
            color: None,
            started_at_ms: None,
            finished_at_ms: None,
            cpu_percent: None,
            memory_bytes: None,
            orphaned_since_ms: None,
            left_running: Vec::new(),
            escaped: Vec::new(),
            display_name: None,
            ready_check: None,
            pty: true,
            role: None,
            order: None,
            public_url: None,
            power: None,
            drift: None,
        }
    }
}

impl UnitSummary {
    /// The state word for people: `frozen` or `throttled` for an idle unit,
    /// `running` for a `ready` unit whose readiness is only that its process
    /// started, else [`UnitSummary::state`].
    pub fn shown_state(&self) -> &str {
        if self.state == "ready"
            && let Some(power) = self.power.as_deref()
        {
            power
        } else if self.state == "ready" && self.ready_check.as_deref() == Some("started") {
            "running"
        } else {
            &self.state
        }
    }

    /// [`UnitSummary::display_name`] when set, else the unit name.
    pub fn label(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }
}

/// A process that outlived its unit, by pid and process name.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeftProcess {
    pub pid: u32,
    pub command: String,
}

/// Processes one task or setup command left behind (see [`UnitSummary::left_running`]
/// and [`UnitSummary::escaped`]). Listed only when one of them is non-empty.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Leftovers {
    pub unit: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_running: Vec<LeftProcess>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escaped: Vec<LeftProcess>,
}

impl Leftovers {
    /// True when nothing was left behind.
    pub fn is_empty(&self) -> bool {
        self.left_running.is_empty() && self.escaped.is_empty()
    }
}

/// Unit state of a process left running by a previous daemon (see [`UnitSummary`]).
pub const ORPHANED: &str = "orphaned";

/// Canonical lane references can be pasted into a later command.
/// States: `idle`, `starting`, `running`, `failed`, `stopping`, `unassigned`, `no-config`.
/// A lane is `starting` while a start runs its phases or any of its services is
/// starting or queued.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LaneSummary {
    pub reference: String,
    pub project: String,
    pub index: Option<u32>,
    pub branch: Option<String>,
    /// Name of an extra lane on another lane's folder (`lane new`); `None`
    /// for a worktree's own lane, which goes by its branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub path: PathBuf,
    pub state: String,
    /// The project file changed what this lane runs: some unit has a `drift`, or
    /// `infra_changed`. `devlanes reload` applies it.
    pub config_changed: bool,
    /// The file's infra settings differ from the ones the lane last started with;
    /// a reload restarts the whole lane for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub infra_changed: bool,
    pub units: Vec<UnitSummary>,
    /// First entry of `profiles`, for clients that show one profile.
    #[serde(default)]
    pub profile: Option<String>,
    /// Profiles of the lane's last start, in the order given.
    #[serde(default)]
    pub profiles: Vec<String>,
    /// Set when the worktree changed branch and will change lane at its next start.
    #[serde(default)]
    pub moves_to: Option<u32>,
    #[serde(default)]
    pub domain: Option<String>,
    /// `domain`'s HTTPS URL through this machine's proxy, with the port unless
    /// it is 443, as the services' public URLs read. `None` when the lane routes
    /// no hostname, and from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub port_block: Option<(u16, u16)>,
    /// Machine-readable reason for `unassigned`/`no-config` or a start failure.
    #[serde(default)]
    pub reason: Option<RpcError>,
    /// True when the lane's client environment is gone (daemon restart) and a
    /// `start`/`resume` from a shell is required before services can run.
    #[serde(default)]
    pub needs_env: bool,
    /// Started containers of the lane with their host ports; connected clients mirror
    /// the ports of the non-hidden ones.
    #[serde(default)]
    pub containers: Vec<ContainerSummary>,
    /// Conditions that need attention but do not stop the lane, each with a
    /// `message`: `ports_pending` (the edited config needs ports the running
    /// lane's block lacks; they are allocated at its next whole-lane start) and
    /// `host_conflict` (another lane routes the same hostname).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<LaneWarning>,
    /// Set while the lane is throttled or frozen for lack of activity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<LanePower>,
}

/// An idle lane's power level and what it last saw as activity.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LanePower {
    /// `throttled` or `frozen`.
    pub level: String,
    /// When the lane reached `level` (Unix ms).
    pub since_ms: u64,
    /// When the lane last had activity (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_ms: Option<u64>,
    /// What that activity was: `proxy` (a request or WebSocket bytes through the
    /// proxy), `connection` (a new TCP connection to one of the lane's ports),
    /// `cpu`, `command` (a client command) or `stop` (a stop, restart or clean).
    /// Absent when nothing was seen since the daemon started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<String>,
}

/// A container a lane uses (shared or per-lane) and its published host ports.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ContainerSummary {
    pub name: String,
    pub ports: BTreeMap<String, u16>,
    /// Listed in `infra.hidden`: never mirrored to connected clients.
    #[serde(default)]
    pub hidden: bool,
    /// Palette name, as for [`UnitSummary::color`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Shared project infra rather than the lane's own container.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
    /// Latest Docker stats sample, as `docker stats` reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// Container state from the infra provider: `created`, `starting` (running,
    /// health check not passed yet), `running` (no health check), `healthy`,
    /// `unhealthy`, `exited`, `exited <code>`, `oom`, `removed`, `missing` (no
    /// container), or Docker's own word for other states. Of several replicas,
    /// the worst. Absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Proxied URLs from `infra.hosts`, evaluated for this lane; wildcard
    /// hosts are left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<String>,
}

/// Opens a terminal stream. The daemon answers with [`AttachResult`], then sends a
/// screen snapshot followed by live output as binary frames on `stream_id`. Input
/// travels back as binary frames on the same id. An empty binary frame from the
/// daemon means the unit exited and the stream is closed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachParams {
    pub unit: String,
    /// Interactive viewers take terminal size ownership; observers (agents, previews) never resize.
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub columns: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
    /// The viewer keeps its own scrollback: the stream sends
    /// [`events::ATTACH_VIEW`] events instead of terminal bytes, each with the
    /// lines that left the unit's screen and a redraw of the screen. Its
    /// binary frames carry only the empty frame that marks the exit.
    #[serde(default)]
    pub history: bool,
}

/// Switches an attach stream between interactive viewer and observer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachRoleParams {
    pub stream_id: u64,
    pub interactive: bool,
}

/// One redraw of an attach stream opened with [`AttachParams::history`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachView {
    pub stream_id: u64,
    /// Index of the first of `lines` among the lines that left the unit's
    /// screen. It continues the last view's lines unless the viewer fell
    /// behind what the daemon keeps; the first view starts anywhere.
    pub from: u64,
    /// Lines that left the screen since the last view, oldest first.
    pub lines: Vec<ScrolledLine>,
    /// The log's name for the unit, for cursors (`before:<log_unit>#<seq>`)
    /// that read lines older than the stream's first.
    pub log_unit: String,
    /// The log holds the lines above `lines` (or above the screen, when there
    /// are none) below this sequence: `before:<log_unit>#<before_seq>` reads
    /// them. Only a viewer's first view needs it.
    pub before_seq: u64,
    /// The screen's size: the viewer's width, and the rows the unit's
    /// screen takes at that width down to its cursor (the viewer's rows on
    /// the alternate screen). The lines above fill the rest of a taller pane.
    pub columns: u16,
    pub rows: u16,
    /// Terminal bytes that draw the screen: over the last view's screen, or
    /// over any screen when `whole`.
    pub screen: String,
    pub whole: bool,
}

/// A line that left a unit's screen: as drawn (text with SGR colors) and
/// the log sequence it was stored at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrolledLine {
    pub styled: String,
    pub seq: u64,
}

/// Stream ids are unique per connection; closing the connection detaches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachResult {
    pub stream_id: u64,
    pub unit: String,
    pub lane: String,
}

/// Resizes an attached stream; ignored unless the stream is the active interactive viewer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResizeParams {
    pub stream_id: u64,
    pub columns: u16,
    pub rows: u16,
}

/// Task invocation through `devlanes run`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunParams {
    pub task: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub detach: bool,
    /// Present when the client has a terminal for an `interactive: true` task.
    #[serde(default)]
    pub terminal: bool,
}

/// One infra container on a `lane.phase` `progress` event of the infra phase.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhaseContainer {
    /// The compose service or `infra.containers` name.
    pub name: String,
    pub state: ContainerPhase,
    /// Docker's health or state word when it says more than `state`
    /// (`starting`, `unhealthy`, `exited (1)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
}

/// Where an infra container is on its way up.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContainerPhase {
    /// Not created yet, or created and not started.
    Creating,
    /// Started, or restarting, with nothing known about its health yet.
    Starting,
    /// Running while its healthcheck has not passed yet.
    WaitingHealthy,
    /// Healthy, or running without a healthcheck.
    Healthy,
    /// Unhealthy or exited.
    Failed,
    /// A state from a newer daemon.
    #[serde(other)]
    Unknown,
}

/// The entry or task running in a setup or tasks phase, on its `progress` events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhaseStep {
    pub name: String,
    /// 1-based place among the phase's `count` steps.
    pub index: usize,
    pub count: usize,
}

/// Final `start`/`restart`/`resume` result, after every started unit is ready or failed
/// (or the timeout passed). Ownership fields let `devlanes with` stop only what it started.
///
/// A start or restart that fails with an error instead puts `lane`, `started`,
/// `ran` and `whole_lane` into the error's data, with the meaning they have
/// here, so a client can stop what the start brought up.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartResult {
    /// Canonical lane reference, e.g. `acme@2`.
    pub lane: String,
    #[serde(default)]
    pub branch: Option<String>,
    /// Units this request spawned, as canonical `lane:unit` references.
    #[serde(default)]
    pub started: Vec<String>,
    /// Setup entries (`setup.<name>`) and tasks this request ran, failed ones
    /// included, as canonical `lane:unit` references, e.g. `acme@2:setup.vhost`.
    /// One whose command could not start is listed too, since its log says
    /// why. Failures are also in `failures`. A task made only of `steps` that a
    /// stop interrupted before its first step is listed, though it has no log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ran: Vec<String>,
    /// Selected units that were already running and left untouched.
    #[serde(default)]
    pub already_running: Vec<String>,
    /// True when the lane was idle and this request brought it up.
    #[serde(default)]
    pub whole_lane: bool,
    pub ready: bool,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub failures: Vec<UnitFailureData>,
    /// After-services tasks skipped because a service failed.
    #[serde(default)]
    pub skipped_tasks: Vec<String>,
    #[serde(default)]
    pub units: Vec<UnitSummary>,
    /// Advice that did not block the start, as in `lane.warning` events.
    #[serde(default)]
    pub warnings: Vec<LaneWarning>,
    /// The `start_id` of this start's `lane.phase` events; unique per daemon run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_id: Option<u64>,
    /// Tasks and setup commands of this start that left processes behind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leftovers: Vec<Leftovers>,
}

/// Advice about a lane that never blocks it. Code `host_outside_ca`:
/// `{lane, unit, host, permitted, suggestion}` for a routed hostname the
/// devlanes CA's name constraints exclude: HTTPS certificates for it are
/// rejected by clients, plain HTTP still works; `suggestion` is a name under
/// the lane's domain.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LaneWarning {
    pub code: String,
    #[serde(default)]
    pub data: Value,
}

/// A failed unit or task with the data clients need for annotations and hints.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UnitFailureData {
    pub lane: String,
    pub unit: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Last ≤20 ANSI-stripped lines.
    #[serde(default)]
    pub log_tail: Vec<String>,
    #[serde(default)]
    pub reason: Option<RpcError>,
    /// `log_tail` with the unit's colors (see [`LogLine::styled`]), line for
    /// line; empty when no line had any. For clients that show colors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log_tail_styled: Vec<String>,
}

/// Plain and colored forms of log lines, as [`UnitFailureData::log_tail`] and
/// [`UnitFailureData::log_tail_styled`] carry them: the colored list is empty
/// when no line had colors.
pub fn split_styled(lines: Vec<LogLine>) -> (Vec<String>, Vec<String>) {
    let colored = lines.iter().any(|line| line.styled.is_some());
    let styled = if colored {
        lines
            .iter()
            .map(|line| line.styled.clone().unwrap_or_else(|| line.text.clone()))
            .collect()
    } else {
        Vec::new()
    };
    (lines.into_iter().map(|line| line.text).collect(), styled)
}

/// Per-unit usage for the current lane start, for CI summaries. The fields
/// after the peaks are absent from older daemons, which serde reads as `None`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UnitPeak {
    pub unit: String,
    pub peak_memory_bytes: Option<u64>,
    pub peak_cpu_percent: Option<f64>,
    /// Mean of the readings since the lane started, each weighted by the time
    /// since the unit's previous one, so the faster sampling while a client
    /// watches does not skew it; `None` before the first reading.
    pub avg_memory_bytes: Option<u64>,
    pub avg_cpu_percent: Option<f64>,
    /// `UnitSummary.state` of the unit's latest run; `None` for a unit
    /// without one (an orphan, or a unit gone from the lane).
    pub state: Option<String>,
    pub exit_code: Option<i32>,
    pub started_at_ms: Option<u64>,
    /// When the latest run ended (Unix ms); `None` while it runs.
    pub finished_at_ms: Option<u64>,
}

/// Remote operation: the messages a client daemon exchanges with a box's
/// `devlanes tunnel` over the remote mux, and the `remote.registry` feed between
/// that tunnel and its box daemon. Remote is mirroring only: these are sync
/// payloads, registry updates and connection events, never daemon requests,
/// environments or secrets.
pub mod remote {
    use std::path::PathBuf;

    use serde::{Deserialize, Serialize};

    /// Event sent to the CLI attached to `connect` when ssh asks for input, or
    /// the box asks for a pairing code: `{host, prompt, kind:
    /// secret|confirm|notify|code, stream_id}`. A `code` is read like a
    /// `confirm`, shown as typed. The CLI answers with one binary frame on
    /// `stream_id`; an empty frame cancels.
    pub const PROMPT_EVENT: &str = "remote.prompt";

    /// How a client id starts; 64 lowercase hex digits (256 random bits) follow.
    pub const CLIENT_ID_PREFIX: &str = "dl_cid_";
    /// How a remote token starts; 64 lowercase hex digits (256 random bits) follow.
    pub const TOKEN_PREFIX: &str = "dl_rt_";
    /// How long a pairing code from `remote.pair` stays valid: 10 minutes.
    pub const PAIRING_CODE_TTL_MS: u64 = 10 * 60 * 1000;
    /// How a pairing code starts, in either case. Base32 follows, so a
    /// pairing code is always longer than 64 characters.
    pub const P2P_CODE_PREFIX: &str = "dlp1";

    /// Whether `text` holds a pairing code or most of one, a secret that
    /// must not be shown, logged or used as a host: [`P2P_CODE_PREFIX`] in
    /// any case and 60 or more base32 characters (a pairing code, or one cut
    /// or changed on the way), or 64 base32 characters in a row anywhere
    /// (one whose prefix was mistyped). No host name label, box name or user
    /// name in use is that long.
    pub fn holds_p2p_code(text: &str) -> bool {
        holds(text)
    }

    /// Whether `text` is nothing but pairing code text, letters and digits
    /// that [`holds_p2p_code`]: what may be hidden from a person as
    /// `<pairing-code>`. Text with anything else in it, such as a URL or
    /// `KEY=VALUE`, is never pairing code text, so hiding it cannot hide
    /// what a command does.
    pub fn is_p2p_code_text(text: &str) -> bool {
        !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric()) && holds(text)
    }

    /// Characters of the longest pairing code: the prefix and the base32 of
    /// the largest one (the longest relay URL and 8 IPv6 addresses).
    /// `devlanes-transport` checks it against the pairing code layout.
    pub const P2P_CODE_TEXT_MAX: usize = 656;
    /// Bytes of the SHA-256 checksum that ends every pairing code.
    pub const P2P_CODE_CHECKSUM_LEN: usize = 4;

    /// Why text is not a whole pairing code, before its fields are read.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum P2pCodeTextError {
        /// It does not start with [`P2P_CODE_PREFIX`].
        Prefix,
        /// It is longer than [`P2P_CODE_TEXT_MAX`], so it is not decoded.
        TooLong,
        /// It has a character outside the base32 alphabet.
        Base32,
        /// It is too short to hold a checksum.
        Layout,
        /// It is damaged: cut short, so it does not decode to whole bytes,
        /// or mistyped, so its checksum does not match.
        Checksum,
    }

    /// The bytes of a pairing code's fields, once its prefix, base32 and
    /// checksum are right: the one check of whether a pairing code is
    /// whole, shared by `devlanes-transport`, which reads the fields, and
    /// clients, which send a pasted pairing code only once it is whole.
    /// Surrounding whitespace is ignored.
    pub fn p2p_code_fields(text: &str) -> Result<Vec<u8>, P2pCodeTextError> {
        use sha2::{Digest, Sha256};
        let text = text.trim();
        if text.len() > P2P_CODE_TEXT_MAX {
            return Err(P2pCodeTextError::TooLong);
        }
        let body = text
            .get(..P2P_CODE_PREFIX.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(P2P_CODE_PREFIX))
            .and_then(|_| text.get(P2P_CODE_PREFIX.len()..))
            .ok_or(P2pCodeTextError::Prefix)?;
        // A pairing code cut short decodes to a wrong length or stray
        // trailing bits, which is damage like a failed checksum. Only a
        // symbol outside the alphabet is a character it cannot have.
        let mut bytes = data_encoding::BASE32_NOPAD_NOCASE
            .decode(body.as_bytes())
            .map_err(|error| match error.kind {
                data_encoding::DecodeKind::Symbol => P2pCodeTextError::Base32,
                _ => P2pCodeTextError::Checksum,
            })?;
        let split = bytes
            .len()
            .checked_sub(P2P_CODE_CHECKSUM_LEN)
            .ok_or(P2pCodeTextError::Layout)?;
        let checksum = bytes.split_off(split);
        // Not secret: a checksum against typing mistakes needs no constant time.
        if Sha256::digest(&bytes)[..P2P_CODE_CHECKSUM_LEN] != *checksum {
            return Err(P2pCodeTextError::Checksum);
        }
        Ok(bytes)
    }

    /// Whether `text` is a whole pairing code: [`p2p_code_fields`] accepts
    /// it.
    pub fn is_whole_p2p_code(text: &str) -> bool {
        p2p_code_fields(text).is_ok()
    }

    /// Which box a whole pairing code names, for a question to a person:
    /// `p2p:` and the first 8 hex digits of its key, the form the daemon
    /// lists a box by before it has a name. The key is what the pairing
    /// pins. The addresses are left out, since whoever wrote the code chose
    /// them. `None` for text that is not a whole pairing code.
    pub fn p2p_code_box(text: &str) -> Option<String> {
        let fields = p2p_code_fields(text).ok()?;
        // A flags byte, then the key.
        let key = fields.get(1..5)?;
        Some(format!(
            "p2p:{}",
            key.iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        ))
    }

    /// [`holds_p2p_code`].
    fn holds(text: &str) -> bool {
        let base32 = |c: char| matches!(c.to_ascii_lowercase(), 'a'..='z' | '2'..='7');
        let prefixed = text
            .get(..P2P_CODE_PREFIX.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(P2P_CODE_PREFIX))
            && text[P2P_CODE_PREFIX.len()..]
                .chars()
                .take_while(|c| base32(*c))
                .count()
                >= 60;
        prefixed || text.split(|c: char| !base32(c)).any(|run| run.len() >= 64)
    }

    /// Whether `text` is `prefix` followed by 64 lowercase hex digits, the
    /// shape of client ids and remote tokens.
    pub fn is_random_id(text: &str, prefix: &str) -> bool {
        text.strip_prefix(prefix).is_some_and(|hex| {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
    }

    /// The release in a handshake label: `0.5.0` of `devlanes 0.5.0 (linger
    /// off)`. Boxes and clients both send `devlanes <version>`, with notes in
    /// parentheses after it.
    pub fn label_version(label: &str) -> Option<&str> {
        label
            .strip_prefix("devlanes ")
            .and_then(|rest| rest.split_whitespace().next())
    }

    /// Params of `remote.pairing.verify`. Not `Debug`: it holds a token.
    #[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct VerifyParams {
        /// The client's id from its handshake.
        pub id: String,
        /// The client's host name from its handshake.
        #[serde(default)]
        pub name: String,
        /// The remote token the client presented; absent when it sent none.
        #[serde(default)]
        pub token: Option<String>,
        /// The tunnel's `$SSH_CONNECTION`, for the box's log.
        #[serde(default)]
        pub address: Option<String>,
    }

    /// Params of `remote.pairing.claim`. Not `Debug`: it holds a code.
    #[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct ClaimParams {
        /// The client's id from its handshake.
        pub id: String,
        /// The client's host name from its handshake.
        #[serde(default)]
        pub name: String,
        /// The one-time code the client sent.
        pub code: String,
        /// The tunnel's `$SSH_CONNECTION`, for the box's log.
        #[serde(default)]
        pub address: Option<String>,
    }
    /// Params of `remote.use`.
    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct UseParams {
        /// Lane reference, `project@index`.
        pub lane: String,
        /// The box whose lane serves the hostnames, or `None` for this
        /// machine's lane. Required: sent as `null` for this machine, and a
        /// request without it is refused, so a client that forgets it never
        /// gives a box's hostnames back by accident.
        #[serde(deserialize_with = "nullable")]
        pub host: Option<String>,
    }

    /// What a pending `remote.use` choice waits for, as its reply's
    /// `waits_for`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum WaitsFor {
        /// The chosen box to connect.
        Connect,
        /// This machine to mirror the lane of the connected box.
        Mirror,
    }

    /// What a `remote.use` reply says about the chosen lane, read the same
    /// way by every client.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum UseOutcome {
        /// The chosen lane serves the hostnames now.
        Mirrored,
        /// The choice applies once what it waits for happened.
        Pending(WaitsFor),
        /// The chosen box lane has nothing this machine mirrors: no service,
        /// container or external port.
        NothingToMirror,
        /// Chosen, but not serving the hostnames for a reason `remote ls`
        /// shows.
        NotMirrored,
    }

    impl UseOutcome {
        /// Reads a `remote.use` reply. A daemon from before `waits_for` made
        /// only a disconnected box's choice pending, so a pending reply
        /// without it waits for the box to connect. A reply without
        /// `mirrored` counts as mirrored.
        pub fn of_reply(reply: &serde_json::Value) -> Self {
            let flag = |key: &str| reply.get(key).and_then(serde_json::Value::as_bool);
            if flag("pending") == Some(true) {
                let waits_for = reply
                    .get("waits_for")
                    .cloned()
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or(WaitsFor::Connect);
                return Self::Pending(waits_for);
            }
            match (flag("mirrored"), flag("nothing_to_mirror")) {
                (Some(false), Some(true)) => Self::NothingToMirror,
                (Some(false), _) => Self::NotMirrored,
                _ => Self::Mirrored,
            }
        }
    }

    /// Params of `remote.logs`.
    ///
    /// The box applies `tail`, `cursor` and `max_bytes`. `grep`, `level`
    /// and `since` are applied here, over the last 1000 lines the box sends
    /// (or the 1000 before `cursor`), so a filtered page may hold fewer than
    /// `tail` lines and paging back with `next_cursor` finds older matches.
    /// `max_bytes` then keeps the newest matches that fit. A page that
    /// reaches past `since` is not `truncated`. While following, the filters
    /// apply to new lines too.
    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct LogsParams {
        /// The box, as `remote ls` names it.
        pub host: String,
        /// Box lane reference, `project@index`.
        pub lane: String,
        /// The unit's name: a service or a task.
        pub unit: String,
        /// The last N lines (matching lines with a filter), at most 1000.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub tail: Option<usize>,
        /// Byte budget of the page, at most 256 KiB.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_bytes: Option<usize>,
        /// `before:<unit>#<seq>`, a page's `next_cursor`, for older lines.
        /// Any other cursor, and one with `follow`, is a `bad_request`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cursor: Option<String>,
        /// Lines at or after this time, as `logs` takes it (`10m`, a Unix
        /// millisecond time or an RFC 3339 time). `start` sets no bound: a
        /// box lane's start is not known here.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub since: Option<String>,
        /// Only lines whose text matches this regular expression.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub grep: Option<String>,
        /// Only lines of this level or above.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub level: Option<String>,
        /// Stream new lines after the page.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pub follow: bool,
        /// Also send `styled`, the line with its SGR colors.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pub styled: bool,
    }

    /// `{host, lane, unit, state, skipped?}` to a `remote.logs` follower when
    /// its stream changes state: `connecting` (opening it on the box),
    /// `loading` (waiting for its first page), `live` (lines flow) or
    /// `waiting_for_box` (the box is reconnecting; the stream continues after
    /// the last line once it is back). `skipped` is set on a `live` event when
    /// lines were lost, by the box or because this follower read too slowly.
    /// `live` comes before the `log` events of the first page, and the page
    /// a reconnect brings.
    pub const LOGS_STATE_EVENT: &str = "remote.logs.state";

    /// Reads a field that must be present but may be `null`. Serde lets an
    /// `Option` field be left out unless it has a `deserialize_with`.
    fn nullable<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<String>, D::Error> {
        Option::deserialize(deserializer)
    }

    /// `{host, state, ...}` whenever a connection changes state.
    ///
    /// The last event of a throwaway box that was forgotten, after its link
    /// gave up or on `disconnect`, is `stopped` with more fields:
    /// - `forgotten: true`.
    /// - `removed_synced: bool`: its synced folders were deleted.
    /// - `kept_synced: "<reason>"`, only when the folders stayed: `name_held`
    ///   (another box holds the name, so the folders may be its own) or
    ///   `removal_failed` (the deletion failed, and the log has why).
    ///
    /// The `disconnect` answer carries lists under the same names:
    /// `forgotten: [host]`, `removed_synced: [host]` and `kept_synced:
    /// [{host, reason}]`.
    pub const STATE_EVENT: &str = "remote.state";
    /// `{host, code, ...}` for mirroring problems such as a skipped lane or a
    /// busy port. `lane_skipped` carries `lane`, `hosts`, `box`, `local_lanes`
    /// and `cause` (as `host.list`'s `skipped_lanes`), and goes out when a
    /// lane stops being mirrored for another reason than a choice. With
    /// cause `local_running` it also has `holds`, and `compose_project` and
    /// `containers` while the lane's own containers count, as
    /// `local_lane_running` has.
    /// `choice_cleared` carries `lane`, `host` (the box whose choice a local
    /// lane that holds its ports deleted, connected or not), `local_lane` and
    /// `holds`, `containers` when only that lane's containers run, such as
    /// ones that came back after a reboot. `lane_switched` is a notice, not a
    /// problem: `lane`, `to` and `from` (boxes, null for this machine) and
    /// `message`, after `remote.use` moved a lane or a pending choice of it
    /// applied.
    pub const WARNING_EVENT: &str = "remote.warning";
    /// `{host}` on a client daemon, at most a few times a second, when what
    /// `host.list` says about the box changed apart from its link state (which
    /// [`STATE_EVENT`] reports): its registry, mirrored ports, routes or syncs.
    /// Clients fetch `host.list` again.
    pub const MIRROR_EVENT: &str = "remote.mirror.changed";
    /// `{}` on a box daemon when what `remote.clients` lists changed: a client
    /// connected or left, sent a mirror report, paired or was revoked.
    /// Clients fetch `remote.clients` again.
    pub const CLIENTS_EVENT: &str = "remote.clients.changed";

    /// The relay variable devlanes' ssh sets for askpass runs on Windows
    /// (devlanes-transport-ssh's `SOCKET_ENV`). A `devlanes.exe` started under
    /// it with one argument answers as askpass, so neither an auto-spawned
    /// daemon nor a unit takes it from a client's environment.
    #[cfg(windows)]
    pub const ASKPASS_ENV: &str = "DEVLANES_ASKPASS_SOCKET";

    /// Largest synced file. The box skips (and reports) bigger ones before reading
    /// them, and the client refuses bigger file headers.
    pub const MAX_SYNC_FILE: u64 = 256 * 1024 * 1024;

    /// `sync.status` parameters.
    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct SyncStatusParams {
        /// List only the entries a connected client may follow, as
        /// `devlanes tunnel` asks: a hidden service's entries stay on the box.
        #[serde(default)]
        pub for_clients: bool,
    }

    /// A `services.<name>.sync` entry of a running lane, as listed by `sync.status`.
    ///
    /// The client always writes to its own `$DEVLANES_HOME/sync/<host>/<project>/
    /// <lane>/<leaf>`; the box's `to` never travels.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    pub struct SyncEntry {
        /// Canonical lane reference, `project@index`.
        pub lane: String,
        pub project: String,
        pub unit: String,
        /// Position within the service's `sync` list.
        pub index: usize,
        /// Source folder on the box, for display.
        pub from: PathBuf,
        /// Last component of `from`, the destination folder's name.
        pub leaf: String,
        #[serde(default)]
        pub ignore: Vec<String>,
    }

    /// One file the client already holds, so the box sends only what differs.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    pub struct SyncFile {
        /// `/`-separated path below the destination.
        pub path: String,
        pub size: u64,
        /// Permission bits.
        pub mode: u32,
        /// Lowercase hex SHA-256 of the contents; empty when the client could not
        /// read the file, so the box resends or deletes it.
        pub hash: String,
        /// Modification time on the client, kept for its own hash cache.
        #[serde(default)]
        pub mtime_ms: Option<u64>,
    }

    /// Files a client sends per manifest batch on a `follow` stream.
    pub const MANIFEST_BATCH: usize = 2_000;

    /// One batch of the client's manifest, sent as sync input after a `follow`
    /// request. The client ends its manifest with the transport's end-of-input
    /// marker; the box sends files only after it.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    pub struct ManifestBatch {
        pub files: Vec<SyncFile>,
    }

    /// Sync subscription request. The box looks entries up itself and never takes
    /// paths from the client.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(tag = "op", rename_all = "snake_case")]
    pub enum SyncRequest {
        /// Answered with one `entries` manifest, then the stream ends.
        List,
        /// Streams one entry: the client sends [`ManifestBatch`]es and an end
        /// marker, then the box sends what differs and later changes.
        Follow {
            lane: String,
            unit: String,
            index: usize,
            /// The client keeps only a read-only attribute (Windows): the box
            /// compares modes by write access alone, so an executable it
            /// holds as `0o644` is not sent again on every connection. Left
            /// out when false, so the request reads as before, and older
            /// boxes ignore it.
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            read_only_modes: bool,
        },
    }

    /// Manifest messages of a sync stream; file bytes travel as transport chunks.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum SyncManifest {
        /// The answer to [`SyncRequest::List`].
        Entries { entries: Vec<SyncEntry> },
        /// Precedes the chunks of one file.
        File { path: String, mode: u32, size: u64 },
        /// The initial pass finished: the destination matches the source, files the
        /// source lacks included (they arrived as deletions).
        Ready,
    }

    /// A tunnel registered with its box daemon while it serves a client.
    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct RemoteClient {
        pub pid: u32,
        /// `$SSH_CONNECTION` of the tunnel: client address and port, box address and port.
        #[serde(default)]
        pub ssh: Option<String>,
        pub since_ms: u64,
        /// Random id the client machine keeps in its `$DEVLANES_HOME`, the same
        /// across reconnects and restarts; empty when the client sent none.
        #[serde(default)]
        pub id: String,
        /// The client machine's host name; empty when the client sent none.
        #[serde(default)]
        pub name: String,
        /// What the client mirrors of this box, from its latest report; absent
        /// until a client with the `mirror_report` feature sent one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mirror: Option<MirrorReport>,
        /// The client's devlanes version, from its handshake label; absent when
        /// the label names none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub version: Option<String>,
        /// The key of a client paired peer to peer (64 hex digits), set by
        /// the box daemon that serves its session, which reads the
        /// connection's path for `remote.clients` with it. Absent for other
        /// clients, and never in `status`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub peer_key: Option<String>,
    }

    /// Ports a [`MirrorReport`] lists at most; the box keeps the first ones.
    pub const MAX_REPORT_PORTS: usize = 1024;
    /// Skipped lanes and skipped hostnames a [`MirrorReport`] lists at most, each.
    pub const MAX_REPORT_SKIPPED: usize = 256;
    /// Longest text a [`MirrorReport`] keeps per field, in bytes.
    pub const MAX_REPORT_TEXT: usize = 256;

    /// What a client mirrors of one box, sent over the control stream after
    /// its mirror changed (the `mirror_report` feature) and kept by the box in
    /// memory with the client's `status` entry. The box shows it and derives
    /// the URLs that client opens; it never opens anything itself.
    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct MirrorReport {
        /// The name the client connects to the box by: its ssh alias or
        /// `remote.boxes` name, as typed in `devlanes remote connect`.
        #[serde(default)]
        pub alias: String,
        /// The client proxy's HTTPS port; absent when it serves none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub https_port: Option<u16>,
        /// The client also serves the box's own HTTPS port, so URLs the box
        /// generated open there unchanged.
        #[serde(default)]
        pub serves_box_port: bool,
        /// Every box port the client mirrors: of running, non-hidden units.
        #[serde(default)]
        pub ports: Vec<MirroredPort>,
        /// Box lanes the client does not mirror, with why.
        #[serde(default)]
        pub skipped_lanes: Vec<SkippedLane>,
        /// Box hostnames the client does not route: outside the names it
        /// routes to itself, or of a skipped lane.
        #[serde(default)]
        pub skipped_hosts: Vec<String>,
    }

    /// One box port in a [`MirrorReport`].
    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct MirroredPort {
        pub port: u16,
        /// Box lane reference, `project@index`.
        pub lane: String,
        pub unit: String,
        /// `bound` (listening on the client), `in_use` (something else holds
        /// the port there), `local_lane` (a local lane's block has it),
        /// `failed` (the bind failed with nothing holding it) or `unbound`.
        pub state: String,
        /// The loopback address it is bound on there, `127.0.0.1` when that
        /// one is, else `::1`; absent when not bound.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<String>,
        /// What holds the port on the client, for `in_use` (a process or
        /// another box) and `local_lane` (the lane).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub holder: Option<String>,
        /// The client's message when the port is not bound.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message: Option<String>,
    }

    /// A box lane a client does not mirror.
    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct SkippedLane {
        /// Box lane reference, `project@index`.
        pub lane: String,
        pub reason: String,
    }

    impl MirrorReport {
        /// The report within [`MAX_REPORT_PORTS`], [`MAX_REPORT_SKIPPED`] and
        /// [`MAX_REPORT_TEXT`], without control characters: the box keeps
        /// and prints what a client sent, so a client must not be able to
        /// fill its memory or put terminal escapes in its output.
        pub fn bounded(mut self) -> Self {
            self.alias = bounded_text(&self.alias);
            self.ports.truncate(MAX_REPORT_PORTS);
            for port in &mut self.ports {
                port.lane = bounded_text(&port.lane);
                port.unit = bounded_text(&port.unit);
                port.state = bounded_text(&port.state);
                port.address = port.address.as_deref().map(bounded_text);
                port.holder = port.holder.as_deref().map(bounded_text);
                port.message = port.message.as_deref().map(bounded_text);
            }
            self.skipped_lanes.truncate(MAX_REPORT_SKIPPED);
            for lane in &mut self.skipped_lanes {
                lane.lane = bounded_text(&lane.lane);
                lane.reason = bounded_text(&lane.reason);
            }
            self.skipped_hosts.truncate(MAX_REPORT_SKIPPED);
            for host in &mut self.skipped_hosts {
                *host = bounded_text(host);
            }
            self
        }
    }

    /// `text` without control characters, cut on a character boundary to
    /// [`MAX_REPORT_TEXT`] bytes.
    pub fn bounded_text(text: &str) -> String {
        let mut kept = String::new();
        for c in text.chars().filter(|c| !c.is_control()) {
            if kept.len() + c.len_utf8() > MAX_REPORT_TEXT {
                break;
            }
            kept.push(c);
        }
        kept
    }

    /// Params of `remote.report`.
    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct ReportParams {
        /// The client's id, as in its `remote.registry` request.
        pub id: String,
        /// The `client_serial` of that request's snapshots: the report
        /// updates the client's entry only while that request owns it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub serial: Option<u64>,
        pub report: MirrorReport,
    }

    /// Params of `remote.registry`.
    ///
    /// The feed reaches clients of other releases, which reject what they do
    /// not know. A new unit kind, field meaning or event in the feed is sent
    /// only to a client whose `features` names the feature that brought it.
    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct RegistryParams {
        /// The client the tunnel serves, listed by `status` while the request lasts.
        #[serde(default)]
        pub client: Option<RemoteClient>,
        /// Remote protocol features the tunnel and its client both implement.
        #[serde(default)]
        pub features: Vec<String>,
        /// The tunnel requires pairing and the client passed it: the feed
        /// ends with `client_not_paired` when the client has no pairing (any
        /// more) once it is listed, so a revoke while the tunnel checked the
        /// token still ends the session.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pub paired: bool,
    }

    /// First event of `remote.registry`, and again whenever the daemon could not
    /// keep up with its own changes: `{snapshot, client_serial?}`, the whole
    /// registry in the remote protocol's `RegistrySnapshot` shape, replacing
    /// what came before, and the serial of the client's `status` entry, which
    /// its `remote.report`s name ([`ReportParams::serial`]).
    pub const REGISTRY_SNAPSHOT_EVENT: &str = "remote.registry.snapshot";
    /// One registry change after the snapshot: `{change}`, a remote protocol
    /// `RegistryEvent` (`lane_upserted`, `lane_removed`, `unit_upserted`,
    /// `unit_removed`).
    pub const REGISTRY_CHANGE_EVENT: &str = "remote.registry.change";
}

/// Event names. Payloads are JSON objects documented next to each constant.
pub mod events {
    /// `{lane: LaneSummary}` whenever lane state, membership or config status changes.
    pub const LANE_CHANGED: &str = "lane.changed";
    /// `{lane: reference}` after a lane and its records are removed.
    pub const LANE_REMOVED: &str = "lane.removed";
    /// `{unit: UnitSummary}` on every unit state transition.
    pub const UNIT_CHANGED: &str = "unit.changed";
    /// `{lane, phase, state: started|progress|ready|done|failed|skipped, reason?,
    /// start_id?, units?, containers?, step?}` for start pipeline progress.
    /// `start_id` tells concurrent starts of one lane apart; `services:started`
    /// lists in `units` the units this start spawns. `progress` comes while a
    /// phase runs, each time its detail changes: [`super::PhaseContainer`]s during
    /// infra, the running [`super::PhaseStep`] during setup and tasks.
    /// `services:ready` comes once every unit the start brought up is ready, after
    /// a `lane.changed` showing them ready and before `services:done`; a start that
    /// timed out, had a failed unit or brought nothing up sends none, and
    /// `after: services` tasks run only after it.
    pub const PHASE: &str = "lane.phase";
    /// `{lane, start_id}` once per start (and restart) when it ended, whatever
    /// its outcome: after the start's last `lane.changed` and after the lane
    /// stopped counting it. `lane` is the canonical reference.
    pub const START_ENDED: &str = "start.ended";
    /// `{lane, start_id}`, sent only on a request with
    /// [`super::Selection::accepted`] once its start is installed on the lane,
    /// before any event of that start. [`super::Method::StartCancel`] with this
    /// `start_id` ends the start from then on. `lane` is the canonical reference.
    pub const START_ACCEPTED: &str = "start.accepted";
    /// `{lane, task, state, exit_code?, reason?, finished_at_ms?, start_id?,
    /// phase?}` for task runs. `state` is `started`, `skipped`, or how the run
    /// ended in unit state words: `exited`, `failed` (with the unit's `reason`)
    /// or `stopped`. A task a start's `tasks` or `after-services` phase runs
    /// carries that start's `start_id` and the phase, so a client ties its end
    /// to the phase's step; its own `steps` carry neither.
    pub const TASK: &str = "task";
    /// `{unit, line: LogLine}` for followed logs.
    pub const LOG: &str = "log";
    /// [`super::AttachView`], sent only to the attached connection, for a
    /// stream opened with [`super::AttachParams::history`].
    pub const ATTACH_VIEW: &str = "attach.view";
    /// `{lane, unit?}` sent once when a waited-for target is ready or failed.
    pub const RESULT: &str = "result";
    /// Sent instead of dropped events after a subscriber overflowed; clients must re-query.
    pub const RESYNC: &str = "resync";
    /// [`super::DaemonStopping`] for each step of a shutdown, from the moment
    /// it begins; the connection closes once every step is done.
    pub const DAEMON_STOPPING: &str = "daemon.stopping";
    /// `{lane, code, data}` for advice that never blocks a start. Code
    /// `memory_baseline`: `{peak_memory_bytes, available_memory_bytes, units}` when
    /// the units being started usually peak above the memory available now.
    /// Code `windows_drive`: `{lane, path, drive}` inside WSL when the worktree
    /// is on a Windows drive such as `C:\`.
    pub const LANE_WARNING: &str = "lane.warning";
    /// `{lane, level: throttled|frozen}` when an idle lane's processes were
    /// throttled or frozen.
    pub const LANE_IDLE: &str = "lane.idle";
    /// `{lane, from: throttled|frozen, activity}` when a throttled or frozen lane
    /// ran normally again; `activity` is a [`super::LanePower::last_activity`] word
    /// or `stop` when a stop, restart or clean thawed it first.
    pub const LANE_THAWED: &str = "lane.thawed";
    /// `{lane, level, code, message}` when throttling or freezing a lane failed
    /// and was undone; the lane is retried after its next activity.
    pub const LANE_IDLE_FAILED: &str = "lane.idle_failed";
    /// `{stream_id, code, dropped_frames, dropped_bytes}`, sent only to the attached
    /// connection, when its terminal input was discarded. Code `input_overflow`:
    /// the unit was not reading and the oldest queued input was dropped.
    /// Otherwise the stream rejected input (`unknown_stream`, ...) and the rest of
    /// its input is dropped.
    pub const INPUT_DROPPED: &str = "input.dropped";
    /// The daemon's own diagnostics for a request whose context set `verbose`,
    /// sent only on that request, before its response:
    /// `{level, target, message, fields, spans, elapsed_ms}` for a log record,
    /// or `{kind: "span", name, fields, spans, elapsed_ms, duration_ms}` when a
    /// span of the request closes. `level` is `error` ... `trace`; `spans` names
    /// the enclosing spans, outermost first, as `name{field=value ...}`;
    /// `elapsed_ms` counts from the request's arrival. Fields never hold
    /// environment or secret values. `{kind: "dropped", count}` reports records
    /// lost to a slow client.
    pub const DIAGNOSTIC: &str = "diagnostic";
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `remote.use` needs `host`, and `null` means this machine's lane.
    #[test]
    fn remote_use_needs_a_host() -> Result<(), serde_json::Error> {
        let local: remote::UseParams =
            serde_json::from_value(serde_json::json!({"lane": "acme@0", "host": null}))?;
        assert_eq!(local.host, None);
        let chosen: remote::UseParams =
            serde_json::from_value(serde_json::json!({"lane": "acme@0", "host": "fork-b"}))?;
        assert_eq!(chosen.host.as_deref(), Some("fork-b"));
        let missing =
            serde_json::from_value::<remote::UseParams>(serde_json::json!({"lane": "acme@0"}));
        assert!(missing.is_err());
        assert_eq!(
            serde_json::to_value(&local)?,
            serde_json::json!({"lane": "acme@0", "host": null})
        );
        Ok(())
    }

    #[test]
    fn shutdown_method_stays_frozen() -> Result<(), serde_json::Error> {
        assert_eq!(
            serde_json::to_string(&Method::DaemonShutdown)?,
            "\"daemon.shutdown\""
        );
        Ok(())
    }

    #[test]
    fn unknown_methods_and_frames_still_decode() -> Result<(), serde_json::Error> {
        let request: Request = serde_json::from_value(serde_json::json!({
            "id": 7, "method": "lane.teleport", "params": {}
        }))?;
        assert_eq!(request.method, Method::Unknown);
        assert_eq!(request.id, 7, "the id survives, so the answer can name it");
        let frame: Control =
            serde_json::from_value(serde_json::json!({"type": "telemetry", "body": {"x": 1}}))?;
        assert!(matches!(frame, Control::Unknown));
        // Known names are unaffected.
        assert_eq!(
            serde_json::from_value::<Method>(serde_json::json!("daemon.shutdown"))?,
            Method::DaemonShutdown
        );
        Ok(())
    }

    #[test]
    fn hello_accepts_additive_fields() -> Result<(), serde_json::Error> {
        let hello: Hello = serde_json::from_value(serde_json::json!({
            "protocol": 1, "version": "next", "build_id": "hash", "extra": true
        }))?;
        assert_eq!(hello.managed_processes, 0);
        assert!(hello.features.is_empty());
        Ok(())
    }

    /// A mirror report keeps a bounded number of entries, each with bounded
    /// text and no control characters.
    #[test]
    fn mirror_reports_are_bounded() {
        use remote::{
            MAX_REPORT_PORTS, MAX_REPORT_SKIPPED, MAX_REPORT_TEXT, MirrorReport, MirroredPort,
            SkippedLane,
        };
        let port = MirroredPort {
            port: 1,
            lane: "a@0".into(),
            unit: "web\u{1b}[31m".into(),
            state: "in_use".into(),
            address: None,
            holder: Some("x".repeat(MAX_REPORT_TEXT * 2)),
            message: None,
        };
        let report = MirrorReport {
            alias: "box\n".into(),
            ports: vec![port; MAX_REPORT_PORTS + 5],
            skipped_lanes: vec![SkippedLane::default(); MAX_REPORT_SKIPPED + 1],
            skipped_hosts: vec!["h".into(); MAX_REPORT_SKIPPED + 1],
            ..MirrorReport::default()
        }
        .bounded();
        assert_eq!(report.alias, "box");
        assert_eq!(report.ports.len(), MAX_REPORT_PORTS);
        assert_eq!(report.ports[0].unit, "web[31m");
        assert_eq!(
            report.ports[0].holder.as_deref().map(str::len),
            Some(MAX_REPORT_TEXT)
        );
        assert_eq!(report.skipped_lanes.len(), MAX_REPORT_SKIPPED);
        assert_eq!(report.skipped_hosts.len(), MAX_REPORT_SKIPPED);
    }

    #[test]
    /// Old clients send only `profile`; new ones send `profiles`; both merge in order.
    fn selection_profiles_are_additive() -> Result<(), serde_json::Error> {
        let old: Selection = serde_json::from_value(serde_json::json!({"profile": "web"}))?;
        assert_eq!(old.profile_names(), ["web"]);
        let new: Selection = serde_json::from_value(serde_json::json!({
            "profile": "web", "profiles": ["api", "web", " ", "e2e"]
        }))?;
        assert_eq!(new.profile_names(), ["web", "api", "e2e"]);
        assert!(Selection::default().profile_names().is_empty());
        Ok(())
    }
}
