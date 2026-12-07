//! TUI state and the pure update function: messages in, effects out.
//!
//! Nothing here performs I/O, so key handling, event application and resync
//! behavior are tested without a terminal or a daemon.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use devlanes_client::restart::{self, Steps};
use devlanes_proto::{
    ActorKind, AttachResult, Event, LaneSummary, LogLine, LogQuery, Method, ORPHANED, Page,
    RpcError, RunParams, Selection, UnitSummary, events,
    remote::{LogsParams, UseOutcome, WaitsFor},
};
use devlanes_term::{Progress, StartTracker};

pub use crate::start::{StartExit, StartFrame, StartRun};
use ratatui::layout::{Position, Rect};
use serde_json::Value;

use crate::api::{ApiError, Metrics, MetricsQuery, TaskInfo};
use crate::input::{self, InputModes};
use crate::keys::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
pub use crate::monitor::{MonitorId, MonitorRow, MonitorView, SortKey};
use crate::screen::TerminalScreen;
use crate::text;
use crate::theme::Theme;
use crate::tree::{self, Node};
pub use crate::tree::{Row, RowId, Section};
use crate::words::{self, Worded};

/// Smallest terminal that still fits a list, a pane and the help bar.
pub const MIN_WIDTH: u16 = 40;
pub const MIN_HEIGHT: u16 = 8;
/// Longest the TUI waits for a new daemon before it shows the daemon as not
/// answering: the client's per-step bound, twice, so a slow start still
/// shows its steps.
const STARTING_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
/// Notices stay this many one-second ticks; errors stay longer.
const NOTICE_TICKS: u8 = 6;
/// The user config key "don't show this again" in the sponsor notice sets to
/// false.
pub const SPONSOR_NOTICE_KEY: &str = "remote.sponsor_notice";
/// The sponsor notice's choices, in order. The first is selected when the
/// notice opens, so hiding it for good takes a deliberate step.
pub const SPONSOR_CHOICES: [&str; 2] = ["close", "don't show this again"];
/// Seconds a stop and switch keeps asking for the box lane after the daemon
/// answered the stop, while it still counts the local lane as running.
const SWITCH_TICKS: u8 = 30;
const ERROR_TICKS: u8 = 12;
/// Errors kept for the error list (`e`).
const MAX_ERRORS: usize = 50;
/// Lines requested per deep-scrollback page.
const LOG_PAGE: usize = 500;
const WHEEL_LINES: isize = 3;
/// Larger copies are refused: terminals drop OSC 52 writes past roughly this size.
const MAX_COPY_BYTES: usize = 100 * 1024;

/// Where a list row's content starts: column 0 holds the selection marker,
/// then two columns per level. Headers draw their `▾`/`▸` there.
pub fn row_indent(depth: u8) -> u16 {
    1 + 2 * u16::from(depth)
}
const MAX_BACKOFF_MS: u64 = 5000;

/// Two presses on the same row this close together are a double click.
const DOUBLE_CLICK_MS: u128 = 400;

/// Where keys go: watching (keys drive devlanes) or typing (keys go to the
/// unit in the pane).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    List,
    Terminal,
}

/// What the body shows: the selected project, or one of the views that open
/// over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Project,
    Monitor,
    Daemon,
    /// The boxes this machine connects to (`B`).
    Boxes,
}

impl View {
    /// The name a relaunch carries in [`crate::Reopen::view`].
    pub fn name(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Monitor => "monitor",
            Self::Daemon => "daemon",
            Self::Boxes => "boxes",
        }
    }

    /// The view [`View::name`] names; `None` for any other word.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Project, Self::Monitor, Self::Daemon, Self::Boxes]
            .into_iter()
            .find(|view| view.name() == name)
    }
}

/// What the header offers about versions, and what `U` does about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseNotice {
    /// A newer release than this TUI, as the daemon's `update` reports it:
    /// `state` is `available`, `installing`, `ready` or `failed`, and
    /// `breaking` a minor bump. `U` asks, then closes to update.
    Update {
        latest: String,
        state: String,
        breaking: bool,
    },
    /// The daemon runs an older devlanes than this TUI, which is installed
    /// and ready: `U` asks, then closes to restart the daemon into it.
    Ready { version: String },
    /// The daemon runs a newer devlanes than this TUI: `U` closes and runs
    /// the TUI installed now.
    Reload { daemon: String },
}

impl ReleaseNotice {
    /// The header's words: `0.9.1 available · U update`.
    pub fn text(&self, own: &str) -> String {
        match self {
            Self::Update { latest, state, .. } if state == "installing" => {
                format!("{latest} installing…")
            }
            Self::Update { latest, state, .. } if state == "ready" => {
                format!("{latest} ready · U restart")
            }
            Self::Update { state, .. } if state == "failed" => "update failed · U retry".into(),
            Self::Update {
                latest,
                breaking: true,
                ..
            } => format!("{latest} available, breaking · U update"),
            Self::Update { latest, .. } => format!("{latest} available · U update"),
            Self::Ready { version } => format!("{version} ready · U restart"),
            Self::Reload { daemon } => format!("daemon {daemon}, TUI {own} · U reload"),
        }
    }
}

/// What a click on a top-bar, lane-bar or footer item does. Rendering records
/// these with the rectangles it drew, so hit tests match the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    Project(String),
    /// A lane chip: the lane's status.
    Lane(String),
    /// The start in the top bar, or the list's title: the lane's status.
    StartLane(String),
    /// The problem counter in the top bar.
    FirstProblem,
    /// The error in the top bar: the error list.
    Errors,
    /// A key hint: the click presses the key.
    Key(KeyCode, KeyModifiers),
    /// A monitor table row.
    MonitorRow(MonitorId),
}

/// The text filter on the list (`/`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub text: String,
    /// Keys go to the filter until Enter or Esc.
    pub editing: bool,
}

/// What `task.list` said for a lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tasks {
    Loading,
    Loaded(Vec<TaskInfo>),
    /// An older daemon, or a lane without config: units of kind task only.
    Unavailable,
}

/// One phase of a lane's start, as `lane.phase` events report it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhaseStep {
    pub phase: String,
    /// `started`, `progress`, `done`, `failed` or `skipped`.
    pub state: String,
    pub detail: Option<String>,
    /// Ticks (seconds) since the phase started, or how long it took.
    pub seconds: u64,
}

/// The phases of a lane's latest start, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LanePhases {
    pub start_id: Option<u64>,
    pub steps: Vec<PhaseStep>,
    /// Ticks since the start began.
    pub seconds: u64,
    /// Starts of the lane that have not ended, by `start_id`, each with when
    /// this TUI saw its first `lane.phase` event. Filled only from a daemon
    /// that sends `start.ended`; several starts of one lane can run at once.
    pub running: BTreeMap<u64, web_time::Instant>,
}

/// Lines of the daemon log kept client-side.
const MAX_DAEMON_LOG: usize = 2000;
/// Daemon facts refresh every this many one-second ticks while the tab is visible.
const DAEMON_REFRESH_TICKS: u8 = 3;
/// What the daemon page asks `metrics` for, for the daemon's `usage` fact:
/// it reads only the newest values, so a minute of history is enough, where
/// the monitor's query sends every unit's whole graph range.
const DAEMON_PAGE_METRICS: MetricsQuery = MetricsQuery {
    range_ms: 60_000,
    points: 0,
};
/// Doctor refreshes this often while the daemon view is closed, for its badge.
const DOCTOR_BACKGROUND_TICKS: u8 = 60;
/// `remote.clients` refreshes this often while the boxes view is open, for
/// last seen times; [`devlanes_proto::remote::CLIENTS_EVENT`] covers the rest.
const CLIENTS_REFRESH_TICKS: u8 = 15;

/// The daemon tab: facts, doctor data, the log tail and in-flight actions.
#[derive(Debug, Default)]
pub struct DaemonView {
    /// `daemon.status` (version, pid, uptime, socket, managed processes).
    pub status: Option<Value>,
    /// `doctor` facts; the UI words them as checks.
    pub doctor: Option<Value>,
    pub log: VecDeque<String>,
    /// `log` parsed, again only when lines arrive: a wheel tick, a mouse
    /// move or a frame reads these instead of parsing up to
    /// [`MAX_DAEMON_LOG`] lines each time.
    entries: Arc<Vec<crate::daemonlog::Entry>>,
    /// The entries `entries` shows for the filters they were last asked
    /// with; new lines clear it.
    shown: RefCell<Option<(crate::daemonlog::Filters, Arc<Vec<crate::daemonlog::Shown>>)>>,
    pub log_position: crate::logfile::LogPosition,
    /// Why the log cannot be read, shown in place of the tail.
    pub log_error: Option<String>,
    /// Shown entries scrolled up from the newest.
    pub scroll: usize,
    /// Not following the file: arriving lines leave the view where it is.
    pub paused: bool,
    /// Lines that arrived while paused, for the title.
    pub new_lines: usize,
    /// Level floor, text filter and folding of the log.
    pub filters: crate::daemonlog::Filters,
    /// Keys go to the text filter until Enter or Esc.
    pub filter_editing: bool,
    /// `i`: every check, not only the problems.
    pub all_checks: bool,
    /// Copy mode on the log, over the shown entries.
    pub copy: Option<LogCopy>,
    /// Where a left button press in the log was, until its release.
    press: Option<crate::daemonlog::LogPos>,
    /// The box that scroll and copy keys act on; Tab switches it.
    pub focus: DaemonBox,
    /// Rows of the checks box scrolled off its top.
    pub checks_scroll: usize,
    /// Copy mode on the checks box, over its checks. At most one of this and
    /// `copy` is set.
    pub checks_copy: Option<LogCopy>,
    /// Where a left button press in the checks box was, until its release.
    checks_press: Option<crate::daemonlog::LogPos>,
    /// `lane.gc` is in flight.
    pub collecting: bool,
    /// Facts and log failures repeat every refresh; only a change is reported.
    last_error: Option<String>,
    ticks: u8,
    /// Ticks until the next background doctor refresh.
    background: u8,
}

/// A box of the daemon page that takes the scroll and copy keys, top to
/// bottom.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DaemonBox {
    Checks,
    #[default]
    Log,
}

/// The boxes view's clients of this machine: what `remote.clients` said and
/// the client `x` revokes.
#[derive(Debug, Default)]
pub struct ClientsView {
    /// The last answer; `None` before the first one, from daemons without
    /// `remote.clients` and after this TUI stopped the daemon.
    pub list: Option<crate::clients::Clients>,
    /// Index of the selected client in `list`.
    pub selected: usize,
    /// Seconds since `list` arrived, which its times count on from.
    pub age: u64,
    /// A fetch is in flight; another trigger only sets `again`.
    fetching: bool,
    again: bool,
    /// Failures repeat on every fetch; only a change is reported.
    last_error: Option<String>,
    ticks: u8,
}

impl ClientsView {
    /// The selected client, when the box lists any.
    pub fn current(&self) -> Option<&crate::clients::Client> {
        self.list.as_ref()?.items.get(self.selected)
    }

    /// How many clients the list holds.
    pub fn count(&self) -> usize {
        self.list.as_ref().map_or(0, |list| list.items.len())
    }

    /// The daemon's clock now: its `now_ms` plus the seconds since it answered.
    pub fn now_ms(&self) -> Option<u64> {
        self.list
            .as_ref()?
            .now_ms
            .map(|now| now.saturating_add(self.age * 1000))
    }
}

/// The cursor and selection of copy mode on the daemon log, a cell of the
/// log as drawn, like copy mode in a unit's pane. Entries index the shown
/// entries (0 is the oldest); in the checks box they index the checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogCopy {
    pub cursor: crate::daemonlog::LogPos,
    /// Where `v` started the selection.
    pub anchor: Option<crate::daemonlog::LogPos>,
}

impl LogCopy {
    /// The selection, first to last cell inclusive; the cursor alone before `v`.
    pub fn range(self) -> (crate::daemonlog::LogPos, crate::daemonlog::LogPos) {
        let anchor = self.anchor.unwrap_or(self.cursor);
        (anchor.min(self.cursor), anchor.max(self.cursor))
    }

    /// What `y` copies: the selection, or the cursor's whole line before `v`.
    pub fn copied(self) -> (crate::daemonlog::LogPos, crate::daemonlog::LogPos) {
        if self.anchor.is_some() {
            return self.range();
        }
        let line = |column| crate::daemonlog::LogPos {
            column,
            ..self.cursor
        };
        (line(0), line(usize::MAX))
    }
}

impl DaemonView {
    /// Managed processes from the last status, when known.
    pub fn managed_processes(&self) -> Option<u64> {
        self.status
            .as_ref()?
            .get("managed_processes")
            .and_then(Value::as_u64)
    }
}

/// Daemon connection as seen by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    Connecting,
    Online,
    Reconnecting { attempt: u32 },
}

/// How the daemon stands for the user. Anything but `Online` puts the
/// unavailable screen in place of the body; [`App::daemon_moved`] makes
/// every change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DaemonState {
    #[default]
    Online,
    /// Shutting down: this TUI's own S or R, or a `daemon.stopping` event
    /// of a stop someone else asked for.
    Stopping { restart: bool, steps: Steps },
    /// The old daemon is gone and a new one is on its way (a restart, or
    /// `s`), until the subscription opens on it.
    Starting { restart: bool, steps: Steps },
    /// Stopped on purpose, or a restart or start that failed; the steps say
    /// how it went.
    Stopped { steps: Steps },
    /// Gone without a word for at least one tick; the TUI keeps retrying.
    Unreachable,
    /// It runs devlanes `version`, which speaks an older protocol than this
    /// TUI: `U` updates it, `R` restarts it from the installed binary.
    Outdated { version: String },
}

impl DaemonState {
    /// The color of the logo and the header's brand word.
    pub fn logo(&self) -> crate::steps::LogoState {
        use crate::steps::LogoState;
        match self {
            Self::Online => LogoState::Online,
            Self::Stopping { .. } | Self::Starting { .. } => LogoState::Busy,
            Self::Stopped { .. } | Self::Unreachable | Self::Outdated { .. } => LogoState::Down,
        }
    }

    /// The steps the unavailable screen lists; none while online, unreachable
    /// or outdated.
    pub fn steps(&self) -> Option<&Steps> {
        match self {
            Self::Stopping { steps, .. }
            | Self::Starting { steps, .. }
            | Self::Stopped { steps } => Some(steps),
            Self::Online | Self::Unreachable | Self::Outdated { .. } => None,
        }
    }

    /// The state in a few words after `daemon` (`restarting`), for the header
    /// and the tab title; `None` while online.
    pub fn words(&self) -> Option<&'static str> {
        Some(match self {
            Self::Online => return None,
            Self::Stopping { restart: true, .. } | Self::Starting { restart: true, .. } => {
                "restarting"
            }
            Self::Stopping { .. } => "stopping",
            Self::Starting { .. } => "starting",
            Self::Stopped { .. } => "stopped",
            Self::Unreachable => "not answering",
            Self::Outdated { .. } => "outdated",
        })
    }
}

/// What moves [`DaemonState`]; [`App::daemon_moved`] decides where to.
#[derive(Debug)]
enum Cause {
    /// This TUI confirmed R (`restart`) or S.
    Asked { restart: bool },
    /// `s` on the unavailable screen.
    Start,
    /// A report of this TUI's own stop or restart, or a `daemon.stopping` event.
    Progress(restart::Progress),
    /// The subscription or a request found the daemon gone.
    Lost,
    /// A daemon on an older protocol answered, running this version.
    Outdated(String),
    /// A second passed.
    Tick,
    /// The subscription is open again.
    Subscribed,
    /// This TUI's stop is done.
    StopDone,
    /// This TUI's restart or start is done: the new daemon answers.
    Answered,
    /// This TUI's stop, restart or start failed, in words.
    Failed(String),
}

/// The selected row and the lane it is in. The lane also decides the project
/// tab and the lane chip that show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    pub lane: String,
    pub row: RowId,
}

impl Selected {
    /// The whole-lane row of `lane`.
    pub fn lane(lane: &str) -> Self {
        Self {
            lane: lane.into(),
            row: RowId::WholeLane,
        }
    }

    /// The row of unit `unit` in `lane`.
    pub fn unit(lane: &str, unit: &str) -> Self {
        Self {
            lane: lane.into(),
            row: RowId::Unit(unit.into()),
        }
    }
}

/// The header message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// One cleaned line; the header clips it to its width.
    pub text: String,
    pub error: bool,
}

/// The lane or unit an error belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    Lane(String),
    Unit { lane: String, unit: String },
}

/// One reported failure, kept in the error list and on its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorEntry {
    /// The operation, such as `start acme@1:portal`.
    pub what: String,
    pub target: Option<Target>,
    pub worded: Worded,
    /// The target's daemon state when the error arrived; the row badge stays
    /// until the target becomes healthy from a different state.
    pub state: Option<String>,
}

impl ErrorEntry {
    /// The operation's verb for row badges (`start failed`).
    pub fn verb(&self) -> &str {
        self.what.split(' ').next().unwrap_or("action")
    }

    /// The whole error as plain lines, as the error list shows and copies it:
    /// the headline, every detail line, then the failed command and the hint.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![format!("{} failed: {}", self.what, self.worded.summary)];
        lines.extend(self.worded.detail.iter().cloned());
        if let Some(command) = &self.worded.command {
            lines.push(format!("command: {command}"));
        }
        if let Some(hint) = &self.worded.hint {
            lines.push(format!("run: {hint}"));
        }
        lines
    }
}

/// The error list (`e`, or a click on the header's error): one error at a
/// time, in full.
#[derive(Debug, Default)]
pub struct ErrorsDialog {
    /// Into [`App::errors`], 0 the newest.
    pub index: usize,
    /// Wrapped lines scrolled past at the top.
    pub scroll: usize,
    /// The furthest `scroll` that still fills the box, as last drawn; only
    /// the renderer knows the wrapped length.
    pub max_scroll: std::cell::Cell<usize>,
}

/// Modal prompts; while one is open it receives every key.
#[derive(Debug)]
pub enum Dialog {
    /// `y` confirms; `Enter` too unless `strict` (the daemon's stop and restart).
    Confirm {
        /// The action as a noun, in the border: `clean`, `revoke`.
        title: &'static str,
        /// The question, in bold at the top: `Clean main (acme@2)?`.
        prompt: String,
        /// What will happen, one sentence per entry.
        detail: Vec<String>,
        /// The verb for the key hint (`y restart`).
        action: &'static str,
        strict: bool,
        effect: Box<Effect>,
    },
    /// Profiles to start the lane with; space toggles, enter starts.
    Profiles {
        lane: String,
        state: ProfilesState,
    },
    Help,
    /// The Esc menu (`crate::menu`).
    Menu(crate::menu::Menu),
    /// The options page of the Esc menu (`crate::settings`).
    Settings(Box<crate::settings::Settings>),
    /// q while lanes of the project run: keep them, stop them or stay.
    Quit(QuitDialog),
    /// `T` on the daemon page: the log's targets to show.
    Targets(TargetPicker),
    /// The first launch in a home (`crate::welcome`).
    Welcome(crate::welcome::Welcome),
    /// The release highlights since the version seen before (`crate::whats_new`).
    WhatsNew(crate::whats_new::WhatsNewDialog),
    /// Every error this TUI kept, one at a time in full.
    Errors(ErrorsDialog),
    /// `n` or Enter in the boxes view: a new connection, then the attached
    /// `connect` with its prompts.
    Connect(Box<crate::connect::ConnectDialog>),
    /// `p` in the boxes view: a pairing code for another machine, and the
    /// short one on `s`.
    Pair(Box<crate::connect::PairDialog>),
}

/// The `T` picker: every target of the kept log lines with its count and
/// whether it is checked; none checked shows them all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetPicker {
    pub items: Vec<(String, usize, bool)>,
    pub index: usize,
}

/// What quitting does with running lanes: `tui.on_quit` from the user config.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OnQuit {
    #[default]
    Ask,
    Keep,
    Stop,
}

impl OnQuit {
    /// The config word; anything else asks.
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("keep") => Self::Keep,
            Some("stop") => Self::Stop,
            _ => Self::Ask,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Keep => "keep",
            Self::Stop => "stop",
        }
    }
}

/// The quit dialog: the running lanes it would stop, the highlighted choice
/// and the "remember this choice" box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuitDialog {
    pub lanes: Vec<String>,
    /// [`QUIT_CHOICES`] index.
    pub index: usize,
    pub remember: bool,
}

/// The quit dialog's choices, in order.
pub const QUIT_CHOICES: [&str; 3] = [
    "Close the TUI; lanes keep running",
    "Close and stop the running lanes",
    "Cancel",
];

/// The profile picker while `profile.list` loads and after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfilesState {
    Loading,
    /// The daemon does not know `profile.list`.
    Unsupported,
    Ready {
        items: Vec<ProfileChoice>,
        index: usize,
    },
}

/// One row of the profile picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileChoice {
    pub profile: crate::api::ProfileInfo,
    pub checked: bool,
}

/// What the terminal pane shows for an attached unit.
#[derive(Debug)]
pub enum PaneMode {
    Live,
    Copy(CopyState),
}

/// Keyboard selection over the visible grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyState {
    pub cursor: (u16, u16),
    pub anchor: Option<(u16, u16)>,
}

/// Attach stream lifecycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachState {
    Opening,
    Live,
    Closed,
    Failed(Worded),
}

/// The one unit parsed client-side.
pub struct Attached {
    pub generation: u64,
    pub lane: String,
    pub unit: String,
    pub state: AttachState,
    pub screen: TerminalScreen,
    pub mode: PaneMode,
    /// Interactive streams own the unit's PTY size. Browsing attaches as an
    /// observer so moving through the list never resizes anyone's terminal.
    pub interactive: bool,
    /// The frame drawn while a container's stream, reopened after a resize,
    /// waits for its redraw at the new size: the last one before it, so the
    /// pane never goes through a locally cut grid or a blank one. A unit's
    /// stream redraws in place and keeps its screen until the redraw comes.
    pub held: Option<vt100::Screen>,
    /// `unit` names an infra container and the screen shows its Docker logs:
    /// nothing to type into and no stored history behind the scrollback.
    pub container: bool,
    /// `unit` runs on a box and the screen shows its log as `remote.logs`
    /// sends it: read-only, with older pages read from the box.
    pub remote: Option<BoxLog>,
}

/// Where a box unit's log comes from: box `host` and its lane `lane`
/// (`acme@1`), as `remote.logs` names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxLog {
    pub host: String,
    pub lane: String,
}

impl Attached {
    /// The screen the pane shows and keys are encoded for: the held frame
    /// while there is one, else the live grid.
    pub fn shown(&self) -> &vt100::Screen {
        self.held.as_ref().unwrap_or_else(|| self.screen.screen())
    }
}

/// The PTY is never made smaller than this, whatever the pane size.
pub const MIN_PTY: (u16, u16) = (20, 5);
/// A resize settles this long before the stream is reopened for a fresh screen.
const RESIZE_SETTLE_MS: u64 = 200;
/// Lines of a container's Docker log shown when it is selected; older ones
/// stay with Docker (`docker logs`). Half the pane's scrollback.
const CONTAINER_TAIL: usize = 1000;

/// Inputs to [`App::update`].
#[derive(Debug)]
pub enum Msg {
    /// [`Effect::QuitWith`] is done. With an `error` (a stop or the config
    /// write failed) the TUI stays open to show it.
    QuitReady {
        error: Option<String>,
    },
    Key(KeyEvent),
    /// A key that came as part of a paste, as on Windows, where a paste is
    /// key presses ([`crate::keys::in_paste`]): text for the field that
    /// takes typing, and nothing else, so a pasted pairing code never runs key
    /// bindings or confirms a dialog.
    PastedKey(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    /// A frame of the start this TUI was opened for (`devlanes start`).
    Start(StartFrame),
    /// Outer terminal size.
    Resize(u16, u16),
    /// One second passed.
    Tick,
    /// The terminal gained (`true`) or lost focus.
    Focus(bool),
    /// The lanes the daemon resolved for the TUI's directory and the CLI's
    /// `-p`, `--file` or `--lane`, and the one it answered as the directory's own
    /// ([`crate::api::DaemonApi::home_scope`]).
    Home(crate::api::Home),
    Status(Result<Vec<LaneSummary>, ApiError>),
    /// The subscription is open; the features its daemon advertised.
    Subscribed(Result<Vec<String>, ApiError>),
    Event(Event),
    /// The subscription ended, with the reason when there is one.
    EventsEnded(Option<ApiError>),
    Reconnect,
    AttachOpened {
        generation: u64,
        result: Result<AttachResult, ApiError>,
    },
    /// [`Effect::FollowContainer`] got its stream, or why not. Its lines then
    /// arrive as [`Msg::AttachOutput`], its end as [`Msg::AttachClosed`].
    ContainerLogsOpened {
        generation: u64,
        result: Result<(), ApiError>,
    },
    /// A line of the box unit's log [`Effect::FollowBoxLogs`] follows. Its
    /// failure arrives as [`Msg::StreamError`], its end as [`Msg::AttachClosed`].
    BoxLogLine {
        generation: u64,
        line: LogLine,
    },
    /// What that follow waits for: `connecting`, `loading`, `live` or
    /// `waiting_for_box` (`remote.logs.state`).
    BoxLogsState {
        generation: u64,
        state: String,
    },
    AttachOutput {
        generation: u64,
        bytes: Vec<u8>,
    },
    /// A redraw of a unit's stream: the lines that left its screen and the
    /// screen's changed rows.
    AttachView {
        generation: u64,
        view: Box<devlanes_proto::AttachView>,
    },
    AttachClosed {
        generation: u64,
    },
    /// The pause after the last resize is over.
    ResizeSettled {
        token: u64,
    },
    /// Input or the stream itself failed on an open attach; it closes next.
    StreamError {
        generation: u64,
        error: ApiError,
    },
    /// The daemon refused to resize an open attach; the stream goes on.
    ResizeRefused {
        generation: u64,
        error: ApiError,
    },
    /// The daemon refused [`Effect::AttachRole`], as one without
    /// `attach.role` does; the stream goes on in its old role.
    RoleRefused {
        generation: u64,
        error: ApiError,
    },
    /// [`Effect::Control`] is done. `action` is that effect's id and `units`
    /// the references its selection named: only the local `queued` this
    /// action set on those units ends with this answer.
    ActionDone {
        action: u64,
        label: String,
        target: Target,
        units: Vec<String>,
        result: Result<Value, ApiError>,
    },
    RunDone {
        lane: String,
        task: String,
        result: Result<Value, ApiError>,
    },
    /// A page of a unit's log older than what its pane keeps.
    Logs {
        generation: u64,
        result: Result<Page<LogLine>, ApiError>,
    },
    Metrics(Result<Metrics, ApiError>),
    /// A local helper (URL opener, terminal launcher, clipboard, input queue) failed.
    Failed {
        what: String,
        message: String,
    },
    CleanDone {
        lane: String,
        result: Result<Value, ApiError>,
    },
    GcDone(Result<Value, ApiError>),
    DaemonInfo {
        status: Result<Value, ApiError>,
        doctor: Result<Value, ApiError>,
    },
    /// New lines of the daemon's log file, or why it cannot be read.
    DaemonLog(Result<crate::logfile::LogChunk, String>),
    /// A step of this TUI's own stop or restart, as it happens.
    DaemonStep(restart::Progress),
    DaemonStopped(Result<Value, ApiError>),
    /// The new daemon's status after a restart, with the lanes it starts
    /// again as `resuming`.
    DaemonRestarted(Result<Value, ApiError>),
    DaemonStarted(Result<Value, ApiError>),
    /// How devlanes was installed, and the notices held back: dismissed
    /// dialogs (the welcome) and notices shown in the last day.
    Notices {
        method: devlanes_update::InstallMethod,
        dismissed: Vec<String>,
    },
    /// The version the install's entry runs now, for a reload
    /// ([`Effect::CheckReload`]); `None` when it did not answer.
    ReloadChecked(Option<String>),
    /// What `update.check` answered: the newer release, or `null`.
    ReleaseChecked(Result<Value, ApiError>),
    /// The setup steps missing that only this side can see
    /// ([`crate::api::DaemonApi::setup_missing`]), and the daemon's steps
    /// setup cannot run here.
    SetupMissing(devlanes_client::setup::LocalSetup),
    Profiles {
        lane: String,
        result: Result<crate::api::ProfileList, ApiError>,
    },
    Tasks {
        lane: String,
        result: Result<Vec<TaskInfo>, ApiError>,
    },
    /// `host.list`: the boxes and what they mirror here.
    Boxes(Result<Value, ApiError>),
    /// `remote.clients`: the clients of this machine as a box.
    Clients(Result<Value, ApiError>),
    /// [`Effect::RevokeClient`] is done.
    Revoked {
        name: String,
        result: Result<Value, ApiError>,
    },
    /// An event of the `connect` [`Effect::Connect`] opened: a link state, a
    /// warning or a prompt.
    ConnectEvent {
        generation: u64,
        event: Event,
    },
    /// That `connect` ended, or could not start.
    ConnectDone {
        generation: u64,
        result: Result<Value, ApiError>,
    },
    /// [`Effect::SaveBoxCommand`] is done; the error is in words.
    BoxSaved {
        generation: u64,
        result: Result<(), String>,
    },
    /// [`Effect::LoadBoxCommands`]: each box's command in config.yaml.
    BoxCommands(std::collections::BTreeMap<String, Vec<String>>),
    /// [`Effect::Disconnect`] is done.
    Disconnected {
        host: String,
        result: Result<Value, ApiError>,
    },
    /// [`Effect::Forget`] is done.
    Forgotten {
        host: String,
        result: Result<Value, ApiError>,
    },
    /// [`Effect::Pair`] is done.
    Paired {
        generation: u64,
        result: Result<Value, ApiError>,
    },
    /// [`Effect::MintShortCode`] is done.
    ShortCodeMinted {
        generation: u64,
        result: Result<Value, ApiError>,
    },
    /// [`Effect::UseLane`] is done.
    LaneUsed {
        lane: String,
        host: Option<String>,
        result: Result<Value, ApiError>,
    },
    /// A spinner frame passed; sent only while something spins.
    Spin,
    /// config.yaml as read for the options page.
    Settings(crate::settings::Reply),
}

/// Side effects the runtime performs; results come back as [`Msg`].
#[derive(Debug)]
pub enum Effect {
    /// Writes `tui.on_quit` when `remember` is set, stops `stop`'s lanes,
    /// then sends [`Msg::QuitReady`]. Quitting waits for it, so the stops
    /// reach the daemon before the process ends.
    QuitWith {
        stop: Vec<String>,
        remember: Option<OnQuit>,
    },
    Refresh,
    Subscribe,
    /// A desktop notification, asked for only while the terminal is not
    /// focused; the runtime drops it where notifications are off and when
    /// the last one is too recent.
    Notify {
        title: String,
        body: String,
    },
    ScheduleReconnect {
        after_ms: u64,
    },
    Attach {
        generation: u64,
        lane: String,
        unit: String,
        columns: u16,
        rows: u16,
        interactive: bool,
    },
    /// Follows the Docker logs of infra container `container` as seen from
    /// `lane`, replacing any attached stream: its last `tail` lines, then new
    /// ones, written into the pane like a unit's output.
    FollowContainer {
        generation: u64,
        lane: String,
        container: String,
        tail: usize,
    },
    /// Follows the log of a box's service or task through `remote.logs`
    /// (`params` has `follow`), replacing any attached stream: its last lines,
    /// then new ones, each as [`Msg::BoxLogLine`].
    FollowBoxLogs {
        generation: u64,
        params: LogsParams,
    },
    /// Reads a page of a box unit's log older than what its pane keeps
    /// (`params` has a `before:` cursor), answered with [`Msg::Logs`].
    FetchBoxLogs {
        generation: u64,
        params: LogsParams,
    },
    /// Sends [`Msg::ResizeSettled`] with `token` after a short pause.
    SettleResize {
        token: u64,
        after_ms: u64,
    },
    Detach,
    Input(Vec<u8>),
    ResizePty {
        columns: u16,
        rows: u16,
    },
    /// Makes the attached stream the unit's interactive viewer (it types and
    /// owns the size), or an observer again, without reopening it.
    AttachRole(bool),
    /// A start, stop, restart or reload, answered with [`Msg::ActionDone`].
    Control {
        /// Unique per effect, increasing; the answer carries it back so it
        /// only ends the local `queued` this action set.
        action: u64,
        method: Method,
        lane: String,
        selection: Selection,
        label: String,
        target: Target,
    },
    Run {
        lane: String,
        params: RunParams,
        /// The user confirmed a task whose config asks first.
        yes: bool,
    },
    /// `task.list` for one lane.
    FetchTasks {
        lane: String,
    },
    /// `host.list`, answered with [`Msg::Boxes`].
    FetchBoxes,
    /// `remote.clients`, answered with [`Msg::Clients`].
    FetchClients,
    /// `remote.revoke` for the client with id `id`, answered with
    /// [`Msg::Revoked`]; only produced by a confirmed dialog.
    RevokeClient {
        id: String,
        name: String,
    },
    /// `connect` for `host` with `once` on its own connection, attached
    /// until [`Effect::ConnectDetach`] or another `Connect`; its events come
    /// back as [`Msg::ConnectEvent`], its end as [`Msg::ConnectDone`].
    Connect {
        generation: u64,
        host: String,
    },
    /// `connect` with `p2p_code`, `name` and `once`, attached and answered
    /// as [`Effect::Connect`] is; the box's name comes with its first state.
    ConnectP2pCode {
        generation: u64,
        p2p_code: crate::connect::P2pCodeText,
        name: Option<String>,
    },
    /// The answer to the prompt on `stream_id` of the attached `connect`.
    ConnectAnswer {
        stream_id: u64,
        answer: crate::connect::Answer,
    },
    /// Drops the attached `connect`; the connection stays in the daemon.
    ConnectDetach,
    /// Reads `remote.boxes` of config.yaml, answered with
    /// [`Msg::BoxCommands`]; a file that cannot be read has none.
    LoadBoxCommands,
    /// Writes `remote.boxes.<host>.command` to config.yaml, answered with
    /// [`Msg::BoxSaved`].
    SaveBoxCommand {
        generation: u64,
        host: String,
        command: Vec<String>,
    },
    /// `disconnect` for `host`, answered with [`Msg::Disconnected`]; only
    /// produced by a confirmed dialog.
    Disconnect {
        host: String,
    },
    /// `disconnect` with `forget` for `host`, answered with
    /// [`Msg::Forgotten`]; only produced by a confirmed dialog.
    Forget {
        host: String,
    },
    /// `remote.pair` for a pairing code for the pairing modal `generation`,
    /// answered with [`Msg::Paired`].
    Pair {
        generation: u64,
    },
    /// `remote.pair` for a short pairing code for the pairing modal
    /// `generation`, answered with [`Msg::ShortCodeMinted`].
    MintShortCode {
        generation: u64,
    },
    /// `remote.use` for lane `lane` (`acme@0`) of box `host`, or of this
    /// machine when `host` is `None`, answered with [`Msg::LaneUsed`].
    UseLane {
        lane: String,
        host: Option<String>,
    },
    /// Reads a page of a unit's log older than what its pane keeps,
    /// answered with [`Msg::Logs`].
    FetchLogs {
        generation: u64,
        lane: String,
        query: LogQuery,
    },
    /// Samples over the monitor's range.
    FetchMetrics(MetricsQuery),
    OpenUrl(String),
    Copy(String),
    /// Sends `yes`; only produced by a confirmed dialog.
    CleanLane {
        lane: String,
    },
    /// Sends `yes`; only produced by a confirmed dialog.
    LaneGc,
    FetchDaemon,
    /// Finds how devlanes was installed and which release notices were dismissed.
    LoadNotices,
    /// Has the daemon look for a newer release, unless it did within the hour.
    CheckRelease,
    /// Asks which setup steps only this side can see are missing, answered
    /// with [`Msg::SetupMissing`].
    CheckSetup,
    /// Remembers that the notice `key` was dismissed.
    DismissNotice(String),
    /// Records the notice `key` as shown now, so it waits a day.
    NoticeShown(String),
    /// Asks which version the install's entry runs, answered with
    /// [`Msg::ReloadChecked`].
    CheckReload,
    ReadDaemonLog {
        from: crate::logfile::LogPosition,
    },
    /// Sends `yes`; only produced by a confirmed dialog.
    StopDaemon,
    /// Sends `yes`; only produced by a confirmed dialog.
    RestartDaemon,
    StartDaemon,
    FetchProfiles {
        lane: String,
    },
    /// Reads or edits config.yaml for the options page.
    Settings(crate::settings::Request),
    Quit,
    /// Closes the TUI for the binary to act on `reason` ([`App::exit`]).
    Exit(crate::ExitReason),
}

/// Screen regions shared by rendering, mouse hit-testing and PTY sizing: the
/// top bar, the lane bar, the list and pane boxes, the footer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Areas {
    /// Row 0: devlanes, project tabs, messages, the view buttons.
    pub header: Rect,
    /// Row 1 in the project view when the project has several lanes.
    pub lane_bar: Option<Rect>,
    /// The list's box, its title in the top border, and its rows inside.
    pub list_box: Option<Rect>,
    pub list: Option<Rect>,
    /// The pane's box; the unit's name and state are its title.
    pub pane_box: Rect,
    /// The pane's content: the unit's terminal or the details.
    pub pane_inner: Rect,
    /// Everything between the header and the footer, for the monitor and daemon views.
    pub body: Rect,
    pub footer: Rect,
}

/// Splits the screen, or `None` when it is below the minimum size.
pub fn areas(width: u16, height: u16, zoom: bool) -> Option<Areas> {
    areas_with(width, height, zoom, true)
}

/// [`areas`] with the lane bar only when `lane_bar`.
pub fn areas_with(width: u16, height: u16, zoom: bool, lane_bar: bool) -> Option<Areas> {
    if width < MIN_WIDTH || height < MIN_HEIGHT {
        return None;
    }
    let header = Rect::new(0, 0, width, 1);
    let footer = Rect::new(0, height - 1, width, 1);
    let bottom = height - 1;
    let body = Rect::new(0, 1, width, bottom - 1);
    // A project with one lane has nothing to switch to: no lane bar.
    let lane_bar = lane_bar.then(|| Rect::new(0, 1, width, 1));
    // Two boxes under the lane bar, as the navigation.md mockups draw them.
    let top = 1 + u16::from(lane_bar.is_some());
    let panel_height = bottom - top;
    let inner = |rect: Rect| Rect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2);
    let (list_box, pane_x) = if zoom {
        (None, 0)
    } else {
        // 48 columns from 120 wide up, as in the mockups; the pane gets the rest.
        let list_width = (width * 2 / 5).clamp(30, 48);
        (
            Some(Rect::new(0, top, list_width, panel_height)),
            list_width,
        )
    };
    let pane_box = Rect::new(pane_x, top, width - pane_x, panel_height);
    let pane = inner(pane_box);
    Some(Areas {
        header,
        lane_bar,
        list_box,
        list: list_box.map(inner),
        pane_box,
        // One column of margin inside the border, as a terminal window has.
        pane_inner: Rect::new(pane.x + 1, pane.y, pane.width - 1, pane.height),
        body,
        footer,
    })
}

/// The part of the boxes view the selection is in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BoxPart {
    /// The boxes this machine connects to.
    #[default]
    Hosts,
    /// The clients of this machine as a box.
    Clients,
}

/// What the TUI knows of the boxes this machine connects to, and of the
/// machines that connect to this one.
#[derive(Debug, Default)]
pub struct BoxesView {
    /// `host.list` as last fetched.
    pub hosts: Vec<crate::boxes::BoxHost>,
    /// The connected boxes' lanes, read-only, as the list draws them. They
    /// join the tab of this machine's project of the same name, after its
    /// lanes in [`App::all_lanes`].
    pub lanes: Vec<crate::boxes::BoxLane>,
    /// This machine's stopped lanes whose hostnames a chosen box lane took.
    pub yielded: Vec<crate::boxes::YieldedLane>,
    /// Seconds since `hosts` arrived, so a retry countdown can count down.
    pub age: u64,
    /// The clients of this machine as a box (`remote.clients`).
    pub clients: ClientsView,
    /// Where the selection is: a box, or a client.
    pub part: BoxPart,
    /// Index of the selected box in `hosts`.
    pub host: usize,
    /// The selected row of that box's `skipped_lanes`, `None` while the box
    /// itself is selected.
    pub lane: Option<usize>,
    /// Each box's table row in the last frame, with its index, for clicks.
    pub host_blocks: RefCell<Vec<(Rect, usize)>>,
    /// The boxes' and the clients' boxes in the last frame, borders included.
    pub hosts_box: std::cell::Cell<Rect>,
    pub clients_box: std::cell::Cell<Rect>,
    /// The client rows in the last frame and the index of the client on the
    /// first one, for clicks.
    pub clients_rows: std::cell::Cell<(Rect, usize)>,
    /// A fetch is in flight; another trigger only sets `again`.
    fetching: bool,
    again: bool,
    /// Failures repeat on every fetch; only a change is reported.
    last_error: Option<String>,
    ticks: u8,
    /// The newest [`Effect::Connect`]; older ones' messages are stale.
    connects: u64,
    /// The newest pairing modal; answers for an older one are dropped.
    pairs: u64,
}

impl BoxesView {
    /// The selected box, while the selection is on the boxes.
    pub fn selected_host(&self) -> Option<&crate::boxes::BoxHost> {
        if self.part != BoxPart::Hosts {
            return None;
        }
        self.hosts
            .get(self.host.min(self.hosts.len().saturating_sub(1)))
    }

    /// The selected skipped lane row and its box, while one is selected.
    pub fn selected_skipped(&self) -> Option<(&crate::boxes::BoxHost, &crate::boxes::SkippedLane)> {
        let host = self.selected_host()?;
        Some((host, host.skipped_lanes.get(self.lane?)?))
    }

    /// The selected client, while the selection is on the clients.
    pub fn selected_client(&self) -> Option<&crate::clients::Client> {
        if self.part != BoxPart::Clients {
            return None;
        }
        self.clients.current()
    }
}

/// A lane this machine does not mirror, drawn grey: a box lane the daemon
/// skipped, or one of this machine's stopped lanes whose hostnames a chosen
/// box lane took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grey {
    /// The lane's reference where it runs, on the box or here: `acme@0`.
    pub lane: String,
    /// The box it runs on. `None` for this machine's lane.
    pub host: Option<String>,
    /// The box whose lane serves the hostnames. `None` when this machine's
    /// lane does.
    pub winner: Option<String>,
    /// The reference of the lane that serves them, on `winner` or here. It
    /// is `lane` unless another project's lane clashes on a hostname.
    /// `yielded_local_lanes` names no lane, so for this machine's lane it
    /// comes from the winner's routes.
    pub serving: String,
    /// `m` can make it the one in use: false while this machine's lane runs,
    /// and on daemons without `remote.use`.
    pub can_use: bool,
    /// `local_running`, `local_stopped`, `box_chosen` or `box_earlier`.
    /// `None` from daemons without `remote.use`.
    pub cause: Option<String>,
    /// For `local_running`, what of this machine's lane keeps running:
    /// `processes`, which a stop ends, or only `containers`, which no
    /// devlanes command stops alone.
    pub holds: Option<String>,
    /// The commands that stop that lane's own containers, when they count
    /// for either `holds`. Empty otherwise.
    pub containers: Vec<String>,
    /// The daemon's words, for daemons that send no `cause`.
    pub reason: String,
}

impl Grey {
    /// Whether `m` does something: switches to it, or for a box lane this
    /// machine's running lane keeps out, stops that lane first. With only
    /// containers up, it asks the daemon, whose answer names the command
    /// that stops them.
    pub fn switchable(&self) -> bool {
        self.can_use || (self.cause.as_deref() == Some("local_running") && self.host.is_some())
    }

    /// Whether only this machine's lane's own containers keep it running.
    pub fn held_by_containers(&self) -> bool {
        self.cause.as_deref() == Some("local_running")
            && self.holds.as_deref() == Some("containers")
    }
}

/// All TUI state.
pub struct App {
    pub lanes: Vec<LaneSummary>,
    /// Connected boxes and their read-only lanes (`host.list`).
    pub boxes: BoxesView,
    pub loaded: bool,
    /// The selected row; its lane is the lane shown and its project the tab.
    pub selected: Option<Selected>,
    pub focus: Focus,
    pub view: View,
    pub zoom: bool,
    pub filter: Option<Filter>,
    pub theme: Theme,
    /// Advances on every spinner frame.
    pub spin: u64,
    /// Rectangles of clickable chrome, written by the last render.
    pub hits: RefCell<Vec<(Rect, Click)>>,
    /// `task.list` per lane.
    pub tasks: HashMap<String, Tasks>,
    /// The phases of each lane's latest start.
    pub phases: HashMap<String, LanePhases>,
    /// The row selected last in each lane, restored when it shows again.
    remembered: HashMap<String, RowId>,
    /// The lane shown last in each project.
    project_lane: HashMap<String, String>,
    /// Folds the user made, per lane.
    folds: HashMap<String, HashMap<RowId, bool>>,
    /// Groups folded to make the lane fit the first time it showed.
    auto_folds: HashMap<String, HashSet<RowId>>,
    /// The last press in the list, for double clicks.
    last_click: Option<(web_time::Instant, RowId)>,
    /// Where a press in the pane began: a release there types, a drag selects.
    pane_press: Option<(u16, u16)>,
    /// The open dialog's box, written by the last render.
    pub dialog_area: RefCell<Option<Rect>>,
    /// The sponsor address in the open dialog, written by the last render:
    /// a click there opens it.
    pub sponsor_link: RefCell<Option<Rect>>,
    /// [`Msg::Home`]: the TUI opens on one of its lanes.
    home: crate::api::Home,
    pub connection: Connection,
    /// How the daemon stands for the user, on top of the connection.
    pub daemon_state: DaemonState,
    /// When [`DaemonState::Starting`] began, to give up on a new daemon that
    /// never answers.
    starting_since: Option<web_time::Instant>,
    /// The time step rows count from; `None` is the real clock. Tests and
    /// the screens example pin it so drawn times do not change.
    pub clock: Option<web_time::Instant>,
    /// The guards against a paste that arrives as key presses.
    pub paste: PasteGuard,
    pub dialog: Option<Dialog>,
    pub attached: Option<Attached>,
    /// The latest `metrics` reply; `None` until one arrives or after an error.
    pub metrics: Option<Metrics>,
    pub monitor: MonitorView,
    /// The monitor graphs' finished columns and sticky scales.
    pub graphs: crate::graph::Columns,
    /// Seconds the widest monitor graph showed in the last frame (one per
    /// column); the next `metrics` call asks for that much history.
    pub monitor_seconds: std::cell::Cell<usize>,
    /// Rows the monitor table showed in the last frame, so keys keep the
    /// selection in view and the wheel stops at the last row.
    pub monitor_table_rows: std::cell::Cell<usize>,
    /// Rows the daemon log box showed in the last frame, as drawn.
    pub daemon_log_view: std::cell::Cell<crate::daemonlog::LogView>,
    /// The checks box's rows in the last frame, without the facts above them
    /// below 100 columns; `max_scroll` counts rows, not checks.
    pub daemon_checks_view: std::cell::Cell<crate::daemonlog::LogView>,
    /// The whole box the checks are drawn in, borders and facts included,
    /// where the wheel and a press go to the checks.
    pub daemon_checks_box: std::cell::Cell<ratatui::layout::Rect>,
    pub list_offset: usize,
    pub notice: Option<Notice>,
    /// The row of a box lane whose key did nothing, and the line the pane
    /// shows on why and what to run on the box; it goes with the notice.
    pub refusal: Option<(Selected, String)>,
    /// Recent errors, newest first.
    pub errors: VecDeque<ErrorEntry>,
    pub daemon: DaemonView,
    pub size: (u16, u16),
    /// How devlanes was installed (`None` until known) and the notices held
    /// back: dismissed ones (the welcome) and those shown in the last day.
    pub release: (Option<devlanes_update::InstallMethod>, Vec<String>),
    /// Why the TUI closed, when the binary has something to do before it
    /// opens again; `None` for a plain quit.
    pub exit: Option<crate::ExitReason>,
    /// The lane a relaunch opens on, until the first selection.
    reopen_lane: Option<String>,
    /// The setup steps missing that only this side can see; `None` until
    /// the check answered.
    setup_missing: Option<devlanes_client::setup::LocalSetup>,
    /// The setup prompt showed in this session; it shows once.
    setup_offered: bool,
    /// The notice key of the setup prompt on screen (`setup:<steps>`),
    /// recorded as shown when it is turned down.
    setup_key: Option<String>,
    /// A reload waits for the installed version ([`Effect::CheckReload`]),
    /// with the daemon on a newer protocol that ended the connection, if
    /// that is why.
    reload_pending: Option<Option<devlanes_proto::Hello>>,
    /// The installed devlanes was not newer than this TUI, so a daemon on a
    /// newer protocol is a plain loss from then on.
    reload_refused: bool,
    /// The notes the release highlights come from ([`crate::Options::whats_new`]).
    pub whats_new: Option<devlanes_update::notes::WhatsNew>,
    /// The release highlights open by themselves once the welcome is gone.
    pub whats_new_pending: bool,
    /// Lanes whose task list was fetched again after their config changed.
    tasks_refreshed: HashSet<String>,
    /// Lanes with a clean in flight; their rows say so.
    cleaning: HashSet<String>,
    /// The last failed action per lane or unit.
    target_errors: HashMap<Target, ErrorEntry>,
    /// Actions in flight per lane; their phase events are not reported twice.
    pending: HashMap<String, usize>,
    /// Focus the terminal once the stream that is opening is live.
    want_terminal: bool,
    /// The latest resize; older settle timers are ignored.
    resize_token: u64,
    /// A resize waits for its settle timer; output meanwhile keeps the held frame.
    resize_settling: bool,
    /// Metrics fail every tick when unsupported; only a change is reported.
    last_metrics_error: Option<String>,
    notice_ticks: u8,
    generation: u64,
    reconnect_pending: bool,
    /// Start progress of every lane starting now, for the tab's progress bar.
    starts: StartTracker,
    /// Ticks a failed start has been shown red.
    start_error_ticks: u8,
    /// The start this TUI was opened for (`devlanes start` on a terminal).
    pub start_run: Option<StartRun>,
    /// `tui.on_quit`; the quit dialog's "remember" box updates it.
    pub on_quit: OnQuit,
    /// `start.restore: false`: `s` on a lane starts its default selection.
    pub start_default: bool,
    /// `remote.sponsor_notice`: a pairing peer to peer ends in the
    /// sponsor notice. "don't show this again" in that notice turns it off.
    pub sponsor_notice: bool,
    /// Where daemon.log times are shown: UTC until the runtime sets the
    /// system's zone, so tests draw the same everywhere.
    pub time_zone: jiff::tz::TimeZone,
    /// This TUI's version: the menu shows it and the release notice compares
    /// it with the daemon's. The screens example pins it, so a release does
    /// not change the committed screens.
    pub version: &'static str,
    /// The per-user service definition (`Options::service`), merged into
    /// doctor facts for the stop-window check.
    pub service_report: Option<serde_json::Value>,
    /// The user's home, so paths under it show as `~/…`; `None` shows them whole.
    pub user_home: Option<PathBuf>,
    /// [`Effect::QuitWith`] runs; q again quits at once.
    quitting: bool,
    /// The terminal has focus, as its focus reports say; assumed until one
    /// says otherwise, so a terminal that never reports never notifies.
    pub focused: bool,
    /// A start must run this long before its end is worth a notification.
    pub notify_after: std::time::Duration,
    /// The daemon of the subscription sends `start.ended`, so this TUI tracks
    /// which starts run ([`LanePhases::running`]). Without it, no crash is
    /// held back as a start's and no start's end notifies.
    tracks_starts: bool,
    /// The daemon of the subscription answers `remote.logs`, so a box unit's
    /// pane shows its log. Without it, the pane says how to read it on the box.
    remote_logs: bool,
    /// Each service's state when last seen, by `(lane, unit)`.
    watched_units: HashMap<(String, String), String>,
    /// Units this TUI shows `queued` because it just sent their start, by
    /// `(lane, unit)`. The daemon may take seconds to answer; the row
    /// changes at once.
    optimistic: HashMap<(String, String), Optimistic>,
    /// The id of the last [`Effect::Control`].
    last_action: u64,
    /// A stop and switch `m` asked for, until `remote.use` takes it or the
    /// switch gives up.
    switch: Option<Switch>,
}

/// `m` on a box lane that this machine's running lane keeps out: stop that
/// lane, then use the box's.
#[derive(Debug, Clone)]
struct Switch {
    /// The stop's [`Effect::Control`] id.
    action: u64,
    /// This machine's lane being stopped.
    local: String,
    /// The box lane to use, by its reference on `host`.
    lane: String,
    host: String,
    /// The stop answered, so `remote.use` is sent, and sent again while the
    /// daemon still counts the lane as running.
    stopped: bool,
    /// A `remote.use` for it is on its way.
    sent: bool,
    /// Seconds left before the switch gives up.
    ticks: u8,
}

/// A unit this TUI shows `queued` before the daemon reports it.
struct Optimistic {
    /// The [`Effect::Control`] whose start set it. Answers arrive in any
    /// order, so the answer of an earlier start of the same unit must not
    /// end it.
    action: u64,
    /// The state the daemon last reported.
    state: String,
    /// The reason the daemon last reported.
    reason: Option<RpcError>,
}

/// Ticks (seconds) a failed start stays red in the tab's progress bar.
const START_ERROR_TICKS: u8 = 3;

impl App {
    /// Creates the state for a terminal of `width` x `height`.
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            lanes: Vec::new(),
            boxes: BoxesView::default(),
            loaded: false,
            selected: None,
            focus: Focus::List,
            view: View::Project,
            zoom: false,
            filter: None,
            theme: Theme::default(),
            spin: 0,
            hits: RefCell::new(Vec::new()),
            tasks: HashMap::new(),
            phases: HashMap::new(),
            remembered: HashMap::new(),
            project_lane: HashMap::new(),
            folds: HashMap::new(),
            auto_folds: HashMap::new(),
            last_click: None,
            pane_press: None,
            dialog_area: RefCell::new(None),
            sponsor_link: RefCell::new(None),
            home: crate::api::Home::default(),
            connection: Connection::Connecting,
            daemon_state: DaemonState::Online,
            starting_since: None,
            clock: None,
            paste: PasteGuard::default(),
            dialog: None,
            attached: None,
            metrics: None,
            monitor: MonitorView::default(),
            graphs: crate::graph::Columns::default(),
            monitor_seconds: std::cell::Cell::new(0),
            monitor_table_rows: std::cell::Cell::new(0),
            daemon_log_view: std::cell::Cell::default(),
            daemon_checks_view: std::cell::Cell::default(),
            daemon_checks_box: std::cell::Cell::default(),
            list_offset: 0,
            notice: None,
            refusal: None,
            errors: VecDeque::new(),
            daemon: DaemonView::default(),
            size: (width, height),
            release: (None, Vec::new()),
            exit: None,
            reopen_lane: None,
            setup_missing: None,
            setup_offered: false,
            setup_key: None,
            reload_pending: None,
            reload_refused: false,
            whats_new: None,
            whats_new_pending: false,
            tasks_refreshed: HashSet::new(),
            cleaning: HashSet::new(),
            target_errors: HashMap::new(),
            pending: HashMap::new(),
            want_terminal: false,
            resize_token: 0,
            resize_settling: false,
            last_metrics_error: None,
            notice_ticks: 0,
            generation: 0,
            reconnect_pending: false,
            starts: StartTracker::viewer(),
            start_error_ticks: 0,
            start_run: None,
            on_quit: OnQuit::Ask,
            start_default: false,
            sponsor_notice: true,
            time_zone: jiff::tz::TimeZone::UTC,
            version: devlanes_version::VERSION,
            service_report: None,
            user_home: None,
            quitting: false,
            focused: true,
            notify_after: devlanes_term::LONG_START,
            tracks_starts: false,
            remote_logs: false,
            watched_units: HashMap::new(),
            optimistic: HashMap::new(),
            last_action: 0,
            switch: None,
        }
    }

    /// The URLs worth a click on screen: the first of each unit of the lane
    /// shown, as the pane header, its details and section lists print them.
    pub fn link_targets(&self) -> Vec<String> {
        if matches!(self.dialog, Some(Dialog::Welcome(_))) {
            return vec![crate::welcome::DOCS_URL.into()];
        }
        let Some(lane) = self.selected_lane() else {
            return Vec::new();
        };
        // A box unit's details list every URL that opens it here.
        let every = self.box_lane(&lane.reference).is_some();
        let containers = lane.containers.iter().map(|c| &c.urls);
        lane.units
            .iter()
            .map(|unit| &unit.urls)
            .chain(containers.filter(|_| every))
            .flat_map(|urls| urls.iter().take(if every { usize::MAX } else { 1 }))
            .map(|url| text::clean(url))
            .collect()
    }

    /// The tab title: `devlanes · acme@0`, with how the lane stands when that
    /// is worth a glance (`starting 3/8`, `stopping`, `cleaning`, `2 failed`),
    /// or how the daemon stands while it is not online (`daemon restarting`).
    pub fn tab_title(&self) -> String {
        let Some(lane) = self.selected_lane() else {
            return "devlanes".into();
        };
        let mut title = format!("devlanes · {}", lane.reference);
        let counts = tree::counts(lane);
        let state = if let Some(words) = self.daemon_state.words() {
            Some(format!("daemon {words}"))
        } else if lane.state == "starting" {
            Some(if counts.total > 0 {
                format!("starting {}/{}", counts.up, counts.total)
            } else {
                "starting".into()
            })
        } else if lane.state == "stopping" {
            Some("stopping".into())
        } else if self.cleaning.contains(&lane.reference) {
            Some("cleaning".into())
        } else {
            (counts.failed > 0).then(|| format!("{} failed", counts.failed))
        };
        if let Some(state) = state {
            title.push_str(" · ");
            title.push_str(&state);
        }
        title
    }

    /// Compares every service with how it was last seen, and asks for a
    /// notification while the terminal is not focused when a running service
    /// failed outside a start.
    fn watch(&mut self, effects: &mut Vec<Effect>) {
        let mut notes = Vec::new();
        let mut seen_units = HashMap::new();
        for lane in &self.lanes {
            let in_start = self
                .phases
                .get(&lane.reference)
                .is_some_and(|phases| !phases.running.is_empty());
            for unit in lane
                .units
                .iter()
                .filter(|unit| tree::role(unit) == tree::Role::Service)
            {
                let key = (lane.reference.clone(), unit.name.clone());
                let was_up = self
                    .watched_units
                    .get(&key)
                    .is_some_and(|state| matches!(state.as_str(), "ready" | "running"));
                // A failure during a start is the start's, reported when it ends.
                if was_up && unit.state == "failed" && !in_start {
                    let body = unit
                        .exit_code
                        .map(|code| format!("exited {code}"))
                        .unwrap_or_default();
                    notes.push((format!("{}:{} crashed", lane.reference, unit.name), body));
                }
                seen_units.insert(key, unit.state.clone());
            }
        }
        self.watched_units = seen_units;
        if !self.focused {
            effects.extend(
                notes
                    .into_iter()
                    .map(|(title, body)| Effect::Notify { title, body }),
            );
        }
    }

    /// Takes the start `start_id` of `lane` out of the running ones, and asks
    /// for a notification while the terminal is not focused when it ran at
    /// least [`App::notify_after`], counting from its first event this TUI saw.
    fn start_ended(&mut self, data: &Value, effects: &mut Vec<Effect>) {
        let (Some(lane), Some(id)) = (
            data.get("lane").and_then(Value::as_str).map(text::clean),
            data.get("start_id").and_then(Value::as_u64),
        ) else {
            return;
        };
        let Some(began) = self
            .phases
            .get_mut(&lane)
            .and_then(|phases| phases.running.remove(&id))
        else {
            return;
        };
        if self.focused || began.elapsed() < self.notify_after {
            return;
        }
        // The start's last `lane.changed` came before its end.
        let Some(summary) = self.lane(&lane) else {
            return;
        };
        let counts = tree::counts(summary);
        let (title, body) = if counts.failed > 0 {
            (
                format!("start of {lane} failed"),
                format!("{} failed", counts.failed),
            )
        } else {
            (
                format!("{lane} is up"),
                format!("{} of {} ready", counts.up, counts.total),
            )
        };
        effects.push(Effect::Notify { title, body });
    }

    /// Follows a start sent before the TUI opened; its frames arrive as
    /// [`Msg::Start`].
    pub fn open_start(&mut self, label: String) {
        self.start_run = Some(StartRun::new(label));
    }

    /// How the start stands, for the exit status; `None` without one.
    pub fn start_exit(&self) -> Option<StartExit> {
        let run = self.start_run.as_ref()?;
        Some(match &run.outcome {
            None => StartExit::Pending,
            Some(outcome) if outcome.ok => StartExit::Ready,
            Some(_) => StartExit::Failed,
        })
    }

    /// The header line for the start: its phase while it runs, then its result.
    /// `Some((line, Some(ok)))` once it ended.
    pub fn start_line(&self) -> Option<(String, Option<bool>)> {
        let run = self.start_run.as_ref()?;
        Some(match &run.outcome {
            Some(outcome) => (outcome.line.clone(), Some(outcome.ok)),
            None => (run.running_line(&self.lanes), None),
        })
    }

    /// Applies one frame of the start: events move the phase line, the result
    /// reports failures on their units and keeps the lane in view.
    fn start_frame(&mut self, frame: StartFrame, effects: &mut Vec<Effect>) {
        let Some(run) = self.start_run.as_mut() else {
            return;
        };
        match frame {
            StartFrame::Event(event) => {
                if event.event == events::PHASE {
                    let data = event.data.clone();
                    let lane = run.event(&event);
                    self.track_phase(&data);
                    if self.request_events_count() {
                        self.track_start(&data);
                    }
                    if let Some(lane) = lane {
                        self.pending_begin(&lane);
                    }
                    self.focus_start(effects);
                    return;
                }
                if let Some(lane) = run.event(&event) {
                    // Its phase failure is reported once, by the result.
                    self.pending_begin(&lane);
                }
                self.focus_start(effects);
            }
            StartFrame::Done(result) => {
                let (failures, error) = run.finish(&result);
                let (label, lanes) = (run.label.clone(), run.lanes.clone());
                for lane in &lanes {
                    self.pending_end(lane);
                }
                if let Some(error) = error {
                    let what = match lanes.first() {
                        Some(lane) => format!("{label} {lane}"),
                        None => label.clone(),
                    };
                    let target = lanes.first().cloned().map(Target::Lane);
                    self.report(&what, target, words::api(&error));
                }
                let verb = match label.as_str() {
                    "restart" => "restart",
                    "reload" => "reload",
                    _ => "start",
                };
                for failure in &failures {
                    let target = Target::Unit {
                        lane: failure.lane.clone(),
                        unit: failure.unit.clone(),
                    };
                    let what = format!("{verb} {}", unit_ref(&failure.lane, &failure.unit));
                    self.report(&what, Some(target), failure_words(failure));
                }
                // Untouched since the TUI focused the lane: show the first failure.
                if let (Some(failure), Some(lane)) = (failures.first(), lanes.first())
                    && self.selected == Some(Selected::lane(lane))
                    && failure.lane == *lane
                {
                    self.select(Selected::unit(&failure.lane, &failure.unit), effects);
                }
                self.focus_start(effects);
                effects.push(Effect::Refresh);
            }
        }
    }

    /// Selects and expands the start's first lane once it is listed, once.
    fn focus_start(&mut self, effects: &mut Vec<Effect>) {
        let Some(run) = self.start_run.as_mut() else {
            return;
        };
        let Some(lane) = run.lanes.first().cloned() else {
            return;
        };
        if run.focused || !self.lanes.iter().any(|l| l.reference == lane) {
            return;
        }
        run.focused = true;
        self.view = View::Project;
        // The whole-lane row: its phase list says what the start is doing.
        self.select(Selected::lane(&lane), effects);
    }

    /// The tab's progress bar: every lane starting now, together. The selected
    /// lane alone would jump around while the user browses.
    pub fn start_progress(&self) -> Progress {
        self.starts.progress()
    }

    /// Whether the events of this TUI's own start request count for which
    /// starts run. Only while no subscription is online: an online one
    /// delivers the same events in order with `start.ended`, and a request
    /// event can arrive after that end and start following the start again.
    fn request_events_count(&self) -> bool {
        !matches!(self.connection, Connection::Online)
    }

    /// Feeds the start tracker; a failed start is forgotten after
    /// [`START_ERROR_TICKS`] so its red bar ends.
    fn track_starts(&mut self, msg: &Msg) {
        match msg {
            Msg::Status(Ok(lanes)) => self.starts.seed(lanes),
            Msg::Event(event) => self.starts.event(event),
            Msg::Start(StartFrame::Event(event)) if self.request_events_count() => {
                self.starts.event(event);
            }
            Msg::Tick if matches!(self.starts.progress(), Progress::Error(_)) => {
                self.start_error_ticks += 1;
                if self.start_error_ticks >= START_ERROR_TICKS {
                    self.starts.forget_failures();
                    self.start_error_ticks = 0;
                }
            }
            _ => {}
        }
    }

    /// Subscribes first; status is queried once the subscription is open, so no
    /// change between the two is missed.
    pub fn start(&self) -> Vec<Effect> {
        vec![Effect::Subscribe]
    }

    /// Applies one message.
    pub fn update(&mut self, msg: Msg) -> Vec<Effect> {
        let mut effects = Vec::new();
        self.track_starts(&msg);
        // A log line changes nothing above a box unit's log.
        let refit = !matches!(msg, Msg::BoxLogLine { .. });
        match msg {
            Msg::QuitReady { error: None } => effects.push(Effect::Quit),
            Msg::QuitReady { error: Some(error) } => {
                self.quitting = false;
                self.set_notice(format!("{error}; q quits anyway"));
                if let Some(notice) = &mut self.notice {
                    notice.error = true;
                }
                // Asked once; the next q closes without asking again.
                self.on_quit = OnQuit::Keep;
            }
            Msg::Key(key) => {
                let now = self.now();
                self.paste.key(now, true);
                self.key(key, &mut effects);
            }
            Msg::PastedKey(key) => {
                let now = self.now();
                self.paste.key(now, false);
                self.pasted_key(key, &mut effects);
            }
            Msg::Mouse(mouse) => self.mouse(mouse, &mut effects),
            Msg::Paste(text) => self.paste(&text, &mut effects),
            Msg::Resize(width, height) => {
                self.size = (width, height);
                self.resize_pane(&mut effects);
            }
            Msg::Tick => self.tick(&mut effects),
            Msg::Focus(focused) => self.focused = focused,
            Msg::Settings(reply) => {
                // The options page or "don't show this again" saved the user
                // config: the notice follows `remote.sponsor_notice` and `remote.relays` there.
                if let crate::settings::Reply::Loaded {
                    source: Ok(source), ..
                } = &reply
                {
                    self.sponsor_notice =
                        devlanes_config::parse_user_lenient("config.yaml", source)
                            .0
                            .remote
                            .shows_sponsor_notice();
                }
                match self.dialog.as_mut() {
                    Some(Dialog::Settings(settings)) => settings.reply(reply),
                    // The page closed before the write finished; only a failure matters.
                    _ => {
                        let crate::settings::Reply::Loaded { error, .. } = reply;
                        if let Some(error) = error {
                            self.set_notice(format!("options not saved: {error}"));
                        }
                    }
                }
            }
            Msg::Home(home) => self.home = home,
            Msg::Status(Ok(lanes)) => {
                self.connection = Connection::Online;
                self.loaded = true;
                self.lanes = lanes;
                sort_lanes(&mut self.lanes);
                self.keep_optimistic(None);
                self.after_change(&mut effects);
                self.focus_start(&mut effects);
                self.show_welcome();
            }
            Msg::Status(Err(error)) => self.api_error("daemon status", None, error, &mut effects),
            Msg::Start(frame) => self.start_frame(frame, &mut effects),
            Msg::Subscribed(Ok(features)) => {
                let reconnected = matches!(self.connection, Connection::Reconnecting { .. });
                if reconnected {
                    // The daemon may be a new one, numbering its starts from 1.
                    self.starts.reset();
                    self.forget_running_starts();
                }
                self.tracks_starts = features
                    .iter()
                    .any(|feature| feature == devlanes_proto::features::START_ENDED);
                self.remote_logs = features
                    .iter()
                    .any(|feature| feature == devlanes_proto::features::REMOTE_LOGS);
                self.connection = Connection::Online;
                // Whoever started the daemon, it answers now.
                self.daemon_moved(Cause::Subscribed, &mut effects);
                effects.push(Effect::Refresh);
                self.fetch_boxes(&mut effects);
                // A daemon started or reconnected to lists its own clients.
                if self.view == View::Boxes {
                    self.fetch_clients(&mut effects);
                }
                if reconnected {
                    self.reattach_if_closed(&mut effects);
                }
            }
            Msg::Subscribed(Err(error)) => {
                if !error.is_disconnect() {
                    self.report("live updates", None, words::api(&error));
                    // A daemon that refuses subscriptions can still answer status.
                    effects.push(Effect::Refresh);
                }
                self.lost_connection(Some(&error), &mut effects);
            }
            Msg::EventsEnded(reason) => self.lost_connection(reason.as_ref(), &mut effects),
            // A finished restart or start subscribes at once and cancels the
            // retry that was waiting, so it does not subscribe a second time.
            Msg::Reconnect => {
                if std::mem::take(&mut self.reconnect_pending) {
                    effects.push(Effect::Subscribe);
                }
            }
            Msg::Event(event) => self.event(event, &mut effects),
            Msg::AttachOpened { generation, result } => {
                let size = self.attach_size();
                let no_pty = self.attached_has_no_pty();
                let Some(attached) = self.attached_mut(generation) else {
                    return effects;
                };
                match result {
                    Ok(_) => {
                        attached.state = AttachState::Live;
                        // Another viewer may have resized the PTY since the attach was sent.
                        if attached.interactive && !no_pty {
                            effects.push(Effect::ResizePty {
                                columns: size.0,
                                rows: size.1,
                            });
                        }
                        if std::mem::take(&mut self.want_terminal) {
                            self.focus = Focus::Terminal;
                        }
                    }
                    Err(error) => {
                        let worded = words::api(&error);
                        let what = format!(
                            "open terminal of {}",
                            unit_ref(&attached.lane, &attached.unit)
                        );
                        attached.held = None;
                        attached.state = AttachState::Failed(worded.clone());
                        if self.focus == Focus::Terminal || std::mem::take(&mut self.want_terminal)
                        {
                            self.focus = Focus::List;
                            self.set_notice(format!("no terminal: {}", worded.summary));
                        }
                        // A unit that is not running simply has no terminal; the pane says so.
                        if worded.code.as_deref() != Some("not_running") {
                            self.api_error(&what, None, error, &mut effects);
                        }
                    }
                }
            }
            Msg::ContainerLogsOpened { generation, result } => match result {
                Ok(()) => {
                    if let Some(attached) = self.attached_mut(generation) {
                        attached.state = AttachState::Live;
                    }
                }
                Err(error) => self.container_failed(generation, error),
            },
            Msg::BoxLogLine { generation, line } => {
                if let Some(attached) = self.attached_mut(generation) {
                    attached.screen.push_line(line);
                    // Lines flow, whatever state event comes with them.
                    if attached.state == AttachState::Opening {
                        attached.state = AttachState::Live;
                    }
                }
            }
            // `live` comes before the page's lines, which follow at once; a log
            // with none stays empty under `logs from <box>`. `waiting_for_box`
            // keeps the lines: the pane's banner says the box reconnects.
            // Lines the stream skipped leave no mark, as a unit's do.
            Msg::BoxLogsState { generation, state } => {
                if let Some(attached) = self.attached_mut(generation)
                    && state == "live"
                {
                    attached.state = AttachState::Live;
                }
            }
            Msg::StreamError { generation, error }
                if self
                    .attached
                    .as_ref()
                    .is_some_and(|a| a.generation == generation && a.remote.is_some()) =>
            {
                self.box_logs_failed(generation, error);
            }
            // The daemon answers `infra.logs` only when the stream ends, so its
            // refusals (an older daemon, an unknown container) arrive here.
            Msg::StreamError { generation, error }
                if self
                    .attached
                    .as_ref()
                    .is_some_and(|a| a.generation == generation && a.container) =>
            {
                self.container_failed(generation, error);
            }
            Msg::StreamError { generation, error } => {
                // A lost connection is reported once by the subscription, and a
                // daemon that is not online has its own screen saying so.
                let expected = error.is_disconnect() || self.daemon_state != DaemonState::Online;
                let Some(attached) = self.attached_mut(generation) else {
                    return effects;
                };
                let worded = words::api(&error);
                // Failed, not Closed: the close that follows must not reopen at once,
                // or a stream that keeps failing would reopen in a loop.
                attached.held = None;
                attached.state = AttachState::Failed(worded.clone());
                if !expected {
                    let what = format!("terminal of {}", unit_ref(&attached.lane, &attached.unit));
                    self.report(&what, None, worded);
                }
            }
            Msg::ResizeRefused { generation, error } => {
                let Some(attached) = self.attached_mut(generation) else {
                    return effects;
                };
                // Pipe units come with `pty: false` and are never resized, so a
                // refusal is a real error. Marking the unit pipe-only here once
                // left a PTY unit at its old width after every later zoom.
                let unit = unit_ref(&attached.lane, &attached.unit);
                self.report(
                    &format!("resize terminal of {unit}"),
                    None,
                    words::api(&error),
                );
            }
            Msg::AttachOutput { generation, bytes } => {
                let settling = self.resize_settling;
                if let Some(attached) = self.attached_mut(generation) {
                    // A daemon too old for `history` sends terminal bytes: the
                    // pane keeps its own scrollback then, and resizes reopen
                    // the stream, as before.
                    if attached.screen.has_history() && !attached.screen.viewed() {
                        let (rows, columns) = attached.screen.size();
                        attached.screen = TerminalScreen::new(rows, columns);
                    }
                    attached.screen.process(&bytes);
                    // The reopened stream's first output is the daemon's full
                    // redraw; before the reopen, output only reaches the live grid.
                    if !settling {
                        attached.held = None;
                    }
                }
            }
            Msg::AttachView { generation, view } => {
                if let Some(attached) = self.attached_mut(generation) {
                    attached.screen.apply_view(&view);
                    attached.held = None;
                }
            }
            Msg::RoleRefused { generation, error } => {
                // A daemon without `attach.role` takes a reopened stream instead.
                let old = matches!(
                    &error,
                    ApiError::Rpc(rpc) if rpc.code == "unknown_method" || rpc.code == "unsupported_method"
                );
                let Some(attached) = self.attached_mut(generation) else {
                    return effects;
                };
                let interactive = attached.interactive;
                if old {
                    self.reopen_as(interactive, &mut effects);
                } else {
                    let unit = unit_ref(&attached.lane, &attached.unit);
                    self.report(&format!("type into {unit}"), None, words::api(&error));
                }
            }
            Msg::AttachClosed { generation } => {
                let Some(attached) = self.attached_mut(generation) else {
                    return effects;
                };
                attached.held = None;
                let clean = !matches!(attached.state, AttachState::Failed(_));
                if clean {
                    attached.state = AttachState::Closed;
                }
                // A box that ends a log ended it for good (the unit went away
                // or was hidden); only a reconnect follows it again.
                let remote = attached.remote.is_some();
                // Focus stays on the dead terminal so typed keys are dropped there
                // instead of landing on list shortcuts such as `x` or `r`.
                if self.focus == Focus::Terminal {
                    self.set_notice("output ended: esc goes back to the list".into());
                }
                // A clean end of a unit still listed as running means it restarted:
                // its new PTY is already there. Otherwise the next unit.changed, or
                // the reconnect, reopens it.
                let online = self.connection == Connection::Online;
                if clean
                    && online
                    && !remote
                    && self
                        .attached_unit()
                        .is_some_and(|unit| is_active(&unit.state))
                {
                    self.reattach_if_closed(&mut effects);
                }
            }
            Msg::ResizeSettled { token } => {
                if token == self.resize_token {
                    self.resize_settling = false;
                    self.reopen_attach(&mut effects);
                }
            }
            Msg::ActionDone {
                action,
                label,
                target,
                units,
                result,
            } => {
                let lane = target_lane(&target).to_owned();
                self.pending_end(&lane);
                // The answer came; a unit this request still shows `queued` goes
                // back to what the daemon said, and status catches up. Units
                // another start in flight marked stay `queued` until its answer,
                // even when an earlier start of the same unit answers late.
                let guessed =
                    !units.is_empty() && self.clear_optimistic(&lane, &units, Some(action));
                match result {
                    Ok(value) => {
                        if guessed {
                            effects.push(Effect::Refresh);
                        }
                        self.target_errors.remove(&target);
                        // A unit that could not spawn comes back in `failures` of an
                        // answer that succeeded; it never ran, so status says `stopped`.
                        let failures = crate::start::start_failures(&value);
                        if failures.is_empty() {
                            self.set_notice(done_notice(&label, &value));
                        }
                        let verb = label.split(' ').next().unwrap_or("start");
                        for failure in &failures {
                            let target = Target::Unit {
                                lane: failure.lane.clone(),
                                unit: failure.unit.clone(),
                            };
                            let what = format!("{verb} {}", unit_ref(&failure.lane, &failure.unit));
                            self.report(&what, Some(target), failure_words(failure));
                        }
                        // A whole-lane start can fail dozens of units the same way.
                        if let [first, _, ..] = failures.as_slice() {
                            self.notice = Some(Notice {
                                text: text::clean(&format!(
                                    "{label}: {} units failed; {}",
                                    failures.len(),
                                    failure_words(first).summary
                                )),
                                error: true,
                            });
                        }
                    }
                    Err(error) => {
                        // A switch that waited on this stop ends with it.
                        if self.switch.as_ref().is_some_and(|s| s.action == action) {
                            self.switch = None;
                        }
                        self.api_error(&label, Some(target), error, &mut effects);
                    }
                }
                if let Some(switch) = self.switch.as_mut().filter(|s| s.action == action) {
                    switch.stopped = true;
                    // The daemon's `lane_switched` notice replaces it.
                    let notice = format!("switching {} to {}…", switch.lane, switch.host);
                    self.set_notice(notice);
                    self.send_switch(&mut effects);
                }
            }
            Msg::RunDone { lane, task, result } => self.run_done(lane, task, result, &mut effects),
            Msg::Logs { generation, result } => self.logs(generation, result, &mut effects),
            Msg::Metrics(Ok(metrics)) => {
                self.last_metrics_error = None;
                self.metrics = Some(metrics);
                self.clamp_monitor();
            }
            Msg::Metrics(Err(error)) => {
                // The table falls back to per-unit numbers from status.
                self.metrics = None;
                if error.is_disconnect() {
                    self.lost_connection(Some(&error), &mut effects);
                } else {
                    let worded = words::api(&error);
                    let line = worded.one_line();
                    if self.last_metrics_error.as_ref() != Some(&line) {
                        self.last_metrics_error = Some(line);
                        self.report("resource samples", None, worded);
                    }
                }
            }
            Msg::Failed { what, message } => self.report(&what, None, Worded::local(&message)),
            Msg::CleanDone { lane, result } => {
                self.cleaning.remove(&lane);
                self.pending_end(&lane);
                let target = Target::Lane(lane.clone());
                match result {
                    Ok(value) => {
                        self.target_errors.remove(&target);
                        let stopped = value
                            .get("stopped")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        self.set_notice(match stopped {
                            0 => format!("cleaned {lane}"),
                            1 => format!("cleaned {lane}, stopped 1 unit"),
                            n => format!("cleaned {lane}, stopped {n} units"),
                        });
                        // The daemon removes and re-lists the lane; fetch the result.
                        effects.push(Effect::Refresh);
                    }
                    Err(error) => {
                        self.api_error(&format!("clean {lane}"), Some(target), error, &mut effects);
                    }
                }
            }
            Msg::GcDone(result) => {
                self.daemon.collecting = false;
                match result {
                    Ok(value) => {
                        let cleaned: Vec<String> = value
                            .get("cleaned")
                            .and_then(Value::as_array)
                            .map(|list| {
                                list.iter()
                                    .filter_map(Value::as_str)
                                    .map(text::clean)
                                    .collect()
                            })
                            .unwrap_or_default();
                        self.set_notice(if cleaned.is_empty() {
                            "no lanes with missing worktrees".into()
                        } else {
                            format!("cleaned {}", cleaned.join(", "))
                        });
                        effects.push(Effect::Refresh);
                    }
                    Err(error) => self.api_error("clean gone lanes", None, error, &mut effects),
                }
            }
            Msg::Notices { method, dismissed } => {
                self.release = (Some(method), dismissed);
                self.show_welcome();
                self.offer_setup();
            }
            Msg::SetupMissing(missing) => {
                self.setup_missing = Some(missing);
                self.offer_setup();
            }
            Msg::ReloadChecked(installed) => self.reload_checked(installed, &mut effects),
            // A failed check changes nothing: the next `daemon.status` still
            // carries what the daemon knew.
            Msg::ReleaseChecked(Ok(update)) => {
                match self.daemon.status.as_mut().and_then(Value::as_object_mut) {
                    Some(status) if update.is_null() => {
                        status.remove("update");
                    }
                    Some(status) => {
                        status.insert("update".into(), update);
                    }
                    // The notice reads `daemon.status`, which carries the release now.
                    None if !update.is_null() => effects.push(Effect::FetchDaemon),
                    None => {}
                }
            }
            Msg::ReleaseChecked(Err(_)) => {}
            Msg::DaemonInfo { status, doctor } => {
                let mut failure = None;
                match status {
                    Ok(status) => self.daemon.status = Some(status),
                    Err(error) => failure = Some(("daemon status", error)),
                }
                match doctor {
                    Ok(mut doctor) => {
                        // The service manager's stop window is this machine's
                        // to read, not the daemon's; `devlanes doctor` adds it
                        // the same way.
                        if let (Some(service), Some(facts)) =
                            (&self.service_report, doctor.as_object_mut())
                        {
                            facts.insert("service".into(), service.clone());
                        }
                        let before = self.daemon_check_blocks();
                        self.daemon.doctor = Some(doctor);
                        self.checks_refreshed(&before);
                    }
                    Err(error) => failure = failure.or(Some(("doctor checks", error))),
                }
                match failure {
                    Some((_, error)) if error.is_disconnect() => {
                        self.lost_connection(Some(&error), &mut effects);
                    }
                    Some((what, error)) => self.report_daemon_once(what, words::api(&error)),
                    None => self.daemon.last_error = None,
                }
                self.offer_setup();
            }
            Msg::DaemonLog(Ok(chunk)) => {
                self.daemon.log_error = None;
                let added = chunk.lines.len();
                let before = if chunk.reset {
                    0
                } else {
                    self.daemon_shown().1.len()
                };
                if chunk.reset {
                    self.daemon.log.clear();
                    self.daemon.scroll = 0;
                    self.daemon.new_lines = 0;
                }
                self.daemon
                    .log
                    .extend(chunk.lines.iter().map(|line| text::clean(line)));
                while self.daemon.log.len() > MAX_DAEMON_LOG {
                    self.daemon.log.pop_front();
                }
                if added > 0 || chunk.reset {
                    self.daemon.entries = Arc::new(crate::daemonlog::parse(&self.daemon.log));
                    *self.daemon.shown.get_mut() = None;
                }
                self.daemon.log_position = chunk.position;
                let after = self.daemon_shown().1.len();
                // Positions counted from the newest entry stay put while new
                // entries arrive below them.
                let moved = |index: usize| {
                    let from_end = before.saturating_sub(1 + index);
                    after.saturating_sub(1 + from_end)
                };
                if self.daemon.paused && !chunk.reset {
                    self.daemon.scroll =
                        (self.daemon.scroll + after.saturating_sub(before)).min(after);
                    self.daemon.new_lines += added;
                }
                // Copy mode stays on the same entries; a rotated log ends it.
                self.daemon.copy = match self.daemon.copy {
                    Some(copy) if !chunk.reset && after > 0 => {
                        let shift = |pos: crate::daemonlog::LogPos| crate::daemonlog::LogPos {
                            entry: moved(pos.entry),
                            ..pos
                        };
                        let copy = LogCopy {
                            cursor: shift(copy.cursor),
                            anchor: copy.anchor.map(shift),
                        };
                        // Copy mode pauses, so the view already stays put.
                        Some(copy)
                    }
                    _ => None,
                };
            }
            Msg::DaemonLog(Err(message)) => {
                self.daemon.log_error = Some(text::clean(&message));
                self.report_daemon_once("read daemon.log", Worded::local(&message));
            }
            Msg::DaemonStep(progress) => self.daemon_moved(Cause::Progress(progress), &mut effects),
            Msg::DaemonStopped(result) => match result {
                Ok(_) => {
                    self.daemon.status = None;
                    // No daemon serves the clients now; the next one lists them again.
                    self.boxes.clients.list = None;
                    self.boxes.clients.selected = 0;
                    self.boxes.part = BoxPart::Hosts;
                    self.daemon_moved(Cause::StopDone, &mut effects);
                }
                Err(error) => self.daemon_failed("stop the daemon", &error, &mut effects),
            },
            Msg::Profiles { lane, result } => self.profiles_loaded(lane, result, &mut effects),
            Msg::Tasks { lane, result } => {
                // Without `task.list` the list shows the tasks that ran.
                let tasks = match result {
                    Ok(tasks) => Tasks::Loaded(tasks),
                    Err(_) => Tasks::Unavailable,
                };
                self.tasks.insert(lane, tasks);
                self.after_change(&mut effects);
            }
            Msg::Boxes(result) => self.boxes_loaded(result, &mut effects),
            Msg::Clients(result) => self.clients_loaded(result, &mut effects),
            Msg::Revoked { name, result } => match result {
                Ok(value) => {
                    let ended = value.get("ended").and_then(Value::as_u64).unwrap_or(0);
                    let notice = match ended {
                        0 => format!("revoked {name}"),
                        1 => format!("revoked {name} and ended its connection"),
                        n => format!("revoked {name} and ended its {n} connections"),
                    };
                    self.set_notice(text::clean(&notice));
                    self.fetch_clients(&mut effects);
                }
                // The daemon may have revoked it before the connection went.
                Err(error) if error.is_disconnect() => {
                    self.report(
                        &format!("revoke {name}"),
                        None,
                        Worded::local(
                            "the daemon did not answer. Check the clients in the boxes view after the TUI reconnects",
                        ),
                    );
                    self.lost_connection(Some(&error), &mut effects);
                }
                Err(error) => {
                    self.api_error(&format!("revoke {name}"), None, error, &mut effects);
                    self.fetch_clients(&mut effects);
                }
            },
            Msg::ConnectEvent { generation, event } => {
                self.connect_event(generation, &event, &mut effects);
            }
            Msg::ConnectDone { generation, result } => {
                self.connect_done(generation, result, &mut effects);
            }
            Msg::BoxSaved { generation, result } => {
                self.box_saved(generation, result, &mut effects);
            }
            Msg::BoxCommands(known) => {
                if let Some(Dialog::Connect(dialog)) = self.dialog.as_mut() {
                    dialog.form.known = known;
                }
            }
            Msg::Disconnected { host, result } => {
                let host = text::clean(&host);
                match result {
                    Ok(answer) => self.set_notice(disconnected_notice(&host, &answer)),
                    Err(error) => {
                        self.api_error(&format!("disconnect {host}"), None, error, &mut effects);
                    }
                }
                self.fetch_boxes(&mut effects);
            }
            Msg::Forgotten { host, result } => {
                let host = text::clean(&host);
                match result {
                    // A throwaway box's answer says what happened to its
                    // synced folders, as `disconnect`'s does.
                    Ok(answer)
                        if answer.get("removed_synced").is_some()
                            || answer.get("kept_synced").is_some() =>
                    {
                        self.set_notice(disconnected_notice(&host, &answer));
                    }
                    Ok(_) => self.set_notice(format!("forgot {host}")),
                    Err(error) => {
                        self.api_error(&format!("forget {host}"), None, error, &mut effects);
                    }
                }
                self.fetch_boxes(&mut effects);
            }
            // An answer for a modal that closed or was replaced is dropped:
            // only the open one's codes are still shown as valid.
            Msg::Paired { generation, result } => {
                let now = self.now();
                if let Some(Dialog::Pair(dialog)) = self.dialog.as_mut()
                    && dialog.generation == generation
                {
                    dialog.answered(result);
                    dialog.answered_at = Some(now);
                }
            }
            Msg::ShortCodeMinted { generation, result } => {
                let now = self.now();
                if let Some(Dialog::Pair(dialog)) = self.dialog.as_mut()
                    && dialog.generation == generation
                {
                    dialog.short_answered(result);
                    dialog.answered_at = Some(now);
                }
            }
            Msg::LaneUsed { lane, host, result } => {
                self.lane_used(&lane, host.as_deref(), result, &mut effects);
            }
            Msg::Spin => self.spin = self.spin.wrapping_add(1),
            Msg::DaemonRestarted(result) => self.daemon_answered("restart", result, &mut effects),
            Msg::DaemonStarted(result) => self.daemon_answered("start", result, &mut effects),
        }
        self.track_question();
        // Banners above a box unit's log come and go with keys, ticks and
        // `host.list`; its grid takes the rows they leave.
        if refit {
            self.fit_box_log();
        }
        effects
    }

    /// Notes when a question appeared and which key opened it, for
    /// [`App::question_settled`].
    fn track_question(&mut self) {
        let prompt = match &self.dialog {
            Some(Dialog::Confirm { prompt, .. }) => Some(prompt),
            _ => None,
        };
        // A question replaced by another one starts over, so the new one
        // waits as long as a question opened from nothing.
        let same = self
            .paste
            .question
            .as_ref()
            .zip(prompt)
            .is_some_and(|(question, prompt)| question.prompt == *prompt);
        match prompt {
            Some(prompt) if !same => {
                self.paste.question = Some(Question {
                    by: self.paste.keys,
                    prompt: prompt.clone(),
                });
                self.paste.drawn_at.set(None);
            }
            Some(_) => {}
            None => self.paste.question = None,
        }
    }

    /// Whether the open question takes an answer. Where pastes arrive as
    /// keys, a paste split across reads can start a batch with a `y` that
    /// reads as typed, so a question answers only once it has been on
    /// screen for [`QUESTION_SETTLE`] and the key before the answer came at
    /// least that long before it. Elsewhere it always does.
    fn question_settled(&self) -> bool {
        if !self.paste.on {
            return true;
        }
        self.paste.question.is_some()
            && question_settled(
                self.paste.drawn_at.get(),
                self.paste.previous_key_at,
                self.now(),
            )
    }

    /// This TUI's restart or start (`verb`) ended. A new daemon answers:
    /// subscribe to it now instead of at the next retry.
    fn daemon_answered(
        &mut self,
        verb: &str,
        result: Result<Value, ApiError>,
        effects: &mut Vec<Effect>,
    ) {
        let status = match result {
            Ok(status) => status,
            Err(error) => {
                self.daemon_failed(&format!("{verb} the daemon"), &error, effects);
                return;
            }
        };
        let resuming = status
            .get("resuming")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        self.set_notice(match resuming {
            0 => format!("daemon {verb}ed"),
            1 => format!("daemon {verb}ed, starting 1 lane again"),
            n => format!("daemon {verb}ed, starting {n} lanes again"),
        });
        self.daemon.status = Some(status);
        self.daemon_moved(Cause::Answered, effects);
        // The retry may have subscribed already.
        if self.connection != Connection::Online {
            self.reconnect_pending = false;
            effects.push(Effect::Subscribe);
        }
    }

    /// This TUI's stop, restart or start failed: the error list gets it in
    /// full, the steps end with it.
    fn daemon_failed(&mut self, what: &str, error: &ApiError, effects: &mut Vec<Effect>) {
        let worded = words::api(error);
        let line = worded.one_line();
        self.report(what, None, worded);
        self.daemon_moved(Cause::Failed(line), effects);
    }

    /// The one place [`DaemonState`] changes. Leaving `Online` closes what
    /// acted on the daemon and follows its log; coming back fetches its facts.
    fn daemon_moved(&mut self, cause: Cause, effects: &mut Vec<Effect>) {
        use DaemonState::{Online, Outdated, Starting, Stopped, Stopping, Unreachable};
        let now = self.now();
        let was_online = self.daemon_state == Online;
        let state = std::mem::take(&mut self.daemon_state);
        self.daemon_state = match (state, cause) {
            (_, Cause::Subscribed) => Online,
            (_, Cause::Outdated(version)) => Outdated { version },
            // It went away; whatever runs next is not known to be outdated.
            (Outdated { .. }, Cause::Lost) => Unreachable,
            (Online | Outdated { .. }, Cause::Asked { restart }) => Stopping {
                restart,
                steps: Steps::default(),
            },
            (Stopped { .. } | Unreachable, Cause::Start) => {
                let mut steps = Steps::default();
                steps.set(
                    "start",
                    "starting the daemon".into(),
                    restart::RowState::Running,
                    None,
                    now,
                );
                Starting {
                    restart: false,
                    steps,
                }
            }
            // A stop someone else asked for; this TUI's own reports come
            // after it moved to `Stopping`.
            (Online, Cause::Progress(restart::Progress::Step(step))) => {
                let restart = step.restart;
                let mut steps = Steps::default();
                steps.apply(&restart::Progress::Step(step), now);
                Stopping { restart, steps }
            }
            (Stopping { restart, mut steps }, Cause::Progress(progress)) => {
                steps.apply(&progress, now);
                // The old daemon is gone once the new one reports.
                let gone = matches!(
                    progress,
                    restart::Progress::Stopped
                        | restart::Progress::Starting(_)
                        | restart::Progress::Started { .. }
                );
                if restart && gone {
                    Starting { restart, steps }
                } else {
                    Stopping { restart, steps }
                }
            }
            (Starting { restart, mut steps }, Cause::Progress(progress)) => {
                steps.apply(&progress, now);
                Starting { restart, steps }
            }
            // An announced stop: the connection closing is its end.
            (Stopping { restart, mut steps }, Cause::Lost) => {
                steps.apply(&restart::Progress::Stopped, now);
                if restart {
                    Starting { restart, steps }
                } else {
                    Stopped { steps }
                }
            }
            (Online, Cause::Tick) if matches!(self.connection, Connection::Reconnecting { .. }) => {
                Unreachable
            }
            // A new daemon that never answers (a restart that failed elsewhere)
            // must not leave the screen spinning; `s` works from there.
            (Starting { .. }, Cause::Tick)
                if matches!(self.connection, Connection::Reconnecting { .. })
                    && self.starting_since.is_some_and(|since| {
                        now.saturating_duration_since(since) >= STARTING_LIMIT
                    }) =>
            {
                Unreachable
            }
            (Stopping { steps, .. } | Stopped { steps }, Cause::StopDone) => Stopped { steps },
            (Online | Unreachable, Cause::StopDone) => Stopped {
                steps: Steps::default(),
            },
            (
                Stopping {
                    restart: true,
                    steps,
                },
                Cause::Answered,
            ) => Starting {
                restart: true,
                steps,
            },
            (state, Cause::Failed(message)) => {
                let mut steps = state.steps().cloned().unwrap_or_default();
                steps.fail(&message, now);
                // A failure before anything stopped leaves the daemon as it was.
                if self.connection == Connection::Online {
                    Online
                } else {
                    Stopped { steps }
                }
            }
            (state, _) => state,
        };
        let starting = matches!(self.daemon_state, Starting { .. });
        self.starting_since = match (starting, self.starting_since) {
            (true, Some(since)) => Some(since),
            (true, None) => Some(now),
            (false, _) => None,
        };
        let online = self.daemon_state == Online;
        if was_online && !online {
            self.leave_online(effects);
        }
        if !was_online && online {
            effects.push(Effect::FetchDaemon);
        }
    }

    /// The daemon went away: dialogs close, since what they act on is gone,
    /// typing ends, and the log follows from its newest line, read at once.
    fn leave_online(&mut self, effects: &mut Vec<Effect>) {
        if matches!(self.dialog, Some(Dialog::Connect(_))) {
            effects.push(Effect::ConnectDetach);
        }
        self.dialog = None;
        self.stop_typing();
        self.daemon.copy = None;
        self.daemon.checks_copy = None;
        self.daemon.focus = DaemonBox::Log;
        self.daemon_follow();
        effects.push(Effect::ReadDaemonLog {
            from: self.daemon.log_position,
        });
    }

    /// The daemon is not online and the TUI has shown lanes before: the
    /// unavailable screen replaces the body and takes the keys.
    pub fn unavailable(&self) -> bool {
        self.loaded && self.daemon_state != DaemonState::Online
    }

    /// Now, on [`App::clock`].
    pub fn now(&self) -> web_time::Instant {
        self.clock.unwrap_or_else(web_time::Instant::now)
    }

    /// Reports a daemon-tab failure unless it repeats the last one.
    fn report_daemon_once(&mut self, what: &str, worded: Worded) {
        let line = format!("{what}: {}", worded.one_line());
        if self.daemon.last_error.as_ref() != Some(&line) {
            self.daemon.last_error = Some(line);
            self.report(what, None, worded);
        }
    }

    /// True while a clean of `lane` is in flight.
    pub fn is_cleaning(&self, lane: &str) -> bool {
        self.cleaning.contains(lane)
    }

    // ---- errors -----------------------------------------------------------

    /// The single path for every failure: the error list, the header notice
    /// and, when it has one, the target's badge and details.
    pub fn report(&mut self, what: &str, target: Option<Target>, worded: Worded) {
        let what = text::clean(what);
        let state = target.as_ref().and_then(|t| self.target_state(t));
        let entry = ErrorEntry {
            what: what.clone(),
            target: target.clone(),
            worded,
            state,
        };
        self.notice = Some(Notice {
            text: format!("{what} failed: {}", entry.worded.one_line()),
            error: true,
        });
        self.notice_ticks = ERROR_TICKS;
        self.refusal = None;
        if let Some(target) = target {
            self.target_errors.insert(target, entry.clone());
        }
        self.errors.push_front(entry);
        self.errors.truncate(MAX_ERRORS);
        // The error being read stays on screen; the title's count shows the new one.
        if let Some(Dialog::Errors(state)) = self.dialog.as_mut() {
            state.index = (state.index + 1).min(self.errors.len() - 1);
        }
    }

    /// The last failed action on a lane or unit, while it still applies.
    pub fn target_error(&self, target: &Target) -> Option<&ErrorEntry> {
        self.target_errors.get(target)
    }

    /// The daemon state of a target, if it is still listed.
    fn target_state(&self, target: &Target) -> Option<String> {
        let lane = self
            .lanes
            .iter()
            .find(|lane| lane.reference == target_lane(target))?;
        match target {
            Target::Lane(_) => Some(lane.state.clone()),
            Target::Unit {
                lane: reference,
                unit,
            } => lane
                .units
                .iter()
                .find(|u| u.name == *unit)
                .map(|u| u.state.clone())
                .or_else(|| {
                    // A listed task that has not run since the daemon started has
                    // no unit, but its row is still there to carry the error.
                    self.task_info(reference, unit).map(|task| {
                        task.last_run
                            .as_ref()
                            .map_or_else(|| "not run".to_owned(), |run| run.state.clone())
                    })
                })
                .or_else(|| {
                    // The list reloads after a config edit, often the fix for the
                    // error itself; until it is back the task may still exist.
                    matches!(self.tasks.get(reference), Some(Tasks::Loading))
                        .then(|| "loading".to_owned())
                }),
        }
    }

    /// Drops badges for targets that are gone or became healthy since the failure.
    fn prune_target_errors(&mut self) {
        let states: HashMap<Target, Option<String>> = self
            .target_errors
            .keys()
            .map(|target| (target.clone(), self.target_state(target)))
            .collect();
        self.target_errors.retain(
            |target, entry| match states.get(target).cloned().flatten() {
                None => false,
                Some(state) => {
                    let changed = entry.state.as_deref() != Some(state.as_str());
                    !(changed && matches!(state.as_str(), "ready" | "running"))
                }
            },
        );
    }

    // ---- connection -------------------------------------------------------

    /// Marks the connection lost and schedules one retry with backoff. The
    /// first loss goes to the error list when nothing announced it; an
    /// announced stop or restart moves on to its next state instead.
    ///
    /// A daemon on another protocol is no loss: a newer one closes the TUI
    /// so the binary runs the TUI installed now (when that one is newer than
    /// this TUI; otherwise it is a loss after all), an older one shows the
    /// unavailable screen with what fixes it, and retries in case someone
    /// else restarts it.
    fn lost_connection(&mut self, reason: Option<&ApiError>, effects: &mut Vec<Effect>) {
        let outdated = match reason {
            Some(ApiError::Incompatible { peer })
                if peer.protocol > devlanes_proto::PROTOCOL_VERSION =>
            {
                if !self.reload_refused {
                    self.reload(Some(peer.clone()), effects);
                    return;
                }
                None
            }
            Some(ApiError::Incompatible { peer }) => Some(text::clean(&peer.version)),
            _ => None,
        };
        let attempt = match self.connection {
            Connection::Reconnecting { attempt } => attempt.saturating_add(1),
            _ => {
                if self.daemon_state == DaemonState::Online && outdated.is_none() {
                    let worded = match reason {
                        Some(error) => words::api(error),
                        None => Worded::local("the daemon closed live updates"),
                    };
                    self.report("daemon connection", None, worded);
                }
                0
            }
        };
        self.connection = Connection::Reconnecting { attempt };
        let cause = match outdated {
            Some(version) => Cause::Outdated(version),
            None => Cause::Lost,
        };
        self.daemon_moved(cause, effects);
        if !self.reconnect_pending {
            self.reconnect_pending = true;
            let after_ms = (250u64 << attempt.min(5)).min(MAX_BACKOFF_MS);
            effects.push(Effect::ScheduleReconnect { after_ms });
        }
    }

    /// Reports a request failure; a lost connection also starts reconnecting.
    /// A failed action keeps its target either way, so the row shows what failed.
    fn api_error(
        &mut self,
        what: &str,
        target: Option<Target>,
        error: ApiError,
        effects: &mut Vec<Effect>,
    ) {
        if error.is_disconnect() && target.is_none() {
            self.lost_connection(Some(&error), effects);
            return;
        }
        self.report(what, target, words::api(&error));
        if error.is_disconnect() {
            self.lost_connection(Some(&error), effects);
        }
    }

    /// Re-opens the attach stream after the daemon or the unit came back,
    /// keeping its role and the focus.
    fn reattach_if_closed(&mut self, effects: &mut Vec<Effect>) {
        let closed = self
            .attached
            .as_ref()
            .is_some_and(|a| matches!(a.state, AttachState::Closed | AttachState::Failed(_)));
        if closed {
            self.reopen_attach(effects);
        }
    }

    // ---- events -----------------------------------------------------------

    /// Follows a `lane.phase` event in the lane's phase list. A new
    /// `start_id` begins a new list. Applying the same event twice changes
    /// nothing, since the start's own stream repeats the subscription's events.
    fn track_phase(&mut self, data: &Value) {
        let field = |key: &str| data.get(key).and_then(Value::as_str).map(text::clean);
        let (Some(lane), Some(phase), Some(state)) =
            (field("lane"), field("phase"), field("state"))
        else {
            return;
        };
        let start = data.get("start_id").and_then(Value::as_u64);
        let phases = self.phases.entry(lane).or_default();
        if start.is_some() && phases.start_id != start {
            // Another start of the lane may still run.
            let running = std::mem::take(&mut phases.running);
            *phases = LanePhases {
                start_id: start,
                running,
                ..LanePhases::default()
            };
        }
        let detail = devlanes_term::phase_detail(data);
        match phases.steps.iter_mut().find(|step| step.phase == phase) {
            Some(step) => {
                // Progress and the services milestone keep the phase running;
                // only an end changes the state.
                if !matches!(state.as_str(), "progress" | "ready") {
                    step.state = state;
                }
                if detail.is_some() {
                    step.detail = detail;
                }
            }
            None => phases.steps.push(PhaseStep {
                phase,
                state: if matches!(state.as_str(), "progress" | "ready") {
                    "started".into()
                } else {
                    state
                },
                detail,
                seconds: 0,
            }),
        }
    }

    /// Forgets every running start after events may have been lost, so a
    /// missed `start.ended` holds no crash back. A start still running is
    /// counted again from its next `lane.phase` event.
    fn forget_running_starts(&mut self) {
        for phases in self.phases.values_mut() {
            phases.running.clear();
        }
    }

    /// Counts the start of a `lane.phase` event as running, when the daemon
    /// sends `start.ended`. Callers pass the subscription's events, and the
    /// start request's only while [`App::request_events_count`].
    fn track_start(&mut self, data: &Value) {
        if !self.tracks_starts {
            return;
        }
        let (Some(lane), Some(id)) = (
            data.get("lane").and_then(Value::as_str).map(text::clean),
            data.get("start_id").and_then(Value::as_u64),
        ) else {
            return;
        };
        self.phases
            .entry(lane)
            .or_default()
            .running
            .entry(id)
            .or_insert_with(web_time::Instant::now);
    }

    /// Applies a subscription event to the cached lanes.
    fn event(&mut self, event: Event, effects: &mut Vec<Effect>) {
        if event.event == events::PHASE {
            self.track_phase(&event.data);
            self.track_start(&event.data);
        }
        let clients = event.event == devlanes_proto::remote::CLIENTS_EVENT;
        // Link states, warnings and `remote.mirror.changed` all change what
        // `host.list` says; the clients of this machine as a box do not.
        if (event.event.starts_with("remote.") && !clients) || event.event == events::RESYNC {
            self.fetch_boxes(effects);
        }
        // Only the boxes view shows the clients; opening it fetches them.
        if (clients || event.event == events::RESYNC) && self.view == View::Boxes {
            self.fetch_clients(effects);
        }
        match event.event.as_str() {
            events::RESYNC => {
                self.forget_running_starts();
                effects.push(Effect::Refresh);
            }
            events::START_ENDED => self.start_ended(&event.data, effects),
            // A forgotten box's last state: a throwaway box the daemon gave
            // up on leaves the list, and the notice says so.
            devlanes_proto::remote::STATE_EVENT
                if event.data.get("forgotten").and_then(Value::as_bool) == Some(true) =>
            {
                let field = |key: &str| event.data.get(key).and_then(Value::as_str);
                let host = text::clean(field("host").unwrap_or_default());
                let removed = event.data.get("removed_synced").and_then(Value::as_bool);
                self.set_notice(forgotten_notice(
                    &host,
                    removed == Some(true),
                    field("kept_synced"),
                ));
            }
            // A local lane that starts takes its hostnames back from the box
            // chosen for it, which deletes that choice.
            devlanes_proto::remote::WARNING_EVENT
                if event.data.get("code").and_then(Value::as_str) == Some("choice_cleared") =>
            {
                let field = |key: &str| event.data.get(key).and_then(Value::as_str);
                let message = warning_message(&event.data).or_else(|| {
                    let (lane, host) = (field("lane")?, field("host")?);
                    // Another project's lane may be the one that clashes.
                    let local = field("local_lane").unwrap_or(lane);
                    Some(format!(
                        "{local} started on this machine, so {host}'s {lane} is no longer mirrored or chosen"
                    ))
                });
                if let Some(message) = message {
                    self.set_notice(message);
                }
            }
            // The one notice of a switch, whichever client asked for it.
            devlanes_proto::remote::WARNING_EVENT
                if event.data.get("code").and_then(Value::as_str) == Some("lane_switched") =>
            {
                let field = |key: &str| event.data.get(key).and_then(Value::as_str);
                let message = warning_message(&event.data).or_else(|| {
                    let lane = field("lane")?;
                    Some(format!(
                        "{lane} now comes from {}",
                        field("to").unwrap_or("this machine")
                    ))
                });
                if let Some(message) = message {
                    self.set_notice(message);
                }
            }
            events::DAEMON_STOPPING => {
                // Every subscriber hears it, whoever asked; this TUI's own
                // stop reports the same steps again, which changes nothing.
                if let Ok(step) = serde_json::from_value(event.data.clone()) {
                    self.daemon_moved(Cause::Progress(restart::Progress::Step(step)), effects);
                }
            }
            events::LANE_CHANGED => {
                let lane = event
                    .data
                    .get("lane")
                    .cloned()
                    .map(serde_json::from_value::<LaneSummary>);
                let Some(Ok(lane)) = lane else {
                    // A payload this client cannot read means the cache may be stale.
                    effects.push(Effect::Refresh);
                    return;
                };
                let reference = lane.reference.clone();
                match self
                    .lanes
                    .iter_mut()
                    .find(|l| l.reference == lane.reference)
                {
                    Some(existing) => *existing = lane,
                    None => self.lanes.push(lane),
                }
                sort_lanes(&mut self.lanes);
                self.keep_optimistic(Some(&reference));
                self.after_change(effects);
            }
            events::LANE_REMOVED => {
                if let Some(reference) = event.data.get("lane").and_then(Value::as_str) {
                    self.lanes.retain(|lane| lane.reference != reference);
                    self.after_change(effects);
                }
            }
            events::UNIT_CHANGED => {
                let unit = event
                    .data
                    .get("unit")
                    .cloned()
                    .map(serde_json::from_value::<UnitSummary>);
                let Some(Ok(unit)) = unit else {
                    effects.push(Effect::Refresh);
                    return;
                };
                let Some(lane) = self.lanes.iter_mut().find(|l| l.reference == unit.lane) else {
                    effects.push(Effect::Refresh);
                    return;
                };
                let is_attached = self
                    .attached
                    .as_ref()
                    .is_some_and(|a| a.lane == unit.lane && a.unit == unit.name && !a.container);
                // The daemon reported this unit: its state replaces the local `queued`.
                self.optimistic
                    .remove(&(unit.lane.clone(), unit.name.clone()));
                match lane.units.iter_mut().find(|u| u.name == unit.name) {
                    Some(existing) => *existing = unit,
                    None => {
                        lane.units.push(unit);
                        sort_units(&mut lane.units);
                    }
                }
                if is_attached {
                    // A restart starts a new PTY; reopen a stream that ended with the old one.
                    self.reattach_if_closed(effects);
                }
                self.after_change(effects);
            }
            events::PHASE if event.data.get("state").and_then(Value::as_str) == Some("failed") => {
                let lane = text::clean(
                    event
                        .data
                        .get("lane")
                        .and_then(Value::as_str)
                        .unwrap_or("lane"),
                );
                // This TUI's own action reports the same failure when it returns.
                if self.pending.contains_key(&lane) {
                    return;
                }
                let phase = text::clean(
                    event
                        .data
                        .get("phase")
                        .and_then(Value::as_str)
                        .unwrap_or("start"),
                );
                let worded = event
                    .data
                    .get("reason")
                    .cloned()
                    .and_then(|reason| serde_json::from_value::<RpcError>(reason).ok())
                    .map_or_else(
                        || Worded::local(&format!("{phase} failed")),
                        |reason| words::rpc(&reason),
                    );
                self.report(&format!("{phase} {lane}"), Some(Target::Lane(lane)), worded);
            }
            _ => {}
        }
    }

    /// Keeps selection, list scroll, task lists and the attach stream
    /// consistent with the lanes.
    fn after_change(&mut self, effects: &mut Vec<Effect>) {
        self.watch(effects);
        let lane_known = self
            .selected
            .as_ref()
            .is_some_and(|s| self.lane(&s.lane).is_some());
        if !lane_known {
            // A lane that went away (cleaned, removed) leaves the selection
            // in its project, on the lane numbered closest to it.
            let neighbour = self
                .selected
                .as_ref()
                .and_then(|s| self.neighbour_of(&s.lane));
            self.selected = neighbour
                .or_else(|| self.initial_lane())
                .map(|lane| Selected {
                    row: self.default_row(&lane),
                    lane,
                });
            if self.selected.is_some() {
                self.reopen_lane = None;
            }
        }
        if let Some(lane) = self.selected.as_ref().map(|s| s.lane.clone()) {
            self.auto_fold(&lane);
            let rows = self.rows();
            let row = self.selected.as_ref().map(|s| s.row.clone());
            // The lane itself is selected through its title, not a row.
            if let Some(row) = row
                && row != RowId::WholeLane
                && !rows.iter().any(|r| r.id == row)
            {
                // A task that just ran becomes a unit, and the other way round.
                let twin = match &row {
                    RowId::Unit(name) => Some(RowId::Task(name.clone())),
                    RowId::Task(name) => Some(RowId::Unit(name.clone())),
                    _ => None,
                }
                .filter(|twin| rows.iter().any(|r| r.id == *twin));
                // Else the innermost header still shown, else the first row.
                let nodes = self.nodes();
                let fallback = twin
                    .into_iter()
                    .chain(tree::parents(&nodes, &row))
                    .into_iter()
                    .find(|parent| rows.iter().any(|r| r.id == *parent))
                    .or_else(|| {
                        // Under a filter: the first match.
                        self.filter.as_ref().and_then(|_| {
                            rows.iter()
                                .find(|r| r.folded.is_none() && !matches!(r.id, RowId::Gap(_)))
                                .map(|r| r.id.clone())
                        })
                    })
                    .unwrap_or(RowId::WholeLane);
                if let Some(selected) = self.selected.as_mut() {
                    selected.row = fallback;
                }
            }
            self.remember();
            self.want_tasks(&lane, effects);
        }
        self.prune_target_errors();
        self.clamp_monitor();
        self.ensure_visible();
        self.sync_attach(effects);
    }

    /// The lane to open on: the one the TUI this one replaces showed, else the
    /// daemon's `here` (the directory's own lane) when listed, else the first
    /// home lane with something running, else the first home lane; without home
    /// lanes, the first project with something running, else the first lane.
    fn initial_lane(&self) -> Option<String> {
        if let Some(lane) = &self.reopen_lane
            && self.lane(lane).is_some()
        {
            return Some(lane.clone());
        }
        if let Some(here) = &self.home.here
            && self.lanes.iter().any(|lane| lane.reference == *here)
        {
            return Some(here.clone());
        }
        let home: Vec<&LaneSummary> = self
            .lanes
            .iter()
            .filter(|lane| self.home.lanes.contains(&lane.reference))
            .collect();
        let candidates: Vec<&LaneSummary> = if home.is_empty() {
            self.lanes.iter().collect()
        } else {
            home.clone()
        };
        let running = candidates
            .iter()
            .copied()
            .find(|lane| lane.units.iter().any(|u| is_active(&u.state)));
        if !home.is_empty() {
            return running
                .or(home.first().copied())
                .map(|lane| lane.reference.clone());
        }
        // Box lanes only when this machine has none of its own.
        running
            .or(self.lanes.first())
            .or(self.boxes.lanes.first().map(|lane| &lane.summary))
            .map(|lane| lane.reference.clone())
    }

    /// Every lane the list can show: this machine's, then the boxes'.
    pub fn all_lanes(&self) -> impl Iterator<Item = &LaneSummary> {
        self.lanes
            .iter()
            .chain(self.boxes.lanes.iter().map(|lane| &lane.summary))
    }

    /// A lane by reference, local or of a box.
    pub fn lane(&self, reference: &str) -> Option<&LaneSummary> {
        self.all_lanes().find(|lane| lane.reference == reference)
    }

    /// The box lane `reference` (`acme@1 @hetzner`). `None` for this
    /// machine's lanes.
    pub fn lane_box(&self, reference: &str) -> Option<&crate::boxes::BoxLane> {
        self.boxes
            .lanes
            .iter()
            .find(|lane| lane.summary.reference == reference)
    }

    /// The box behind the box lane `reference`, with the lane's own reference
    /// on the box (`acme@1`). `None` for this machine's lanes.
    pub fn box_lane(&self, reference: &str) -> Option<(&crate::boxes::BoxHost, String)> {
        let lane = self.lane_box(reference)?;
        let host = self
            .boxes
            .hosts
            .iter()
            .find(|host| host.host == lane.host)?;
        Some((host, lane.lane.clone()))
    }

    /// Why lane `reference` is not mirrored here. `None` while it is, or
    /// while no box lane clashes with it.
    pub fn grey(&self, reference: &str) -> Option<Grey> {
        if let Some((host, lane)) = self.box_lane(reference) {
            let skipped = host.skipped(&lane)?;
            return Some(Grey {
                serving: skipped.serving().to_owned(),
                winner: skipped.served_by().map(str::to_owned),
                lane,
                host: Some(host.host.clone()),
                can_use: skipped.can_use,
                cause: skipped.cause.clone(),
                holds: skipped.holds.clone(),
                containers: skipped.containers_commands(),
                reason: skipped.reason.clone(),
            });
        }
        let yielded = self.boxes.yielded.iter().find(|y| y.lane == reference)?;
        // `yielded_local_lanes` names the box only: its lane is the route
        // there for one of this lane's hostnames, else the lane chosen for it.
        let winner = self.boxes.hosts.iter().find(|h| h.host == yielded.winner);
        let serving = winner.and_then(|winner| {
            let local = self.lanes.iter().find(|l| l.reference == reference);
            winner
                .routes
                .iter()
                .find(|route| local.is_some_and(|local| serves_host(local, &route.host)))
                .map(|route| route.lane.clone())
                .or_else(|| {
                    (winner.chosen_lanes.len() == 1).then(|| winner.chosen_lanes[0].clone())
                })
        });
        Some(Grey {
            lane: yielded.lane.clone(),
            host: None,
            winner: Some(yielded.winner.clone()),
            serving: serving.unwrap_or_else(|| yielded.lane.clone()),
            can_use: true,
            cause: Some("box_chosen".into()),
            holds: None,
            containers: Vec::new(),
            reason: String::new(),
        })
    }

    /// Whether lane `reference` is the one in use for hostnames that a grey
    /// lane also has, so the lanes table can say which one is live.
    pub fn in_use(&self, reference: &str) -> bool {
        if self.grey(reference).is_some() {
            return false;
        }
        let (host, own) = match self.lane_box(reference) {
            Some(lane) => (Some(lane.host.as_str()), lane.lane.as_str()),
            None => (None, reference),
        };
        self.all_lanes()
            .filter_map(|lane| self.grey(&lane.reference))
            .any(|grey| grey.winner.as_deref() == host && grey.serving == own)
    }

    /// This machine's lane that serves one of `hosts`: a unit URL naming it,
    /// or the lane's domain it falls under. Only for daemons without
    /// `remote.use`, which name no lane in use.
    pub fn local_lane_serving(&self, hosts: &[String]) -> Option<String> {
        self.lanes
            .iter()
            .find(|lane| hosts.iter().any(|host| serves_host(lane, host)))
            .map(|lane| lane.reference.clone())
    }

    /// The box lane `reference` runs on, `None` for this machine's lanes.
    fn host_of_lane(&self, reference: &str) -> Option<&str> {
        self.lane_box(reference).map(|lane| lane.host.as_str())
    }

    /// Whether a spinner is on screen somewhere, so the runtime redraws often.
    pub fn spinning(&self) -> bool {
        if matches!(&self.dialog, Some(Dialog::Connect(dialog)) if dialog.busy())
            || matches!(
                self.daemon_state,
                DaemonState::Stopping { .. } | DaemonState::Starting { .. }
            )
        {
            return true;
        }
        self.all_lanes().any(|lane| {
            matches!(lane.state.as_str(), "starting" | "stopping")
                || lane.units.iter().any(|u| {
                    matches!(u.state.as_str(), "starting" | "stopping")
                        || (u.state == "running"
                            && matches!(
                                tree::role(u),
                                tree::Role::Task | tree::Role::Setup | tree::Role::Teardown
                            ))
                })
        })
    }

    /// Opens where the TUI this one replaces was: its lane the first time
    /// lanes load, its view now. Unknown names are ignored.
    pub fn reopen(&mut self, reopen: &crate::Reopen, effects: &mut Vec<Effect>) {
        self.reopen_lane.clone_from(&reopen.lane);
        if let Some(view) = reopen.view.as_deref().and_then(View::parse)
            && view != self.view
        {
            self.set_view(view, effects);
        }
    }

    /// Why the TUI closed, with where to open again: the lane and view on
    /// screen now. `None` after a plain quit.
    pub fn relaunch(&self) -> Option<crate::Relaunch> {
        let reopen = crate::Reopen {
            lane: self.selected.as_ref().map(|selected| selected.lane.clone()),
            view: Some(self.view.name().to_owned()),
        };
        self.exit.map(|reason| (reason, reopen))
    }

    /// Where the selection starts in a lane: the row selected there last,
    /// else the first problem, else the whole lane when it is stopped or
    /// starting, else its first service.
    fn default_row(&self, lane: &str) -> RowId {
        if let Some(row) = self.remembered.get(lane) {
            return row.clone();
        }
        let Some(summary) = self.lane(lane) else {
            return RowId::WholeLane;
        };
        if let Some(problem) = summary.units.iter().find(|u| tree::is_problem(u)) {
            return RowId::Unit(problem.name.clone());
        }
        if matches!(summary.state.as_str(), "running" | "failed") {
            let nodes = self.lane_tree(summary, None);
            if let Some(first) = nodes
                .iter()
                .find(|node| node.id == RowId::Section(Section::Services))
                .and_then(|node| node.leaves().into_iter().next())
            {
                return first;
            }
        }
        RowId::WholeLane
    }

    /// Stores the selection as the lane's and the project's last.
    fn remember(&mut self) {
        let Some(selected) = self.selected.clone() else {
            return;
        };
        if let Some(project) = self.lane(&selected.lane).map(|lane| lane.project.clone()) {
            self.project_lane.insert(project, selected.lane.clone());
        }
        self.remembered.insert(selected.lane, selected.row);
    }

    /// Asks for the lane's task list the first time it shows, and again
    /// after its config changed.
    fn want_tasks(&mut self, lane: &str, effects: &mut Vec<Effect>) {
        // A box lane's tasks are its registry's; this daemon has no config for it.
        if self.box_lane(lane).is_some() {
            return;
        }
        let changed = self
            .lanes
            .iter()
            .find(|l| l.reference == lane)
            .is_some_and(|l| l.config_changed);
        let stale = match self.tasks.get(lane) {
            None => true,
            // A changed config may define other tasks; fetch once per change.
            Some(Tasks::Loaded(_)) => changed && !self.tasks_refreshed.contains(lane),
            Some(_) => false,
        };
        if stale {
            if changed {
                self.tasks_refreshed.insert(lane.to_owned());
            }
            self.tasks.insert(lane.to_owned(), Tasks::Loading);
            effects.push(Effect::FetchTasks { lane: lane.into() });
        }
        if !changed {
            self.tasks_refreshed.remove(lane);
        }
    }

    /// The task list of `lane` when it loaded.
    pub fn task_list(&self, lane: &str) -> Option<&[TaskInfo]> {
        match self.tasks.get(lane) {
            Some(Tasks::Loaded(tasks)) => Some(tasks),
            _ => None,
        }
    }

    /// What `task.list` says about task `name` in `lane`.
    pub fn task_info(&self, lane: &str, name: &str) -> Option<&TaskInfo> {
        self.task_list(lane)?.iter().find(|task| task.name == name)
    }

    // ---- tree -------------------------------------------------------------

    /// Project names in tab order: this machine's, then those only boxes
    /// run. A box lane joins the tab of the project with its name.
    pub fn projects(&self) -> Vec<String> {
        let mut projects: Vec<String> = Vec::new();
        for lane in self.all_lanes() {
            if !projects.contains(&lane.project) {
                projects.push(lane.project.clone());
            }
        }
        projects
    }

    /// The project of the selected lane.
    pub fn project(&self) -> Option<&str> {
        self.selected_lane().map(|lane| lane.project.as_str())
    }

    /// The lanes of the project shown, in chip order: by number, this
    /// machine's lane first, then the boxes' by name.
    pub fn project_lanes(&self) -> Vec<&LaneSummary> {
        let Some(project) = self.project() else {
            return Vec::new();
        };
        // Lanes that exist; a worktree without one is not a lane to switch to.
        let mut lanes: Vec<&LaneSummary> = self
            .all_lanes()
            .filter(|l| l.project == project && l.index.is_some())
            .collect();
        // `None` sorts first, so this machine's lane leads its number.
        lanes.sort_by_key(|lane| (lane.index, self.host_of_lane(&lane.reference)));
        lanes
    }

    /// Whether lanes `a` and `b` run on the same machine: both here, or both
    /// on one box.
    fn same_machine(&self, a: &LaneSummary, b: &LaneSummary) -> bool {
        self.host_of_lane(&a.reference) == self.host_of_lane(&b.reference)
    }

    /// The selected lane's rows as a tree, filtered.
    pub fn nodes(&self) -> Vec<Node> {
        let Some(lane) = self.selected_lane() else {
            return Vec::new();
        };
        let filter = self.filter.as_ref().map(|f| f.text.as_str());
        self.lane_tree(lane, filter)
    }

    /// A lane's tree with the project's shared containers.
    fn lane_tree(&self, lane: &LaneSummary, filter: Option<&str>) -> Vec<Node> {
        let shared = self.shared_containers(lane);
        tree::tree(lane, &shared, self.task_list(&lane.reference), filter)
    }

    /// The shared containers of `lane`'s project, once each, from whichever
    /// of its lanes reports them, so every lane lists them even when its own
    /// infra is not up. Only lanes on `lane`'s machine count: a box lane in
    /// the same tab shares nothing with this machine's.
    pub fn shared_containers(&self, lane: &LaneSummary) -> Vec<devlanes_proto::ContainerSummary> {
        let mut shared: Vec<devlanes_proto::ContainerSummary> = Vec::new();
        for container in self
            .all_lanes()
            .filter(|other| other.project == lane.project && self.same_machine(lane, other))
            .flat_map(|lane| lane.containers.iter())
            .filter(|c| c.shared)
        {
            if !shared.iter().any(|c| c.name == container.name) {
                shared.push(container.clone());
            }
        }
        shared.sort_by(|a, b| a.name.cmp(&b.name));
        shared
    }

    /// A container by name: the lane's own, else a shared one another lane
    /// of the project reports.
    pub fn find_container(
        &self,
        lane: &LaneSummary,
        name: &str,
    ) -> Option<devlanes_proto::ContainerSummary> {
        lane.containers
            .iter()
            .find(|c| c.name == name)
            .cloned()
            .or_else(|| {
                self.shared_containers(lane)
                    .into_iter()
                    .find(|c| c.name == name)
            })
    }

    /// The selected lane's visible rows.
    pub fn rows(&self) -> Vec<Row> {
        let Some(lane) = self.selected.as_ref().map(|s| s.lane.clone()) else {
            return Vec::new();
        };
        let filtering = self.filter.as_ref().is_some_and(|f| !f.text.is_empty());
        let selected = self.selected.as_ref().map(|s| s.row.clone());
        with_gaps(tree::flatten(
            &self.nodes(),
            &|node| self.fold_decision(&lane, node, selected.as_ref()),
            filtering,
        ))
    }

    /// A fold the user made; else a group holding the selection stays open
    /// (a unit that stops moves into `stopped` and must stay in sight); else
    /// a fold the first layout made, unless the group now holds a problem.
    fn fold_decision(&self, lane: &str, node: &Node, selected: Option<&RowId>) -> Option<bool> {
        let id = &node.id;
        if let Some(fold) = self.folds.get(lane).and_then(|folds| folds.get(id)) {
            return Some(*fold);
        }
        if let Some(selected) = selected
            && *selected != *id
            && node.leaves().contains(selected)
        {
            return Some(false);
        }
        let auto = self
            .auto_folds
            .get(lane)
            .is_some_and(|folds| folds.contains(id));
        (auto && !self.holds_problem(lane, id)).then_some(true)
    }

    /// Whether a header holds a unit with a problem or a failed action.
    fn holds_problem(&self, lane: &str, id: &RowId) -> bool {
        let Some(summary) = self.lane(lane) else {
            return false;
        };
        let nodes = self.lane_tree(summary, None);
        let Some(node) = tree::headers(&nodes).into_iter().find(|n| n.id == *id) else {
            return false;
        };
        node.leaves()
            .iter()
            .any(|leaf| self.is_problem_row(summary, leaf))
    }

    /// Whether a row is a problem: a failed or orphaned unit, or a failed action.
    fn is_problem_row(&self, lane: &LaneSummary, row: &RowId) -> bool {
        let name = match row {
            RowId::Unit(name) | RowId::Task(name) => name,
            _ => return false,
        };
        let target = Target::Unit {
            lane: lane.reference.clone(),
            unit: name.clone(),
        };
        self.target_errors.contains_key(&target)
            || lane
                .units
                .iter()
                .any(|u| u.name == *name && tree::is_problem(u))
    }

    /// The first time a lane shows and does not fit, its largest healthy
    /// groups fold, one after another, until it does.
    fn auto_fold(&mut self, lane: &str) {
        if self.auto_folds.contains_key(lane) {
            return;
        }
        let Some(summary) = self.lane(lane) else {
            return;
        };
        if summary.units.is_empty() {
            return;
        }
        let height = self.list_height();
        let nodes = self.lane_tree(summary, None);
        let user = self.folds.get(lane).cloned().unwrap_or_default();
        let selected = self.selected.as_ref().map(|s| s.row.clone());
        let mut folded: HashSet<RowId> = HashSet::new();
        let count = |folded: &HashSet<RowId>| {
            with_gaps(tree::flatten(
                &nodes,
                &|node| {
                    user.get(&node.id)
                        .copied()
                        .or(folded.contains(&node.id).then_some(true))
                },
                false,
            ))
            .len()
        };
        // Groups, and the tasks and infra sections; services stay open, they
        // are what the list is for.
        let foldable = |id: &RowId| {
            matches!(
                id,
                RowId::Group(..) | RowId::Section(tree::Section::Tasks | tree::Section::Infra)
            )
        };
        let mut candidates: Vec<&Node> = tree::headers(&nodes)
            .into_iter()
            .filter(|node| foldable(&node.id) && !node.folded_by_default)
            .filter(|node| !user.contains_key(&node.id))
            .filter(|node| {
                let leaves = node.leaves();
                !leaves.iter().any(|leaf| self.is_problem_row(summary, leaf))
                    && selected.as_ref().is_none_or(|s| !leaves.contains(s))
            })
            .collect();
        candidates.sort_by_key(|node| std::cmp::Reverse(node.leaves().len()));
        for node in candidates {
            if height == 0 || count(&folded) <= height {
                break;
            }
            folded.insert(node.id.clone());
        }
        self.auto_folds.insert(lane.to_owned(), folded);
    }

    /// Index of the selected row in [`App::rows`].
    pub fn selected_row(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.rows().iter().position(|row| row.id == selected.row)
    }

    /// The selected row's identity.
    pub fn selected_id(&self) -> Option<&RowId> {
        self.selected.as_ref().map(|s| &s.row)
    }

    /// The lane shown.
    pub fn selected_lane(&self) -> Option<&LaneSummary> {
        let reference = &self.selected.as_ref()?.lane;
        self.lane(reference)
    }

    /// The selected unit, when a unit row is selected.
    pub fn selected_unit(&self) -> Option<&UnitSummary> {
        let RowId::Unit(unit) = &self.selected.as_ref()?.row else {
            return None;
        };
        self.selected_lane()?.units.iter().find(|u| u.name == *unit)
    }

    /// Selects `row` in the shown lane.
    fn select_row(&mut self, row: RowId, effects: &mut Vec<Effect>) {
        if let Some(selected) = self.selected.as_mut() {
            selected.row = row;
        }
        self.remember();
        self.ensure_visible();
        self.sync_attach(effects);
    }

    /// `t` and `i`: the tasks or infra header of the shown lane.
    fn select_section(&mut self, section: tree::Section, effects: &mut Vec<Effect>) {
        let id = RowId::Section(section);
        if self.rows().iter().any(|row| row.id == id) {
            self.select_row(id, effects);
        } else {
            self.set_notice(format!("this lane has no {}", section.name()));
        }
    }

    /// Moves the selection by `delta` rows, over the blank rows between
    /// sections.
    fn move_selection(&mut self, delta: isize, effects: &mut Vec<Effect>) {
        let rows = self.rows();
        if rows.is_empty() {
            return;
        }
        // The lane title sits above the first row: k from the top selects
        // the lane, j from the lane the first row.
        let current = match self.selected_row() {
            Some(current) => current,
            None if delta > 0 => {
                let first = rows
                    .iter()
                    .position(|r| !matches!(r.id, RowId::Gap(_)))
                    .unwrap_or(0);
                let next = first.saturating_add_signed(delta - 1).min(rows.len() - 1);
                self.select_row(rows[next].id.clone(), effects);
                return;
            }
            None => return,
        };
        if delta < 0 && current.checked_add_signed(delta).is_none() {
            self.select_row(RowId::WholeLane, effects);
            return;
        }
        let mut next = current.saturating_add_signed(delta).min(rows.len() - 1);
        let step: isize = if delta < 0 { -1 } else { 1 };
        while matches!(rows[next].id, RowId::Gap(_)) {
            match next.checked_add_signed(step).filter(|n| *n < rows.len()) {
                Some(n) => next = n,
                // A gap at the end: step back the other way instead.
                None => {
                    next = next.saturating_add_signed(-step);
                    break;
                }
            }
        }
        self.select_row(rows[next].id.clone(), effects);
    }

    /// Shows `target`'s lane and selects its row, unfolding what hides it.
    pub fn select(&mut self, target: Selected, effects: &mut Vec<Effect>) {
        self.remember();
        let lane = target.lane.clone();
        let nodes = self
            .lane(&lane)
            .map(|summary| self.lane_tree(summary, None))
            .unwrap_or_default();
        for parent in tree::parents(&nodes, &target.row) {
            self.folds
                .entry(lane.clone())
                .or_default()
                .insert(parent, false);
        }
        if self.selected.as_ref().is_none_or(|s| s.lane != lane) {
            self.list_offset = 0;
        }
        self.selected = Some(target);
        self.after_change(effects);
    }

    /// Shows lane `lane` with the row selected there last.
    pub fn select_lane(&mut self, lane: &str, effects: &mut Vec<Effect>) {
        if self.selected.as_ref().is_some_and(|s| s.lane == lane) {
            return;
        }
        self.remember();
        let row = self.default_row(lane);
        self.list_offset = 0;
        self.selected = Some(Selected {
            lane: lane.into(),
            row,
        });
        self.after_change(effects);
    }

    /// Shows project `name` on the lane shown there last.
    pub fn select_project(&mut self, name: &str, effects: &mut Vec<Effect>) {
        self.view = View::Project;
        // The lane shown there last, unless it is gone since.
        let remembered = self
            .project_lane
            .get(name)
            .filter(|lane| self.lane(lane).is_some())
            .cloned();
        let lane = remembered.or_else(|| {
            self.all_lanes()
                .find(|lane| lane.project == name)
                .map(|lane| lane.reference.clone())
        });
        if let Some(lane) = lane {
            self.select_lane(&lane, effects);
        }
    }

    /// A lane of the project `gone` belonged to, numbered closest to it (the
    /// lower one on a tie), on the same machine when one is left there.
    /// `None` when that project has no lanes left.
    fn neighbour_of(&self, gone: &str) -> Option<String> {
        let project = self
            .project_lane
            .iter()
            .find(|(_, lane)| lane.as_str() == gone)
            .map(|(project, _)| project.clone())?;
        // The lane is gone, so its reference is all that says where it ran.
        let host = crate::boxes::host_of(gone);
        let lane = gone.split_once(" @").map_or(gone, |(lane, _)| lane);
        let target = lane
            .rsplit_once('@')
            .and_then(|(_, n)| n.parse::<i64>().ok())
            .unwrap_or(0);
        self.all_lanes()
            .filter(|lane| lane.project == project)
            .min_by_key(|lane| {
                let n = lane.index.map_or(i64::MAX / 2, i64::from);
                let elsewhere = self.host_of_lane(&lane.reference) != host;
                (elsewhere, (n - target).abs(), n)
            })
            .map(|lane| lane.reference.clone())
    }

    /// The previous or next project tab, wrapping.
    fn step_project(&mut self, delta: isize, effects: &mut Vec<Effect>) {
        let projects = self.projects();
        if projects.is_empty() {
            return;
        }
        let current = self
            .project()
            .and_then(|p| projects.iter().position(|name| name == p))
            .unwrap_or(0);
        let len = projects.len() as isize;
        let next = (current as isize + delta).rem_euclid(len) as usize;
        let name = projects[next].clone();
        self.select_project(&name, effects);
    }

    /// The previous or next lane of the project, stopping at the ends.
    fn step_lane(&mut self, delta: isize, effects: &mut Vec<Effect>) {
        let lanes: Vec<String> = self
            .project_lanes()
            .iter()
            .map(|lane| lane.reference.clone())
            .collect();
        let Some(current) = self
            .selected
            .as_ref()
            .and_then(|s| lanes.iter().position(|lane| *lane == s.lane))
        else {
            return;
        };
        let next = current.saturating_add_signed(delta).min(lanes.len() - 1);
        self.select_lane(&lanes[next].clone(), effects);
    }

    /// Problems of the project, in list order: failed and orphaned units,
    /// failed actions on units and on lanes.
    pub fn problems(&self) -> Vec<Selected> {
        let mut out = Vec::new();
        for lane in self.project_lanes() {
            if self
                .target_errors
                .contains_key(&Target::Lane(lane.reference.clone()))
            {
                out.push(Selected::lane(&lane.reference));
            }
            let nodes = self.lane_tree(lane, None);
            for row in tree::flatten(&nodes, &|_| Some(false), true) {
                if self.is_problem_row(lane, &row.id) {
                    out.push(Selected {
                        lane: lane.reference.clone(),
                        row: row.id,
                    });
                }
            }
        }
        out
    }

    /// Moves to the next (`forward`) or previous problem of the project.
    fn next_problem(&mut self, forward: bool, effects: &mut Vec<Effect>) {
        let problems = self.problems();
        if problems.is_empty() {
            self.set_notice("no problems in this project".into());
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|s| problems.iter().position(|p| p == s));
        let next = match (current, forward) {
            (Some(i), true) => (i + 1) % problems.len(),
            (Some(i), false) => (i + problems.len() - 1) % problems.len(),
            (None, true) => 0,
            (None, false) => problems.len() - 1,
        };
        self.select(problems[next].clone(), effects);
    }

    /// Scrolls the list so the selected row is visible.
    fn ensure_visible(&mut self) {
        let height = self.list_height();
        let Some(row) = self.selected_row() else {
            self.list_offset = 0;
            return;
        };
        if height == 0 {
            return;
        }
        let len = self.rows().len();
        if row < self.list_offset {
            self.list_offset = row;
        } else if row >= self.list_offset + height {
            self.list_offset = row + 1 - height;
        }
        self.list_offset = self.list_offset.min(len.saturating_sub(height));
    }

    /// Scrolls the list without moving the selection (the wheel).
    fn scroll_list(&mut self, delta: isize) {
        let height = self.list_height();
        let len = self.rows().len();
        self.list_offset = self
            .list_offset
            .saturating_add_signed(delta)
            .min(len.saturating_sub(height));
    }

    /// The screen's regions.
    pub fn areas(&self) -> Option<Areas> {
        self.areas_sized(self.size.0, self.size.1)
    }

    /// [`App::areas`] for a frame of `width` x `height`: the lane bar only
    /// when the project has several lanes and the top bar has project tabs;
    /// with one project, the lanes share the top bar.
    pub fn areas_sized(&self, width: u16, height: u16) -> Option<Areas> {
        areas_with(
            width,
            height,
            self.zoom,
            self.project_lanes().len() > 1 && self.projects().len() > 1,
        )
    }

    /// Rows that fit in the list.
    pub fn list_height(&self) -> usize {
        self.areas()
            .and_then(|a| a.list)
            .map_or(0, |list| usize::from(list.height))
    }

    /// Folds or unfolds a header row; the choice is kept for the session.
    fn toggle_fold(&mut self, id: &RowId, effects: &mut Vec<Effect>) {
        let Some(row) = self.rows().into_iter().find(|row| row.id == *id) else {
            return;
        };
        let Some(folded) = row.folded else {
            return;
        };
        let Some(lane) = self.selected.as_ref().map(|s| s.lane.clone()) else {
            return;
        };
        self.folds
            .entry(lane)
            .or_default()
            .insert(id.clone(), !folded);
        self.after_change(effects);
    }

    /// `h`: folds the selected header, or moves to the row's header.
    fn fold_or_parent(&mut self, effects: &mut Vec<Effect>) {
        let Some(id) = self.selected_id().cloned() else {
            return;
        };
        let row = self.rows().into_iter().find(|row| row.id == id);
        if row.as_ref().and_then(|row| row.folded) == Some(false) {
            self.toggle_fold(&id, effects);
            return;
        }
        if let Some(parent) = tree::parents(&self.nodes(), &id).into_iter().next() {
            self.select_row(parent, effects);
        }
    }

    // ---- attach -----------------------------------------------------------

    /// Attaches to the selected unit, or follows the selected container's
    /// logs, and detaches from anything else. An orphaned unit and an
    /// external port have no stream; the pane explains them instead.
    fn sync_attach(&mut self, effects: &mut Vec<Effect>) {
        let lane = self.selected.as_ref().map(|s| s.lane.clone());
        let on_box = lane
            .as_deref()
            .and_then(|lane| self.box_lane(lane))
            .map(|(host, lane)| BoxLog {
                host: host.host.clone(),
                lane,
            });
        let wanted = match on_box {
            // A box's services and tasks show their log when the daemon can
            // read it; its containers, and every unit on an older daemon,
            // show their details instead.
            Some(source) => self
                .selected_unit()
                .filter(|unit| {
                    self.remote_logs
                        && matches!(tree::role(unit), tree::Role::Service | tree::Role::Task)
                })
                .map(|unit| (unit.name.clone(), false, Some(source))),
            None => {
                let container = match self.selected_id() {
                    Some(RowId::Container(name)) => Some(name.clone()),
                    _ => None,
                };
                self.selected_unit()
                    .filter(|unit| !is_orphaned(unit) && tree::role(unit) != tree::Role::External)
                    .map(|unit| (unit.name.clone(), false, None))
                    .or(container.map(|name| (name, true, None)))
            }
        }
        .zip(lane)
        .map(|((name, container, remote), lane)| (lane, name, container, remote));
        let current = self.attached.as_ref().map(|a| {
            (
                a.lane.clone(),
                a.unit.clone(),
                a.container,
                a.remote.clone(),
            )
        });
        if wanted == current {
            return;
        }
        if self.attached.take().is_some() {
            effects.push(Effect::Detach);
        }
        self.focus = Focus::List;
        self.want_terminal = false;
        let Some((lane, name, container, remote)) = wanted else {
            return;
        };
        if let Some(remote) = remote {
            self.open_box_logs(lane, name, remote, effects);
        } else if container {
            self.open_container(lane, name, effects);
        } else {
            // Browsing only watches; focusing the pane or zooming takes the size.
            self.open_attach(lane, name, false, effects);
        }
    }

    /// A box unit's log stream could not open or broke off: the pane shows
    /// why above the unit's details. An older box gets the daemon's own
    /// words, which say what to update. A box that is away is said by the
    /// pane's banner, and a lost connection by the subscription, so neither
    /// is reported again.
    fn box_logs_failed(&mut self, generation: u64, error: ApiError) {
        let expected = error.is_disconnect() || self.daemon_state != DaemonState::Online;
        let Some(attached) = self.attached_mut(generation) else {
            return;
        };
        let mut worded = words::api(&error);
        if let ApiError::Rpc(rpc) = &error
            && rpc.code == "box_logs_unsupported"
            && let Some(message) = rpc.data.get("message").and_then(Value::as_str)
        {
            worded.summary = text::clean(message);
        }
        let what = attached
            .remote
            .as_ref()
            .map(|remote| box_log_what("follow", remote, &attached.unit));
        attached.held = None;
        attached.state = AttachState::Failed(worded.clone());
        if let Some(what) = what
            && !quiet_box_error(&error)
            && !expected
        {
            self.report(&what, None, worded);
        }
    }

    /// Follows the log of box unit `name` of box lane `lane` (the TUI's
    /// reference, `acme@1 @hetzner`), replacing the current stream. The
    /// grid is the log's part of the pane, under the unit's details.
    fn open_box_logs(
        &mut self,
        lane: String,
        name: String,
        remote: BoxLog,
        effects: &mut Vec<Effect>,
    ) {
        if self.attached.take().is_some() {
            effects.push(Effect::Detach);
        }
        let (columns, rows) = self.attach_size();
        self.generation += 1;
        let params = LogsParams {
            host: remote.host.clone(),
            lane: remote.lane.clone(),
            unit: name.clone(),
            tail: Some(LOG_PAGE),
            follow: true,
            styled: true,
            ..LogsParams::default()
        };
        self.attached = Some(Attached {
            generation: self.generation,
            lane,
            unit: name,
            state: AttachState::Opening,
            screen: TerminalScreen::for_lines(rows, columns),
            mode: PaneMode::Live,
            interactive: false,
            held: None,
            container: false,
            remote: Some(remote),
        });
        self.fit_box_log();
        effects.push(Effect::FollowBoxLogs {
            generation: self.generation,
            params,
        });
    }

    /// Sizes a box unit's log grid to its part of the pane, which changes
    /// with the details and banners above it. The lines wrap again; the
    /// box is not asked for anything.
    fn fit_box_log(&mut self) {
        let Some(size) = self.box_log_size() else {
            return;
        };
        if let Some(attached) = self.attached.as_mut().filter(|a| a.remote.is_some())
            && attached.screen.size() != size
        {
            attached.screen.resize(size.0, size.1);
            if let PaneMode::Copy(state) = &mut attached.mode {
                state.cursor.0 = state.cursor.0.min(size.0.saturating_sub(1));
                state.cursor.1 = state.cursor.1.min(size.1.saturating_sub(1));
            }
        }
    }

    /// Whether the pane shows the selected box unit's log, so keys and
    /// the mouse scroll and select it.
    pub fn box_log_shown(&self) -> bool {
        self.box_log_size().is_some()
            && self
                .attached
                .as_ref()
                .is_some_and(|a| !matches!(a.state, AttachState::Failed(_)))
    }

    /// The `(rows, columns)` of the selected box unit's log grid: the pane
    /// below the unit's details and the rule under them. `None` unless a box
    /// unit's log is attached and shown.
    pub fn box_log_size(&self) -> Option<(u16, u16)> {
        let attached = self.attached.as_ref().filter(|a| a.remote.is_some())?;
        let selected = self.selected.as_ref()?;
        if selected.lane != attached.lane || selected.row != RowId::Unit(attached.unit.clone()) {
            return None;
        }
        let area = self.areas()?.pane_inner;
        let header = crate::ui::boxes::log_header_rows(self, area.width, area.height);
        let rows = area.height.saturating_sub(header).max(1);
        Some((rows, area.width.max(1)))
    }

    /// A container's log stream could not open or broke off: the pane shows
    /// why in place of the logs. A daemon too old for `infra.logs` is no
    /// failure to report, nor is a lost connection, which the subscription
    /// reports once.
    fn container_failed(&mut self, generation: u64, error: ApiError) {
        let expected = error.is_disconnect() || self.daemon_state != DaemonState::Online;
        let Some(attached) = self.attached_mut(generation) else {
            return;
        };
        let mut worded = words::api(&error);
        let old = matches!(
            worded.code.as_deref(),
            Some("unknown_method" | "unsupported_method")
        );
        if old {
            worded.summary =
                "this daemon cannot show container logs; restart it after upgrading devlanes"
                    .into();
        }
        let what = format!(
            "follow logs of container {} in {}",
            attached.unit, attached.lane
        );
        attached.held = None;
        attached.state = AttachState::Failed(worded.clone());
        if !old && !expected {
            self.report(&what, None, worded);
        }
    }

    /// Follows the Docker logs of infra container `name`, replacing the
    /// current stream. The grid is the pane's size, as a unit's would be.
    fn open_container(&mut self, lane: String, name: String, effects: &mut Vec<Effect>) {
        if self.attached.take().is_some() {
            effects.push(Effect::Detach);
        }
        let (columns, rows) = self.attach_size();
        self.generation += 1;
        self.attached = Some(Attached {
            generation: self.generation,
            lane: lane.clone(),
            unit: name.clone(),
            state: AttachState::Opening,
            screen: TerminalScreen::new(rows, columns),
            mode: PaneMode::Live,
            interactive: false,
            held: None,
            container: true,
            remote: None,
        });
        effects.push(Effect::FollowContainer {
            generation: self.generation,
            lane,
            container: name,
            tail: CONTAINER_TAIL,
        });
    }

    /// Opens a new stream on `lane:unit`, replacing the current one.
    fn open_attach(
        &mut self,
        lane: String,
        unit: String,
        interactive: bool,
        effects: &mut Vec<Effect>,
    ) {
        if self.attached.take().is_some() {
            effects.push(Effect::Detach);
        }
        let (columns, rows) = self.attach_size();
        self.generation += 1;
        self.attached = Some(Attached {
            generation: self.generation,
            lane: lane.clone(),
            unit: unit.clone(),
            state: AttachState::Opening,
            screen: TerminalScreen::with_history(rows, columns),
            mode: PaneMode::Live,
            interactive,
            held: None,
            container: false,
            remote: None,
        });
        effects.push(Effect::Attach {
            generation: self.generation,
            unit: unit_ref(&lane, &unit),
            lane,
            columns,
            rows,
            interactive,
        });
    }

    /// Reopens the current stream for a fresh snapshot, keeping its role and
    /// the focus; keys typed meanwhile are dropped until it is live.
    fn reopen_attach(&mut self, effects: &mut Vec<Effect>) {
        if let Some(interactive) = self.attached.as_ref().map(|a| a.interactive) {
            self.reopen_as(interactive, effects);
        }
    }

    /// Reopens the current stream as `interactive`, at the pane's size. The
    /// frame on screen stays until the new stream draws: a unit's screen and
    /// the lines above it until its first view replaces them, a container's
    /// frame as a held one. A copy selection does not survive the reopen, so
    /// its frame is not kept.
    fn reopen_as(&mut self, interactive: bool, effects: &mut Vec<Effect>) {
        let (columns, rows) = self.attach_size();
        let Some(attached) = self.attached.as_mut() else {
            return;
        };
        let (lane, unit) = (attached.lane.clone(), attached.unit.clone());
        // A box unit's log starts over: its follow sends the last lines again.
        if let Some(remote) = attached.remote.clone() {
            self.open_box_logs(lane, unit, remote, effects);
            return;
        }
        let container = attached.container;
        let held = attached.held.take().or_else(|| {
            matches!(attached.mode, PaneMode::Live).then(|| attached.screen.screen().clone())
        });
        let kept = std::mem::replace(
            &mut attached.screen,
            TerminalScreen::with_history(rows, columns),
        );
        // A container's logs are read-only: a reopen only redraws them at the new size.
        if container {
            self.open_container(lane, unit, effects);
        } else {
            self.open_attach(lane, unit, interactive, effects);
        }
        if let Some(attached) = self.attached.as_mut() {
            if container {
                attached.held = held;
            } else {
                attached.screen = kept;
                attached.screen.restart();
                attached.screen.resize(rows, columns);
            }
        }
    }

    /// The pane's inner `(columns, rows)`, using the lanes layout on every tab so
    /// switching tabs never resizes the unit's PTY.
    pub fn pane_size(&self) -> (u16, u16) {
        self.areas().map_or((MIN_WIDTH, MIN_HEIGHT), |a| {
            (a.pane_inner.width.max(1), a.pane_inner.height.max(1))
        })
    }

    /// The size requested for the PTY: the pane, but never below [`MIN_PTY`].
    pub fn attach_size(&self) -> (u16, u16) {
        let (columns, rows) = self.pane_size();
        (columns.max(MIN_PTY.0), rows.max(MIN_PTY.1))
    }

    /// Resizes the pane. A unit's stream tells the daemon, which redraws it
    /// at the new size (and resizes the PTY when the stream owns it). A
    /// container's grid is resized here and its stream reopened once
    /// resizing pauses, because a grid that shrank cannot redraw what it cut
    /// off; until the reopened stream draws, the pane keeps the frame from
    /// before the resize.
    fn resize_pane(&mut self, effects: &mut Vec<Effect>) {
        let (columns, rows) = self.attach_size();
        self.ensure_visible();
        // A box unit's log has no terminal on the box; only its grid follows.
        if self.attached.as_ref().is_some_and(|a| a.remote.is_some()) {
            self.fit_box_log();
            return;
        }
        let no_pty = self.attached_has_no_pty();
        if let Some(attached) = self.attached.as_mut()
            && attached.screen.has_history()
            && attached.screen.size() != (rows, columns)
        {
            attached.screen.resize(rows, columns);
            if let PaneMode::Copy(state) = &mut attached.mode {
                state.cursor.0 = state.cursor.0.min(rows - 1);
                state.cursor.1 = state.cursor.1.min(columns - 1);
            }
            effects.push(Effect::ResizePty { columns, rows });
            return;
        }
        if let Some(attached) = self.attached.as_mut()
            && attached.screen.size() != (rows, columns)
        {
            if matches!(attached.mode, PaneMode::Live) && attached.held.is_none() {
                attached.held = Some(attached.screen.screen().clone());
            }
            self.resize_settling = true;
            attached.screen.resize(rows, columns);
            if let PaneMode::Copy(state) = &mut attached.mode {
                state.cursor.0 = state.cursor.0.min(rows - 1);
                state.cursor.1 = state.cursor.1.min(columns - 1);
            }
            // A pipe unit gets its size from the reopen below, which attaches with it.
            if attached.state == AttachState::Live && attached.interactive && !no_pty {
                effects.push(Effect::ResizePty { columns, rows });
            }
            self.resize_token += 1;
            effects.push(Effect::SettleResize {
                token: self.resize_token,
                after_ms: RESIZE_SETTLE_MS,
            });
        }
    }

    /// Whether the attached unit runs on pipes, as the daemon's `pty` says.
    fn attached_has_no_pty(&self) -> bool {
        self.attached_unit().is_some_and(|unit| !unit.pty)
    }

    /// The attached unit when `generation` is current; stale streams are ignored.
    fn attached_mut(&mut self, generation: u64) -> Option<&mut Attached> {
        self.attached
            .as_mut()
            .filter(|attached| attached.generation == generation)
    }

    /// Input modes of the visible screen.
    fn modes(&self) -> InputModes {
        self.attached
            .as_ref()
            .map(|a| InputModes::from_screen(a.shown()))
            .unwrap_or_default()
    }

    // ---- keys -------------------------------------------------------------

    /// Routes a key to the dialog, the terminal, copy mode, logs or the list.
    fn key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        // Below the minimum size nothing is drawn, so nothing may act blind.
        if areas(self.size.0, self.size.1, self.zoom).is_none() {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Char('c') if ctrl => effects.push(Effect::Quit),
                KeyCode::Char('q') if self.dialog.is_none() && self.focus == Focus::List => {
                    effects.push(Effect::Quit);
                }
                KeyCode::Esc => {
                    // An attached `connect` goes with its modal.
                    if matches!(self.dialog, Some(Dialog::Connect(_))) {
                        effects.push(Effect::ConnectDetach);
                    }
                    self.dialog = None;
                }
                _ => {}
            }
            return;
        }
        if self.unavailable() {
            self.unavailable_key(key, effects);
            return;
        }
        if self.dialog.is_some() {
            self.dialog_key(key, effects);
            return;
        }
        let project = self.view == View::Project;
        // Typing: every key goes to the unit but the ways back.
        if self.focus == Focus::Terminal && project {
            self.terminal_key(key, effects);
            return;
        }
        if project && self.filter.as_ref().is_some_and(|f| f.editing) {
            self.filter_key(key, effects);
            return;
        }
        if self.view == View::Daemon && self.daemon.copy.is_some() {
            let page = usize::from(self.size.1 / 2).max(1);
            self.daemon_copy_key(key, page, effects);
            return;
        }
        if self.view == View::Daemon && self.daemon.checks_copy.is_some() {
            self.checks_copy_key(key, effects);
            return;
        }
        if self.view == View::Daemon && self.daemon.filter_editing {
            self.daemon_filter_key(key, effects);
            return;
        }
        // Esc clears the log filter before it leaves the page.
        if self.view == View::Daemon
            && key.code == KeyCode::Esc
            && !self.daemon.filters.text.is_empty()
        {
            self.daemon.filters.text.clear();
            self.daemon_filters_changed();
            return;
        }
        if self.view == View::Monitor && self.monitor.editing {
            self.monitor_filter_key(key, effects);
            return;
        }
        if self.view == View::Monitor && key.code == KeyCode::Esc && self.monitor_back() {
            return;
        }
        // The daemon page shows nothing of the selected project, so Tab moves
        // between its boxes there instead of switching projects.
        if self.view == View::Daemon && matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            self.daemon.focus = match self.daemon.focus {
                DaemonBox::Checks => DaemonBox::Log,
                DaemonBox::Log => DaemonBox::Checks,
            };
            return;
        }
        if let Some(attached) = self.attached.as_mut()
            && project
        {
            match &attached.mode {
                PaneMode::Copy(_) => {
                    self.copy_key(key, effects);
                    return;
                }
                PaneMode::Live
                    if key.code == KeyCode::Esc && attached.screen.scroll_offset() > 0 =>
                {
                    attached.screen.scroll_to_bottom();
                    return;
                }
                _ => {}
            }
        }
        if self.global_key(key, effects) {
            return;
        }
        match self.view {
            View::Monitor => self.monitor_key(key, effects),
            View::Daemon => self.daemon_key(key),
            View::Boxes => self.boxes_key(key, effects),
            View::Project => self.list_key(key, effects),
        }
    }

    /// Keys on the boxes view: `j k` and the like move one selection through
    /// the boxes, then this machine's clients; Enter connects, signs in,
    /// pairs or disconnects the selected box by its state, `d` disconnects
    /// it, `f` forgets a box paired peer to peer, `x` revokes the selected
    /// client, `n` connects a new box and `p` shows a pairing code for
    /// another machine.
    fn boxes_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.move_box_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_box_selection(-1),
            KeyCode::PageDown => self.move_box_selection(self.box_page(true)),
            KeyCode::PageUp => self.move_box_selection(-self.box_page(false)),
            KeyCode::Char('g') | KeyCode::Home => self.move_box_selection(isize::MIN),
            KeyCode::Char('G') | KeyCode::End => self.move_box_selection(isize::MAX),
            KeyCode::Enter if self.boxes.selected_skipped().is_some() => self.box_use_lane(effects),
            KeyCode::Enter => self.box_enter(effects),
            KeyCode::Char('m') if plain => self.box_use_lane(effects),
            KeyCode::Char('n') if plain => self.new_box(effects),
            KeyCode::Char('p') if plain && key.kind != crate::keys::KeyEventKind::Repeat => {
                self.pair(effects);
            }
            KeyCode::Char('o') if plain => self.open_options("remote.allow_connections", effects),
            KeyCode::Char('d') if plain => self.disconnect_prompt(),
            KeyCode::Char('f') if plain => self.forget_prompt(),
            KeyCode::Char('x') if plain => {
                if self.boxes.part == BoxPart::Clients {
                    self.revoke_prompt();
                } else {
                    self.set_notice("select a client below to revoke it".into());
                }
            }
            _ => {}
        }
    }

    /// `m` or Enter on a skipped lane row of the boxes view: the same as `m`
    /// on that lane in its tab.
    fn box_use_lane(&mut self, effects: &mut Vec<Effect>) {
        let Some((host, skipped)) = self.boxes.selected_skipped() else {
            self.set_notice("select a skipped lane of a box to use it".into());
            return;
        };
        let reference = crate::boxes::lane_reference(&skipped.lane, &host.host);
        self.use_lane(&reference, effects);
    }

    /// How many selection rows PageDown (`down`) or PageUp moves: as many
    /// boxes as the last frame's table showed, stepping over their skipped
    /// lanes, or as many clients as it showed.
    fn box_page(&self, down: bool) -> isize {
        let shown = match self.boxes.part {
            BoxPart::Hosts => self.boxes.host_blocks.borrow().len(),
            BoxPart::Clients => usize::from(self.boxes.clients_rows.get().0.height),
        }
        .max(1);
        let rows = match self.boxes.part {
            BoxPart::Hosts => {
                // A box is one row, and each of its skipped lanes one more.
                let rows_of = |index: usize| {
                    1 + self
                        .boxes
                        .hosts
                        .get(index)
                        .map_or(0, |host| host.skipped_lanes.len())
                };
                let host = self.boxes.host;
                let into_box = self.boxes.lane.map_or(0, |lane| lane + 1);
                if down {
                    (host..host + shown)
                        .map(rows_of)
                        .sum::<usize>()
                        .saturating_sub(into_box)
                } else {
                    into_box
                        + (host.saturating_sub(shown)..host)
                            .map(rows_of)
                            .sum::<usize>()
                }
            }
            BoxPart::Clients => shown,
        };
        isize::try_from(rows.max(1)).unwrap_or(1)
    }

    /// Moves the boxes view's selection by `delta` rows over each box and its
    /// skipped lanes, then the clients. `isize::MIN` and `MAX` go to the
    /// first and last row.
    fn move_box_selection(&mut self, delta: isize) {
        // `(part, box or client, skipped lane)`, one per row the selection visits.
        let mut rows: Vec<(BoxPart, usize, Option<usize>)> = Vec::new();
        for (index, host) in self.boxes.hosts.iter().enumerate() {
            rows.push((BoxPart::Hosts, index, None));
            rows.extend(
                (0..host.skipped_lanes.len()).map(|lane| (BoxPart::Hosts, index, Some(lane))),
            );
        }
        let clients = self.boxes.clients.count();
        rows.extend((0..clients).map(|client| (BoxPart::Clients, client, None)));
        if rows.is_empty() {
            return;
        }
        let current = match self.boxes.part {
            BoxPart::Hosts => (BoxPart::Hosts, self.boxes.host, self.boxes.lane),
            BoxPart::Clients => (
                BoxPart::Clients,
                self.boxes.clients.selected.min(clients.saturating_sub(1)),
                None,
            ),
        };
        // A skipped lane that went away leaves the selection on its box.
        let at = rows
            .iter()
            .position(|row| *row == current)
            .or_else(|| {
                rows.iter()
                    .position(|row| *row == (current.0, current.1, None))
            })
            .unwrap_or(0);
        let to = match delta {
            isize::MIN => 0,
            isize::MAX => rows.len() - 1,
            delta => at.saturating_add_signed(delta).min(rows.len() - 1),
        };
        match rows[to] {
            (BoxPart::Hosts, host, lane) => {
                self.boxes.part = BoxPart::Hosts;
                self.boxes.host = host;
                self.boxes.lane = lane;
            }
            (BoxPart::Clients, client, _) => {
                self.boxes.part = BoxPart::Clients;
                self.boxes.clients.selected = client;
                self.boxes.lane = None;
            }
        }
    }

    /// Enter on the boxes view: a connected box asks before disconnecting; a
    /// box paired peer to peer that needs pairing again opens the form for
    /// its new pairing code; any other one opens the connect modal, which
    /// makes one attempt, or resumes a box waiting for a sign-in, a short
    /// pairing code or its next try, and asks its questions.
    fn box_enter(&mut self, effects: &mut Vec<Effect>) {
        let Some(host) = self.boxes.selected_host() else {
            if self.boxes.part == BoxPart::Clients && self.boxes.clients.current().is_some() {
                self.set_notice("x revokes the selected client".into());
            }
            return;
        };
        if host.connected() {
            self.disconnect_prompt();
            return;
        }
        // A box paired peer to peer pairs again only with a new pairing
        // code, which the form takes; the box keeps its name here.
        if host.is_p2p() && host.state == "needs_pairing" {
            self.new_box(effects);
            return;
        }
        let host = host.host.clone();
        self.connect_box(
            Box::new(crate::connect::ConnectDialog::following(&host)),
            effects,
        );
    }

    /// Opens the new connection form on its pairing code row, knowing the boxes
    /// with a link and, once read, the commands config.yaml has.
    fn new_box(&mut self, effects: &mut Vec<Effect>) {
        let mut dialog = Box::<crate::connect::ConnectDialog>::default();
        dialog.form.live = self
            .boxes
            .hosts
            .iter()
            .filter(|host| !matches!(host.state.as_str(), "disconnected" | "stopped"))
            .map(|host| host.host.clone())
            .collect();
        self.dialog = Some(Dialog::Connect(dialog));
        effects.push(Effect::LoadBoxCommands);
    }

    /// Opens `dialog` on a new `connect` to its host, which follows that one.
    fn connect_box(
        &mut self,
        mut dialog: Box<crate::connect::ConnectDialog>,
        effects: &mut Vec<Effect>,
    ) {
        self.boxes.connects += 1;
        dialog.generation = self.boxes.connects;
        dialog.link = crate::connect::Link::default();
        dialog.step = crate::connect::Step::Waiting;
        effects.push(Effect::Connect {
            generation: dialog.generation,
            host: dialog.host.clone(),
        });
        self.dialog = Some(Dialog::Connect(dialog));
    }

    /// The confirm dialog for disconnecting the selected box, or why there is
    /// nothing to disconnect. A throwaway box is forgotten with the folders
    /// synced from it, also when it shows disconnected, so it would stay
    /// listed for good otherwise.
    fn disconnect_prompt(&mut self) {
        let Some(host) = self.boxes.selected_host() else {
            self.set_notice("select a box to disconnect it".into());
            return;
        };
        let name = text::clean(&host.host);
        if host.ephemeral {
            self.dialog = Some(Dialog::Confirm {
                title: "forget",
                prompt: format!("Disconnect and forget {name}?"),
                detail: vec![
                    "This is a throwaway box.".into(),
                    "Folders synced from it are deleted here.".into(),
                ],
                action: "forget",
                strict: true,
                effect: Box::new(Effect::Disconnect {
                    host: host.host.clone(),
                }),
            });
            return;
        }
        if matches!(host.state.as_str(), "disconnected" | "stopped") {
            self.set_notice(format!("{name} is not connected"));
            return;
        }
        self.dialog = Some(Dialog::Confirm {
            title: "disconnect",
            prompt: format!("Disconnect {name}?"),
            detail: vec![
                "Its ports and hostnames stop working here.".into(),
                "Its lanes keep running on the box.".into(),
            ],
            action: "disconnect",
            strict: true,
            effect: Box::new(Effect::Disconnect {
                host: host.host.clone(),
            }),
        });
    }

    /// The confirm dialog for forgetting the selected box paired peer to
    /// peer, or why it cannot be forgotten. A box that is not connected can
    /// be forgotten too: that is the usual state of a pairing nobody wants.
    fn forget_prompt(&mut self) {
        let Some(host) = self.boxes.selected_host() else {
            self.set_notice("select a box to forget it".into());
            return;
        };
        let name = text::clean(&host.host);
        // The footer offers `d` for these boxes.
        if !host.is_p2p() {
            self.set_notice("f forgets boxes paired peer to peer".into());
            return;
        }
        let synced = if host.ephemeral {
            "Folders synced from it are deleted here."
        } else {
            "Folders synced from it stay here."
        };
        self.dialog = Some(Dialog::Confirm {
            title: "forget",
            prompt: format!("Forget {name}?"),
            detail: vec![
                "To connect again, you need a new pairing code from the box.".into(),
                synced.into(),
            ],
            action: "forget",
            strict: true,
            effect: Box::new(Effect::Forget {
                host: host.host.clone(),
            }),
        });
    }

    /// Opens the pairing modal and asks for a pairing code.
    fn pair(&mut self, effects: &mut Vec<Effect>) {
        self.boxes.pairs += 1;
        let generation = self.boxes.pairs;
        let mut dialog = Box::new(crate::connect::PairDialog::loading());
        dialog.generation = generation;
        self.dialog = Some(Dialog::Pair(dialog));
        effects.push(Effect::Pair { generation });
    }

    /// Takes an event of the attached `connect`: a link state, which closes
    /// the modal once connected and ends it with the error once failed, or
    /// a prompt, which becomes its question.
    fn connect_event(&mut self, generation: u64, event: &Event, effects: &mut Vec<Effect>) {
        let Some(Dialog::Connect(dialog)) = self.dialog.as_mut() else {
            return;
        };
        if dialog.generation != generation || dialog.step == crate::connect::Step::Connected {
            return;
        }
        match event.event.as_str() {
            devlanes_proto::remote::PROMPT_EVENT => {
                // A notice needs no answer, but ssh waits for one.
                if let Some(stream_id) = dialog.prompt(&event.data) {
                    effects.push(Effect::ConnectAnswer {
                        stream_id,
                        answer: crate::connect::Answer("\n".into()),
                    });
                }
            }
            devlanes_proto::remote::STATE_EVENT if dialog.follows(&event.data) => {
                dialog.state(&event.data);
                if dialog.link.state == "connected"
                    && self.sponsor_notice
                    && dialog.paired.is_some()
                {
                    dialog.step = crate::connect::Step::Connected;
                    let kept = kept_notice(dialog);
                    effects.push(Effect::ConnectDetach);
                    if let Some(kept) = kept {
                        self.set_notice(kept);
                    }
                    self.fetch_boxes(effects);
                } else if dialog.link.state == "connected" {
                    let notice = connected_notice(dialog);
                    self.dialog = None;
                    effects.push(Effect::ConnectDetach);
                    self.set_notice(notice);
                    self.fetch_boxes(effects);
                } else if dialog.link.state == "failed" {
                    // The one attempt failed and nothing retries; the error
                    // is worded as the `connect` answer would word it.
                    let failed = devlanes_proto::RpcError::new(
                        "remote_failed",
                        serde_json::json!({
                            "host": dialog.host,
                            "message": dialog.link.error.clone().unwrap_or_default(),
                        }),
                        1,
                    );
                    dialog.step = crate::connect::Step::Failed(words::rpc(&failed));
                    effects.push(Effect::ConnectDetach);
                    self.fetch_boxes(effects);
                }
            }
            _ => {}
        }
    }

    /// Takes the end of the attached `connect`: connected or stopped closes
    /// the modal, an error stays in it in words.
    fn connect_done(
        &mut self,
        generation: u64,
        result: Result<Value, ApiError>,
        effects: &mut Vec<Effect>,
    ) {
        let Some(Dialog::Connect(dialog)) = self.dialog.as_mut() else {
            return;
        };
        if dialog.generation != generation || dialog.step == crate::connect::Step::Connected {
            return;
        }
        match result {
            Ok(status) => {
                // A pairing that ends before its first state names the box here.
                dialog.follows(&status);
                let state = status.get("state").and_then(Value::as_str).unwrap_or("");
                // A pairing peer to peer ends in the sponsor notice.
                if state == "connected" && self.sponsor_notice && dialog.paired.is_some() {
                    dialog.step = crate::connect::Step::Connected;
                    if let Some(kept) = kept_notice(dialog) {
                        self.set_notice(kept);
                    }
                    return;
                }
                let notice = if state == "connected" {
                    connected_notice(dialog)
                } else {
                    format!("{} is not connected", text::clean(&dialog.host))
                };
                self.dialog = None;
                self.set_notice(notice);
            }
            Err(error) => {
                let mut worded = words::api(&error);
                // A daemon older than this devlanes reads a pairing code as
                // a request without a host. A `bad_request` with a name is a
                // refused box name instead.
                if dialog.p2p
                    && let ApiError::Rpc(rpc) = &error
                    && rpc.code == "bad_request"
                    && rpc.data.get("name").is_none()
                {
                    worded = Worded {
                        code: Some(rpc.code.clone()),
                        summary: "the daemon running here is older than this devlanes".into(),
                        detail: vec!["Close this, then press D, then R to restart it.".into()],
                        ..Worded::default()
                    };
                }
                // The connection broke before the answer: the box may have
                // paired and used up the pairing code, so the list says first.
                if dialog.pastes_again() && !matches!(error, ApiError::Rpc(_)) {
                    worded.detail.push(
                        "The pairing may have gone through. Look for the box in the Boxes list \
                         before you paste the pairing code again."
                            .into(),
                    );
                }
                dialog.step = crate::connect::Step::Failed(worded);
                if error.is_disconnect() {
                    self.lost_connection(Some(&error), effects);
                }
            }
        }
        self.fetch_boxes(effects);
    }

    /// Takes the end of saving a box's command: connect now, or show why the
    /// command was not saved under the form.
    fn box_saved(
        &mut self,
        generation: u64,
        result: Result<(), String>,
        effects: &mut Vec<Effect>,
    ) {
        let Some(Dialog::Connect(dialog)) = self.dialog.take() else {
            return;
        };
        if dialog.generation != generation {
            self.dialog = Some(Dialog::Connect(dialog));
            return;
        }
        let mut dialog = dialog;
        match result {
            Ok(()) => self.connect_box(dialog, effects),
            Err(error) => {
                dialog.form.error = Some(format!(
                    "config.yaml was not changed: {}",
                    text::clean(&error)
                ));
                dialog.step = crate::connect::Step::Form;
                self.dialog = Some(Dialog::Connect(dialog));
            }
        }
    }

    /// Keys that work on every screen while watching; true when `key` was one.
    fn global_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let plain = !ctrl && !key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('c') if ctrl => self.quit(effects),
            KeyCode::Char('q') if plain => self.quit(effects),
            KeyCode::Char('U') if self.release_notice().is_some() => self.update_prompt(effects),
            KeyCode::Tab => self.step_project(1, effects),
            KeyCode::BackTab => self.step_project(-1, effects),
            // Shift+1-9 picks a project. Without the kitty keyboard protocol
            // the terminal sends the shifted symbol instead; these are the
            // US layout's.
            KeyCode::Char(c) if !ctrl && project_digit(c, key.modifiers).is_some() => {
                let index = project_digit(c, key.modifiers).unwrap_or_default();
                if let Some(name) = self.projects().get(index).cloned() {
                    self.select_project(&name, effects);
                }
            }
            // 1-9, then 0, pick the project's lanes by their place in the bar,
            // so the first lane is always 1 whatever its number: one project
            // with many lanes is the common case.
            KeyCode::Char(digit @ '0'..='9') if plain => {
                let place = (usize::from(digit as u8 - b'0') + 9) % 10;
                if let Some(lane) = self.project_lanes().get(place).map(|l| l.reference.clone()) {
                    self.view = View::Project;
                    self.select_lane(&lane, effects);
                }
            }
            KeyCode::Char('M') => self.set_view(View::Monitor, effects),
            KeyCode::Char('D') => self.set_view(View::Daemon, effects),
            KeyCode::Char('B') => self.set_view(View::Boxes, effects),
            KeyCode::Char('?') => self.dialog = Some(Dialog::Help),
            KeyCode::Esc if self.view != View::Project => self.set_view(View::Project, effects),
            _ => return false,
        }
        true
    }

    /// Opens a view, or returns to the project when it is open already; the
    /// daemon view loads its facts and log at once.
    pub fn set_view(&mut self, view: View, effects: &mut Vec<Effect>) {
        let view = if view == self.view {
            View::Project
        } else {
            view
        };
        if view == View::Daemon && self.view != View::Daemon {
            self.daemon.ticks = 0;
            effects.push(Effect::ReadDaemonLog {
                from: self.daemon.log_position,
            });
            effects.push(Effect::FetchDaemon);
            effects.push(Effect::FetchMetrics(DAEMON_PAGE_METRICS));
        }
        if view == View::Monitor && self.view != View::Monitor {
            effects.push(Effect::FetchMetrics(self.metrics_query()));
        }
        if view == View::Boxes && self.view != View::Boxes {
            self.boxes.ticks = 0;
            self.boxes.clients.ticks = 0;
            self.fetch_boxes(effects);
            self.fetch_clients(effects);
        }
        self.view = view;
    }

    // ---- boxes ------------------------------------------------------------

    /// Asks for `host.list`, once at a time: a trigger while a fetch is in
    /// flight fetches again when it returns, so a burst of events costs two.
    fn fetch_boxes(&mut self, effects: &mut Vec<Effect>) {
        if self.boxes.fetching {
            self.boxes.again = true;
            return;
        }
        self.boxes.fetching = true;
        effects.push(Effect::FetchBoxes);
    }

    /// Takes a `host.list` answer: the boxes, their lanes and a selection
    /// that still exists. A daemon that cannot list boxes has none to show;
    /// other failures are reported once each.
    fn boxes_loaded(&mut self, result: Result<Value, ApiError>, effects: &mut Vec<Effect>) {
        self.boxes.fetching = false;
        if std::mem::take(&mut self.boxes.again) {
            self.fetch_boxes(effects);
        }
        match result {
            Ok(value) => {
                self.boxes.last_error = None;
                // The selection follows its box by name, else keeps its place.
                let selected = self
                    .boxes
                    .hosts
                    .get(self.boxes.host)
                    .map(|host| host.host.clone());
                let skipped = self
                    .boxes
                    .selected_skipped()
                    .map(|(_, skipped)| skipped.lane.clone());
                self.boxes.hosts = crate::boxes::parse(&value);
                self.boxes.host = selected
                    .and_then(|name| self.boxes.hosts.iter().position(|h| h.host == name))
                    .unwrap_or(self.boxes.host)
                    .min(self.boxes.hosts.len().saturating_sub(1));
                // A skipped lane row follows its lane. Once it is mirrored,
                // the selection goes back to its box.
                self.boxes.lane = skipped.and_then(|lane| {
                    self.boxes
                        .hosts
                        .get(self.boxes.host)?
                        .skipped_lanes
                        .iter()
                        .position(|s| s.lane == lane)
                });
                self.settle_box_part();
                self.boxes.lanes = self
                    .boxes
                    .hosts
                    .iter()
                    .flat_map(crate::boxes::BoxHost::lanes)
                    .collect();
                self.boxes.yielded = crate::boxes::parse_yielded(&value);
                self.boxes.age = 0;
                self.after_change(effects);
                self.box_back(effects);
            }
            // The subscription reports a lost daemon once.
            Err(error) if error.is_disconnect() || crate::api::is_unsupported(&error) => {}
            Err(error) => {
                let worded = words::api(&error);
                let line = worded.one_line();
                if self.boxes.last_error.as_ref() != Some(&line) {
                    self.boxes.last_error = Some(line);
                    self.report("list boxes", None, worded);
                }
            }
        }
    }

    /// Follows a box unit's log again on a new `host.list` while its box is
    /// connected, when the follow failed because the box was not, or had no
    /// stream left for it.
    fn box_back(&mut self, effects: &mut Vec<Effect>) {
        let waiting = self
            .attached
            .as_ref()
            .and_then(|a| match (&a.remote, &a.state) {
                (Some(remote), AttachState::Failed(worded))
                    if matches!(
                        worded.code.as_deref(),
                        Some("box_not_connected" | "box_log_streams_full")
                    ) =>
                {
                    Some(remote.host.clone())
                }
                _ => None,
            });
        let connected = waiting.is_some_and(|host| {
            self.boxes
                .hosts
                .iter()
                .any(|h| h.host == host && h.state == "connected")
        });
        if connected {
            self.reopen_attach(effects);
        }
    }

    // ---- clients of this machine as a box ---------------------------------

    /// Asks for `remote.clients`, once at a time, as [`App::fetch_boxes`]
    /// asks for `host.list`; not while the daemon is not online.
    fn fetch_clients(&mut self, effects: &mut Vec<Effect>) {
        if self.daemon_state != DaemonState::Online {
            return;
        }
        let clients = &mut self.boxes.clients;
        if clients.fetching {
            clients.again = true;
            return;
        }
        clients.fetching = true;
        effects.push(Effect::FetchClients);
    }

    /// Takes a `remote.clients` answer, keeping the selected client by id;
    /// when it is gone the selection stays at its place in the list. A daemon
    /// without the method lists none; other failures keep the last list and
    /// are reported once each. The pairing modal closes on the machine that
    /// paired with its code and selects it, unless the sponsor notice shows.
    fn clients_loaded(&mut self, result: Result<Value, ApiError>, effects: &mut Vec<Effect>) {
        let clients = &mut self.boxes.clients;
        clients.fetching = false;
        let again = std::mem::take(&mut clients.again);
        match result {
            Ok(value) => {
                clients.last_error = None;
                let list = crate::clients::parse(&value);
                let selected = clients.current().map(|c| c.id.clone());
                clients.selected = selected
                    .filter(|id| !id.is_empty())
                    .and_then(|id| list.items.iter().position(|c| c.id == id))
                    .unwrap_or(clients.selected)
                    .min(list.items.len().saturating_sub(1));
                let mut paired = None;
                if let Some(Dialog::Pair(dialog)) = self.dialog.as_mut() {
                    dialog.saw_clients(&list);
                    // A pairing peer to peer stays for the sponsor notice.
                    paired = dialog
                        .paired
                        .clone()
                        .filter(|paired| !(paired.p2p && self.sponsor_notice));
                }
                if let Some(paired) = paired.as_ref().filter(|p| !p.id.is_empty())
                    && let Some(index) = list.items.iter().position(|c| c.id == paired.id)
                {
                    clients.selected = index;
                }
                clients.list = Some(list);
                clients.age = 0;
                if let Some(paired) = paired {
                    self.dialog = None;
                    self.boxes.part = BoxPart::Clients;
                    self.boxes.lane = None;
                    self.set_notice(if paired.connected {
                        format!("{} is paired and connected", paired.name)
                    } else {
                        format!("{} is paired", paired.name)
                    });
                }
            }
            Err(error) if crate::api::is_unsupported(&error) => clients.list = None,
            // The subscription reports a lost daemon once.
            Err(error) if error.is_disconnect() => {}
            Err(error) => {
                let worded = words::api(&error);
                let line = worded.one_line();
                if clients.last_error.as_ref() != Some(&line) {
                    clients.last_error = Some(line);
                    self.report("list clients", None, worded);
                }
            }
        }
        self.settle_box_part();
        // A change that came in meanwhile waits for the view to open again.
        if again && self.view == View::Boxes {
            self.fetch_clients(effects);
        }
    }

    /// Keeps the boxes view's selection on a part that lists something: it
    /// leaves a list that emptied for the other one.
    fn settle_box_part(&mut self) {
        let (hosts, clients) = (self.boxes.hosts.len(), self.boxes.clients.count());
        match self.boxes.part {
            BoxPart::Hosts if hosts == 0 && clients > 0 => self.boxes.part = BoxPart::Clients,
            BoxPart::Clients if clients == 0 => self.boxes.part = BoxPart::Hosts,
            _ => {}
        }
    }

    /// Opens the confirm dialog for revoking the selected client, or says why
    /// it has nothing to revoke.
    fn revoke_prompt(&mut self) {
        let Some(client) = self.boxes.clients.current().cloned() else {
            self.set_notice("no client to revoke".into());
            return;
        };
        let name = text::clean(&client.name);
        if !client.revocable() {
            self.set_notice(format!(
                "{name} connected without pairing, so there is nothing to revoke"
            ));
            return;
        }
        let short = crate::clients::short_id(&client.id);
        let pairing = match client.pairings {
            0 | 1 => format!("It deletes {name}'s pairing"),
            n => format!("It deletes {name}'s {n} pairings"),
        };
        let connections = match client.connections.len() {
            0 => format!("{pairing}."),
            1 => format!("{pairing} and ends its connection."),
            n => format!("{pairing} and ends its {n} connections."),
        };
        // Without required pairing the tunnel lets it straight back in.
        let required = self
            .boxes
            .clients
            .list
            .as_ref()
            .and_then(|list| list.require_pairing)
            != Some(false);
        // A machine paired peer to peer comes back only with a new pairing
        // code, whatever remote.require_pairing says.
        let again = if client.transport.as_deref() == Some("p2p") {
            format!("{name} needs a new pairing code to connect again.")
        } else if required {
            format!("{name} needs a new short pairing code to connect again.")
        } else {
            format!(
                "{name} can connect again without a code while remote.require_pairing is false."
            )
        };
        self.dialog = Some(Dialog::Confirm {
            title: "revoke",
            prompt: format!("Revoke {name} ({short})?"),
            detail: vec![connections, again],
            action: "revoke",
            strict: true,
            effect: Box::new(Effect::RevokeClient {
                id: client.id,
                name,
            }),
        });
    }

    /// `m`: makes grey lane `reference` the one this machine mirrors, a box's
    /// lane or this machine's own. When this machine's running lane keeps a
    /// box lane out, it asks to stop that lane first. A lane in use already
    /// only says so.
    fn use_lane(&mut self, reference: &str, effects: &mut Vec<Effect>) {
        let Some(grey) = self.grey(reference) else {
            let notice = match self.box_lane(reference) {
                Some((host, lane)) => {
                    format!("{} is already in use", lane_of(Some(&host.host), &lane))
                }
                None if self.boxes.lanes.iter().any(|lane| lane.lane == reference) => {
                    format!("{} is already in use", lane_of(None, reference))
                }
                None => format!("no box runs {reference}, so there is nothing to switch to"),
            };
            self.set_notice(notice);
            return;
        };
        if !grey.can_use {
            let containers = grey.held_by_containers();
            match (grey.cause.as_deref(), grey.host) {
                // No devlanes command stops only a lane's containers, so there
                // is nothing to offer. The daemon's refusal names the command.
                (Some("local_running"), Some(host)) if containers => {
                    effects.push(Effect::UseLane {
                        lane: grey.lane,
                        host: Some(host),
                    });
                }
                (Some("local_running"), Some(host)) => {
                    self.switch_prompt(grey.serving, grey.lane, host, grey.containers);
                }
                _ => self.set_notice(
                    "the daemon is too old to switch lanes. Upgrade it and restart it".to_owned(),
                ),
            }
            return;
        }
        let from = grey.host.as_deref().unwrap_or("this machine");
        self.set_notice(format!("switching {} to {from}…", grey.lane));
        effects.push(Effect::UseLane {
            lane: grey.lane,
            host: grey.host,
        });
    }

    /// Asks before stopping this machine's running lane `local`, which keeps
    /// box `host`'s lane `lane` out. Confirmed, it stops `local` the way `x`
    /// does, and [`App::send_switch`] sends `remote.use` once the stop
    /// answered. When `containers` names commands, the lane's own
    /// containers keep its ports after the stop, so the dialog only stops
    /// and says how to stop them.
    fn switch_prompt(
        &mut self,
        local: String,
        lane: String,
        host: String,
        containers: Vec<String>,
    ) {
        let action = self.next_action();
        let stop = Effect::Control {
            action,
            method: Method::Stop,
            lane: local.clone(),
            selection: Selection::default(),
            label: format!("stop {local}"),
            target: Target::Lane(local.clone()),
        };
        if !containers.is_empty() {
            self.dialog = Some(Dialog::Confirm {
                title: "stop",
                prompt: format!("Stop {local} on this machine?"),
                detail: vec![format!(
                    "{local}'s own containers keep its ports. Stop them with {}, then press m again.",
                    containers.join(" and ")
                )],
                action: "stop",
                strict: true,
                effect: Box::new(stop),
            });
            // No switch follows this stop: the daemon would refuse it.
            self.switch = None;
            return;
        }
        self.dialog = Some(Dialog::Confirm {
            title: "switch",
            prompt: format!("Use {host}'s {lane} in place of this machine's {local}?"),
            detail: vec![
                format!("It stops every unit of {local} here."),
                format!("Then {host}'s {lane} serves its hostnames and ports."),
            ],
            action: "stop and switch",
            strict: true,
            effect: Box::new(stop),
        });
        // Only a confirmed dialog sends the stop, so an unanswered one leaves
        // a switch whose action never comes back.
        self.switch = Some(Switch {
            action,
            local,
            lane,
            host,
            stopped: false,
            sent: false,
            ticks: SWITCH_TICKS,
        });
    }

    /// Sends `remote.use` for the stop and switch in progress. Its own
    /// status may still say the lane failed, which the daemon does not count
    /// as running, so the daemon's answer decides instead of the list.
    fn send_switch(&mut self, effects: &mut Vec<Effect>) {
        let Some(switch) = self.switch.as_mut().filter(|s| s.stopped && !s.sent) else {
            return;
        };
        switch.sent = true;
        effects.push(Effect::UseLane {
            lane: switch.lane.clone(),
            host: Some(switch.host.clone()),
        });
    }

    /// Ends the stop and switch in progress, which ran out of time while the
    /// daemon still counted its local lane as running.
    fn give_up_switch(&mut self) {
        let Some(switch) = self.switch.take() else {
            return;
        };
        let message = format!(
            "{} is still running. Stop it, then press m again",
            switch.local
        );
        self.report(
            &format!("use {} from {}", switch.lane, switch.host),
            None,
            Worded::local(&message),
        );
    }

    /// Takes the answer to `remote.use` for `lane` of `host` (`None` for this
    /// machine): why it did not switch, or that it waits. A switch says so
    /// in the daemon's `lane_switched` notice, for every client alike.
    fn lane_used(
        &mut self,
        lane: &str,
        host: Option<&str>,
        result: Result<Value, ApiError>,
        effects: &mut Vec<Effect>,
    ) {
        // A stop and switch asks again on the next tick while the daemon still
        // counts the lane it stopped as running.
        let ours = self
            .switch
            .as_ref()
            .is_some_and(|s| s.sent && s.lane == lane && Some(s.host.as_str()) == host);
        // `holds: containers`: the lane's units are down but its own
        // containers still hold the ports, which no stop here ends.
        let containers = matches!(&result, Err(ApiError::Rpc(error))
            if error.code == "local_lane_running"
                && error.data.get("holds").and_then(Value::as_str) == Some("containers"));
        if ours {
            if let Err(ApiError::Rpc(error)) = &result
                && error.code == "local_lane_running"
                && !containers
                && let Some(switch) = self.switch.as_mut()
            {
                switch.sent = false;
                if switch.ticks == 0 {
                    self.give_up_switch();
                }
                return;
            }
            self.switch = None;
        }
        let from = host.unwrap_or("this machine");
        match result {
            Ok(reply) => {
                let previous = reply.get("previous").and_then(Value::as_str);
                let notice = match UseOutcome::of_reply(&reply) {
                    UseOutcome::Pending(WaitsFor::Connect) => {
                        Some(format!("{lane} will come from {from} once it connects"))
                    }
                    UseOutcome::Pending(WaitsFor::Mirror) => Some(format!(
                        "{lane} will come from {from} once this machine mirrors it"
                    )),
                    UseOutcome::NothingToMirror => Some(format!(
                        "{} is chosen, but it has nothing this machine mirrors: no service, container or external port",
                        lane_of(host, lane)
                    )),
                    UseOutcome::NotMirrored => Some(format!(
                        "{} is chosen but not mirrored yet",
                        lane_of(host, lane)
                    )),
                    // Nothing switched, so no `lane_switched` follows.
                    UseOutcome::Mirrored if previous == host => {
                        Some(format!("{} is already in use", lane_of(host, lane)))
                    }
                    UseOutcome::Mirrored => None,
                };
                if let Some(notice) = notice {
                    self.set_notice(notice);
                }
            }
            // A local lane started meanwhile: offer the same stop and switch
            // as `m` on a lane it keeps out, for the lane the daemon names.
            // Containers alone get the daemon's words, which name the
            // command that stops them.
            Err(ApiError::Rpc(ref error))
                if error.code == "local_lane_running"
                    && !containers
                    && let Some(host) = host
                    && let Some(local) = error.data.get("local_lane").and_then(Value::as_str) =>
            {
                let commands = refusal_containers(error);
                self.switch_prompt(local.to_owned(), lane.to_owned(), host.to_owned(), commands);
            }
            // In the TUI `m` switches once they stopped, so the words come
            // from the data rather than the CLI's message.
            Err(ApiError::Rpc(ref error)) if containers => {
                let local = error
                    .data
                    .get("local_lane")
                    .and_then(Value::as_str)
                    .unwrap_or(lane);
                let words = crate::boxes::containers_run(local, &refusal_containers(error));
                self.report(
                    &format!("use {lane} from {from}"),
                    None,
                    Worded::local(&words),
                );
            }
            Err(error) => self.api_error(&format!("use {lane} from {from}"), None, error, effects),
        }
        self.fetch_boxes(effects);
    }

    /// Whether the shown lane is a box's, so actions on it belong to the box.
    pub fn on_box(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|s| self.box_lane(&s.lane).is_some())
    }

    /// Says why `key` does nothing for a box lane, with the command that does
    /// it on the box: the pane's first line reads `r does not restart it here.
    /// On hetzner: ssh hetzner, then devlanes restart acme@1:web`. The header
    /// stays as it was, since the pane already says it. `verb` is what the
    /// key does (`start`, `logs`, ...).
    fn box_refusal(&mut self, key: &str, verb: &str) {
        let Some(selected) = self.selected.clone() else {
            return;
        };
        let Some((host, lane)) = self.box_lane(&selected.lane) else {
            return;
        };
        // Containers start and stop with their lane, so they get the lane's command.
        let unit = match &selected.row {
            RowId::Unit(name) if verb != "start all" => Some(name.as_str()),
            _ => None,
        };
        let task = unit.is_some_and(|name| {
            host.unit(&lane, name)
                .is_some_and(|unit| unit.key.kind == "task")
        });
        let it = if unit.is_some() { "it" } else { "the lane" };
        let refused = match verb {
            "start" if task => format!("{key} does not run it here."),
            "restart" if task => format!("{key} does not run it again here."),
            "start" | "stop" | "restart" => format!("{key} does not {verb} {it} here."),
            "start all" => format!("{key} does not start the lane here."),
            "profiles" => format!("{key} does not start the lane with profiles here."),
            "clean" => format!("{key} does not clean the lane here."),
            "attach" => format!("{key} has nothing to type into here."),
            "logs" if key == "c" => format!("{key} has no output to select here."),
            _ => format!("{key} has no output to scroll here."),
        };
        let command = match (verb, unit) {
            ("start" | "restart", Some(name)) if task => {
                format!("devlanes run {name} --lane {lane}")
            }
            ("start" | "stop" | "restart", Some(name)) => {
                format!("devlanes {verb} {}", unit_ref(&lane, name))
            }
            ("profiles", _) => format!("devlanes start --lane {lane} --profile <name>"),
            ("clean", _) => format!("devlanes lane clean {lane}"),
            ("attach", Some(name)) => format!("devlanes attach {}", unit_ref(&lane, name)),
            ("logs", Some(name)) => format!("devlanes logs {}", unit_ref(&lane, name)),
            ("start all", _) => format!("devlanes start --lane {lane}"),
            (verb, _) if matches!(verb, "start" | "stop" | "restart") => {
                format!("devlanes {verb} --lane {lane}")
            }
            _ => format!("devlanes status {lane}"),
        };
        let banner = format!("{refused} On {}: {}", host.host, host.there(&command));
        // It replaces a notice and goes when one would.
        self.notice = None;
        self.notice_ticks = NOTICE_TICKS;
        self.refusal = Some((selected, banner));
    }

    /// Keys while the list filter takes typing: text narrows the list, Enter
    /// keeps it, Esc clears it.
    fn filter_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        let Some(filter) = self.filter.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.filter = None,
            KeyCode::Enter => {
                filter.editing = false;
                if filter.text.is_empty() {
                    self.filter = None;
                }
            }
            KeyCode::Backspace => {
                filter.text.pop();
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.quit(effects);
                return;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                filter.text.push(c);
            }
            KeyCode::Down | KeyCode::Up => {
                let delta = if key.code == KeyCode::Down { 1 } else { -1 };
                self.move_selection(delta, effects);
                return;
            }
            _ => return,
        }
        self.list_offset = 0;
        self.after_change(effects);
    }

    /// Keys while the daemon is not online: q and Ctrl+C quit at once (the
    /// lanes on screen are stale, so nothing asks about stopping them), `s`
    /// starts a daemon that is stopped or not answering, `U` and `R` update
    /// or restart an outdated one, and the log keys work. Every other key
    /// waits for the daemon.
    fn unavailable_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Char('c') && ctrl {
            effects.push(Effect::Quit);
            return;
        }
        if self.daemon.copy.is_some() {
            let page = usize::from(self.size.1 / 2).max(1);
            self.daemon_copy_key(key, page, effects);
            return;
        }
        if self.daemon.filter_editing {
            self.daemon_filter_key(key, effects);
            return;
        }
        match key.code {
            KeyCode::Char('q') if !ctrl => effects.push(Effect::Quit),
            KeyCode::Char('s')
                if matches!(
                    self.daemon_state,
                    DaemonState::Stopped { .. } | DaemonState::Unreachable
                ) =>
            {
                self.daemon_moved(Cause::Start, effects);
                effects.push(Effect::StartDaemon);
            }
            // The screen names both keys; it serves nothing to stop, so
            // neither asks first.
            KeyCode::Char('U') if matches!(self.daemon_state, DaemonState::Outdated { .. }) => {
                self.close_for(crate::ExitReason::Update, effects);
            }
            KeyCode::Char('R') if matches!(self.daemon_state, DaemonState::Outdated { .. }) => {
                self.daemon_moved(Cause::Asked { restart: true }, effects);
                effects.push(Effect::RestartDaemon);
            }
            KeyCode::Esc if !self.daemon.filters.text.is_empty() => {
                self.daemon.filters.text.clear();
                self.daemon_filters_changed();
            }
            _ => {
                self.daemon_log_key(key);
            }
        }
    }

    /// The log's keys, on the daemon tab and the unavailable screen: scroll,
    /// follow or pause, level, filter and copy mode. False for other keys.
    fn daemon_log_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = usize::from(self.size.1 / 2).max(1);
        let shown = self.daemon_shown().1.len();
        let max = self.daemon_log_layout(shown).max_scroll;
        let scroll = self.daemon.scroll.min(max);
        // Scrolling up pauses following; G or F follows again. It stops once
        // the oldest entries fill the box.
        let scroll_to = |view: &mut DaemonView, scroll: usize| {
            view.scroll = scroll.min(max);
            if view.scroll > 0 {
                view.paused = true;
            }
        };
        match key.code {
            // On the bottom line of the box, like copy mode in a unit's pane.
            KeyCode::Char('c') if !ctrl && shown > 0 => {
                self.daemon.scroll = scroll;
                let last = self.daemon_visible().last().copied().unwrap_or_default();
                self.daemon.copy = Some(LogCopy {
                    cursor: last,
                    anchor: None,
                });
                self.daemon.paused = true;
            }
            KeyCode::Char('k') | KeyCode::Up => scroll_to(&mut self.daemon, scroll + 1),
            KeyCode::Char('j') | KeyCode::Down => {
                scroll_to(&mut self.daemon, scroll.saturating_sub(1));
            }
            KeyCode::PageUp => scroll_to(&mut self.daemon, scroll + page),
            KeyCode::PageDown => scroll_to(&mut self.daemon, scroll.saturating_sub(page)),
            // g/G mean top/bottom on every tab: the oldest entry, then following again.
            KeyCode::Home | KeyCode::Char('g') => scroll_to(&mut self.daemon, shown),
            KeyCode::End | KeyCode::Char('G') => self.daemon_follow(),
            KeyCode::Char('F') if self.daemon.paused => self.daemon_follow(),
            KeyCode::Char('F') => self.daemon.paused = true,
            KeyCode::Char('w') => {
                self.daemon.filters.floor = self.daemon.filters.floor.next();
                self.daemon_filters_changed();
            }
            KeyCode::Char('/') => self.daemon.filter_editing = true,
            _ => return false,
        }
        true
    }

    /// Keys on the daemon tab. Every action that stops something asks first.
    fn daemon_key(&mut self, key: KeyEvent) {
        if self.daemon.focus == DaemonBox::Checks && self.checks_key(key) {
            return;
        }
        if self.daemon_log_key(key) {
            return;
        }
        match key.code {
            KeyCode::Char('d') => {
                self.daemon.filters.unfolded = !self.daemon.filters.unfolded;
                self.daemon_filters_changed();
            }
            KeyCode::Char('i') => {
                self.daemon.all_checks = !self.daemon.all_checks;
                self.daemon.checks_scroll = 0;
            }
            KeyCode::Char('T') => {
                let (entries, _) = self.daemon_shown();
                let items: Vec<(String, usize, bool)> = crate::daemonlog::targets(&entries)
                    .into_iter()
                    .map(|(target, count)| {
                        let checked = self.daemon.filters.targets.contains(&target);
                        (target, count, checked)
                    })
                    .collect();
                if items.is_empty() {
                    self.set_notice("no log lines yet".into());
                } else {
                    self.dialog = Some(Dialog::Targets(TargetPicker { items, index: 0 }));
                }
            }
            KeyCode::Char('R') => self.daemon_prompt(
                "Restart the daemon?",
                "restart",
                "This TUI reconnects on its own.",
                Effect::RestartDaemon,
            ),
            KeyCode::Char('S') => self.daemon_prompt(
                "Stop the daemon?",
                "stop",
                "s starts the daemon again.",
                Effect::StopDaemon,
            ),
            KeyCode::Char('X') => {
                if !self.daemon.collecting {
                    self.dialog = Some(Dialog::Confirm {
                        title: "clean",
                        prompt: "Clean every lane whose worktree is gone?".into(),
                        detail: vec![
                            "For each one it stops the units, runs lane.clean tasks and infra teardown, removes the lane's containers and volumes and frees its ports. It also drops port offsets no config uses.".into(),
                        ],
                        action: "clean",
                        strict: true,
                        effect: Box::new(Effect::LaneGc),
                    });
                }
            }
            KeyCode::Char('s') => self.set_notice("daemon already running".into()),
            _ => {}
        }
    }

    /// The confirm dialog for restarting or stopping the daemon, with the
    /// number of processes it would stop.
    fn daemon_prompt(&mut self, prompt: &str, action: &'static str, after: &str, effect: Effect) {
        if self.daemon.collecting {
            self.set_notice("wait: the daemon is cleaning lanes with missing worktrees…".into());
            return;
        }
        // A restart starts the running lanes again in the new daemon; a stop
        // leaves that to `devlanes lane resume`.
        let again = if action == "restart" {
            "The new daemon starts the running lanes again."
        } else {
            "devlanes lane resume starts a lane again."
        };
        let processes = match self.daemon.managed_processes() {
            Some(0) => "Nothing is running.".to_owned(),
            Some(1) => format!("It stops 1 process. {again}"),
            Some(n) => format!("It stops {n} processes. {again}"),
            None => format!("It stops every process the daemon runs. {again}"),
        };
        self.dialog = Some(Dialog::Confirm {
            title: action,
            prompt: prompt.into(),
            detail: vec![processes, after.into()],
            action,
            strict: true,
            effect: Box::new(effect),
        });
    }

    /// Opens the clean dialog for the selected lane, or the lane of the selected unit.
    fn clean_prompt(&mut self) {
        let Some(lane) = self.selected_lane() else {
            return;
        };
        let reference = lane.reference.clone();
        if self.cleaning.contains(&reference) {
            self.set_notice(format!("already cleaning {reference}"));
            return;
        }
        let name = match &lane.branch {
            Some(branch) => format!("{} ({reference})", text::clean(branch)),
            None => reference.clone(),
        };
        self.dialog = Some(Dialog::Confirm {
            title: "clean",
            prompt: format!("Clean {name}?"),
            detail: vec![
                "It stops every unit in the lane, then:".into(),
                "  runs its lane.clean tasks and infra teardown".into(),
                "  removes the lane's own containers and volumes".into(),
                "  frees its ports and setup records".into(),
                format!(
                    "Files in {} stay as they are.",
                    text::clean(&lane.path.display().to_string())
                ),
            ],
            action: "clean",
            // It deletes the lane's volumes, so it asks as the other
            // destructive confirms do.
            strict: true,
            effect: Box::new(Effect::CleanLane { lane: reference }),
        });
    }

    /// Records an action the user just confirmed, so its progress shows.
    fn begin(&mut self, effect: &Effect, effects: &mut Vec<Effect>) {
        match effect {
            Effect::Run { lane, .. } => self.pending_begin(lane),
            // Only a stop and switch asks before a stop.
            Effect::Control { lane, action, .. } => {
                self.pending_begin(lane);
                self.clear_optimistic(lane, &[], None);
                if let Some(switch) = self.switch.as_ref().filter(|s| s.action == *action) {
                    let notice = format!(
                        "stopping {} to use {}'s {}…",
                        switch.local, switch.host, switch.lane
                    );
                    self.set_notice(notice);
                }
            }
            Effect::CleanLane { lane } => {
                self.pending_begin(lane);
                self.cleaning.insert(lane.clone());
                self.set_notice(format!("cleaning {lane}…"));
            }
            Effect::LaneGc => self.daemon.collecting = true,
            Effect::Exit(reason) => self.exit = Some(*reason),
            Effect::RestartDaemon => self.daemon_moved(Cause::Asked { restart: true }, effects),
            Effect::StopDaemon => self.daemon_moved(Cause::Asked { restart: false }, effects),
            Effect::RevokeClient { name, .. } => self.set_notice(format!("revoking {name}…")),
            Effect::Disconnect { host } => {
                self.set_notice(format!("disconnecting {}…", text::clean(host)));
            }
            Effect::Forget { host } => {
                self.set_notice(format!("forgetting {}…", text::clean(host)));
            }
            _ => {}
        }
    }

    /// Ends typing: keys drive devlanes again.
    fn stop_typing(&mut self) {
        self.focus = Focus::List;
        self.want_terminal = false;
    }

    /// Makes a watching stream interactive where it is, so the unit takes the
    /// pane's size; the pane keeps showing it meanwhile. A stream that already
    /// is stays as it is.
    fn make_interactive(&mut self, effects: &mut Vec<Effect>) {
        if let Some(attached) = self
            .attached
            .as_mut()
            .filter(|a| !a.interactive && !a.container && a.remote.is_none())
        {
            attached.interactive = true;
            effects.push(Effect::AttachRole(true));
        }
    }

    /// Starts typing into the pane, only onto a live stream. A watching
    /// stream becomes interactive first, so typing comes with the size.
    fn focus_terminal(&mut self, effects: &mut Vec<Effect>) {
        if self.view != View::Project {
            self.set_notice("the terminal is in the project view".into());
            return;
        }
        if self.on_box() {
            self.box_refusal("enter", "attach");
            return;
        }
        let Some(attached) = self.attached.as_ref() else {
            let notice = match self.selected_unit() {
                Some(unit) if is_orphaned(unit) => {
                    "no terminal: an earlier daemon started this process".into()
                }
                _ => "select a running unit first".into(),
            };
            self.set_notice(notice);
            return;
        };
        if attached.container {
            self.set_notice("container logs are read-only: docker exec types into it".into());
            return;
        }
        match (&attached.state, attached.interactive) {
            (AttachState::Live, true) => self.focus = Focus::Terminal,
            // Input goes on the same stream, so keys typed now reach the unit.
            (AttachState::Live, false) => {
                self.make_interactive(effects);
                self.focus = Focus::Terminal;
            }
            (AttachState::Opening, false) => {
                self.make_interactive(effects);
                self.want_terminal = true;
            }
            (AttachState::Opening, true) => self.want_terminal = true,
            (AttachState::Closed, _) => {
                self.set_notice("output ended: it comes back when the unit runs again".into());
            }
            (AttachState::Failed(reason), _) => {
                let notice = format!("no terminal: {}", reason.summary);
                self.set_notice(notice);
            }
        }
    }

    /// The parsed daemon log and the entries the page shows, oldest first.
    /// The shown entries are worked out again only when lines arrived or the
    /// filters changed since the last call.
    pub fn daemon_shown(
        &self,
    ) -> (
        Arc<Vec<crate::daemonlog::Entry>>,
        Arc<Vec<crate::daemonlog::Shown>>,
    ) {
        let entries = Arc::clone(&self.daemon.entries);
        let mut cache = self.daemon.shown.borrow_mut();
        match cache.as_ref() {
            Some((filters, shown)) if *filters == self.daemon.filters => {
                (entries, Arc::clone(shown))
            }
            _ => {
                let shown = Arc::new(crate::daemonlog::shown(&entries, &self.daemon.filters));
                *cache = Some((self.daemon.filters.clone(), Arc::clone(&shown)));
                (entries, shown)
            }
        }
    }

    /// Follows the file again from its newest entry.
    fn daemon_follow(&mut self) {
        self.daemon.scroll = 0;
        self.daemon.paused = false;
        self.daemon.new_lines = 0;
    }

    /// Another level floor, text or folding shows other entries: the view
    /// goes back to the newest of them, still paused if it was.
    fn daemon_filters_changed(&mut self) {
        self.daemon.scroll = 0;
        self.daemon.copy = None;
    }

    /// Keys of the `T` picker: move, space checks a target, `a` checks none
    /// (every target), Enter applies, Esc leaves the filter as it was.
    fn targets_key(&mut self, key: KeyEvent, mut picker: TargetPicker) {
        let last = picker.items.len().saturating_sub(1);
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => picker.index = (picker.index + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => picker.index = picker.index.saturating_sub(1),
            KeyCode::Char(' ') => {
                if let Some(item) = picker.items.get_mut(picker.index) {
                    item.2 = !item.2;
                }
            }
            KeyCode::Char('a') => {
                for item in &mut picker.items {
                    item.2 = false;
                }
            }
            KeyCode::Enter => {
                self.daemon.filters.targets = picker
                    .items
                    .into_iter()
                    .filter(|(_, _, checked)| *checked)
                    .map(|(target, _, _)| target)
                    .collect();
                self.daemon_filters_changed();
                return;
            }
            KeyCode::Esc | KeyCode::Char('q') => return,
            _ => {}
        }
        self.dialog = Some(Dialog::Targets(picker));
    }

    /// Keys while the log's text filter takes typing: Enter keeps it, Esc
    /// clears it.
    fn daemon_filter_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        match key.code {
            KeyCode::Esc => {
                self.daemon.filters.text.clear();
                self.daemon.filter_editing = false;
            }
            KeyCode::Enter => self.daemon.filter_editing = false,
            KeyCode::Backspace => {
                self.daemon.filters.text.pop();
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.quit(effects);
                return;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.daemon.filters.text.push(c);
            }
            _ => return,
        }
        self.daemon_filters_changed();
    }

    /// The daemon log box as the last frame drew it; before the first frame,
    /// the body's width and half its height, scrolling up to every entry.
    fn daemon_log_layout(&self, shown: usize) -> crate::daemonlog::LogView {
        let view = self.daemon_log_view.get();
        if view.height > 0 {
            return view;
        }
        crate::daemonlog::LogView {
            x: 0,
            y: 0,
            width: usize::from(self.size.0.saturating_sub(2)).max(1),
            height: usize::from(self.size.1 / 2).max(1),
            max_scroll: shown,
        }
    }

    /// The places of the daemon log's lines on screen, top to bottom.
    fn daemon_visible(&self) -> Vec<crate::daemonlog::LogPos> {
        let (entries, shown) = self.daemon_shown();
        if shown.is_empty() {
            return Vec::new();
        }
        let layout = self.daemon_log_layout(shown.len());
        crate::ui::daemon::visible_lines(
            self,
            &entries,
            &shown,
            self.daemon.scroll,
            layout.width,
            layout.height,
        )
        .into_iter()
        .map(|(place, _)| place)
        .collect()
    }

    /// Keys in copy mode on the daemon log, as in a unit's pane: `h j k l`
    /// move a cell cursor, `v` marks, `y` copies the text as shown, `Y` the
    /// whole entries it touches as they are in the file, Esc leaves.
    fn daemon_copy_key(&mut self, key: KeyEvent, page: usize, effects: &mut Vec<Effect>) {
        use crate::blockcopy::{Blocks, Outcome};
        let Some(copy) = self.daemon.copy else {
            return;
        };
        let (entries, shown) = self.daemon_shown();
        let layout = self.daemon_log_layout(shown.len());
        let lines = |index: usize| {
            crate::ui::daemon::entry_lines(self, &entries, &shown, index, layout.width)
        };
        let blocks = Blocks {
            count: shown.len(),
            lines: &lines,
            width: layout.width,
        };
        match blocks.key(copy, key, page) {
            Outcome::Moved(copy) => {
                self.daemon.copy = Some(copy);
                self.daemon.scroll = self.daemon_reveal(copy.cursor, &entries, &shown, layout);
            }
            Outcome::Copy(text) => {
                self.daemon.copy = None;
                self.copy_selection(text, effects);
            }
            Outcome::Whole(first, last) => {
                let text: Vec<String> = shown
                    .get(first..=last)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|row| entries.get(row.entry))
                    .flat_map(|entry| entry.raw.iter().map(|line| text::clean(line)))
                    .collect();
                self.daemon.copy = None;
                self.copy_selection(text.join("\n"), effects);
            }
            Outcome::Leave => self.daemon.copy = None,
        }
    }

    /// Copies text the daemon page selected; an empty selection copies nothing.
    fn copy_selection(&mut self, text: String, effects: &mut Vec<Effect>) {
        if !text.trim().is_empty() {
            self.copy(text, effects);
        }
    }

    /// Copies text to the terminal's clipboard and says so, or reports why
    /// it cannot.
    fn copy(&mut self, text: String, effects: &mut Vec<Effect>) {
        if text.len() > MAX_COPY_BYTES {
            self.report("copy", None, Worded::local("the text is over 100 KiB"));
            return;
        }
        effects.push(Effect::Copy(text));
        // OSC 52 has no reply, so the terminal may ignore it.
        self.set_notice("copied".into());
    }

    /// The checks box as the last frame drew it; before the first frame, the
    /// body's width and no rows, so nothing scrolls.
    fn daemon_checks_layout(&self) -> crate::daemonlog::LogView {
        let view = self.daemon_checks_view.get();
        if view.width > 0 {
            return view;
        }
        crate::daemonlog::LogView {
            width: usize::from(self.size.0.saturating_sub(2)).max(1),
            ..crate::daemonlog::LogView::default()
        }
    }

    /// The checks box's blocks at the width the last frame drew them.
    pub fn daemon_check_blocks(&self) -> Vec<crate::ui::daemon::CheckBlock> {
        crate::ui::daemon::check_blocks(self, self.daemon_checks_layout().width).0
    }

    /// The places of the checks box's rows on screen, top to bottom.
    fn checks_visible(
        &self,
        checks: &[crate::ui::daemon::CheckBlock],
    ) -> Vec<crate::daemonlog::LogPos> {
        let view = self.daemon_checks_layout();
        crate::ui::daemon::check_places(checks)
            .into_iter()
            .skip(self.daemon.checks_scroll.min(view.max_scroll))
            .take(view.height)
            .collect()
    }

    /// Keys while the checks box has focus: `j k`, PageUp, PageDown and
    /// `g G` scroll it by a row, a page or to an end, and `c` starts copy mode
    /// on its top row. False for every other key, which stays the page's.
    fn checks_key(&mut self, key: KeyEvent) -> bool {
        let view = self.daemon_checks_layout();
        let max = view.max_scroll;
        let scroll = self.daemon.checks_scroll.min(max);
        let page = view.height.max(1);
        self.daemon.checks_scroll = match key.code {
            KeyCode::Char('k') | KeyCode::Up => scroll.saturating_sub(1),
            KeyCode::Char('j') | KeyCode::Down => (scroll + 1).min(max),
            KeyCode::PageUp => scroll.saturating_sub(page),
            KeyCode::PageDown => (scroll + page).min(max),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => max,
            KeyCode::Char('c') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.daemon.checks_scroll = scroll;
                let checks = self.daemon_check_blocks();
                if let Some(top) = self.checks_visible(&checks).first().copied() {
                    self.daemon.checks_copy = Some(LogCopy {
                        cursor: top,
                        anchor: None,
                    });
                }
                return true;
            }
            _ => return false,
        };
        true
    }

    /// Keys in copy mode on the checks box: the log's copy keys, where `Y`
    /// copies whole checks unwrapped, as `devlanes doctor` prints them.
    fn checks_copy_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        use crate::blockcopy::{Blocks, Outcome};
        let Some(copy) = self.daemon.checks_copy else {
            return;
        };
        let view = self.daemon_checks_layout();
        let checks = self.daemon_check_blocks();
        let lines = |index: usize| {
            checks
                .get(index)
                .map(|check| check.lines.clone())
                .unwrap_or_default()
        };
        let blocks = Blocks {
            count: checks.len(),
            lines: &lines,
            width: view.width,
        };
        match blocks.key(copy, key, view.height.max(1)) {
            Outcome::Moved(copy) => {
                self.daemon.checks_copy = Some(copy);
                self.daemon.checks_scroll = self.checks_reveal(copy.cursor, &checks, view);
            }
            Outcome::Copy(text) => {
                self.daemon.checks_copy = None;
                self.copy_selection(text, effects);
            }
            Outcome::Whole(first, last) => {
                let text: Vec<&str> = checks
                    .get(first..=last)
                    .unwrap_or_default()
                    .iter()
                    .map(|check| check.plain.as_str())
                    .collect();
                self.daemon.checks_copy = None;
                self.copy_selection(text.join("\n"), effects);
            }
            Outcome::Leave => self.daemon.checks_copy = None,
        }
    }

    /// After a doctor refresh: other checks end copy mode and a press on the
    /// checks box, whose places would now point at other text, as a rotated
    /// log ends copy mode on the log. The scroll is kept within the new rows.
    fn checks_refreshed(&mut self, before: &[crate::ui::daemon::CheckBlock]) {
        let after = self.daemon_check_blocks();
        let changed = before.len() != after.len()
            || before
                .iter()
                .zip(&after)
                .any(|(old, new)| old.plain != new.plain);
        if changed {
            self.daemon.checks_copy = None;
            self.daemon.checks_press = None;
        }
        // Before the first frame the box has no rows, and nothing scrolls yet.
        let height = self.daemon_checks_view.get().height;
        if height > 0 {
            let rows: usize = after.iter().map(|check| check.lines.len()).sum();
            self.daemon.checks_scroll = self.daemon.checks_scroll.min(rows.saturating_sub(height));
        }
    }

    /// The least change to the checks box's scroll that brings `cursor`'s row
    /// into view. The box reads top down, unlike the log, so rows count from
    /// its top.
    fn checks_reveal(
        &self,
        cursor: crate::daemonlog::LogPos,
        checks: &[crate::ui::daemon::CheckBlock],
        view: crate::daemonlog::LogView,
    ) -> usize {
        let row = checks
            .iter()
            .take(cursor.entry)
            .map(|check| check.lines.len())
            .sum::<usize>()
            + cursor.line;
        let scroll = self.daemon.checks_scroll.min(view.max_scroll);
        if row < scroll {
            row
        } else if row >= scroll + view.height {
            (row + 1 - view.height.max(1)).min(view.max_scroll)
        } else {
            scroll
        }
    }

    /// The least scroll that brings `cursor`'s line into view. The box is
    /// anchored at its newest entry, so the line shows while it and the lines
    /// below it fit: count down from it, one entry's lines at a time.
    fn daemon_reveal(
        &self,
        cursor: crate::daemonlog::LogPos,
        entries: &[crate::daemonlog::Entry],
        shown: &[crate::daemonlog::Shown],
        layout: crate::daemonlog::LogView,
    ) -> usize {
        let count = shown.len();
        // Below the box: its entry becomes the newest shown.
        let bottom = count.saturating_sub(1 + cursor.entry);
        if self.daemon.scroll > bottom {
            return bottom;
        }
        let lines = |index: usize| {
            crate::ui::daemon::entry_lines(self, entries, shown, index, layout.width).len()
        };
        let mut used = lines(cursor.entry).saturating_sub(cursor.line);
        let mut last = cursor.entry;
        while last + 1 < count && used + lines(last + 1) <= layout.height {
            last += 1;
            used += lines(last);
        }
        let needed = (count - 1 - last).min(layout.max_scroll);
        self.daemon.scroll.max(needed)
    }

    /// Records the start of an action on `lane`.
    fn pending_begin(&mut self, lane: &str) {
        *self.pending.entry(lane.to_owned()).or_insert(0) += 1;
    }

    /// A new id for an [`Effect::Control`], larger than every earlier one.
    fn next_action(&mut self) -> u64 {
        self.last_action += 1;
        self.last_action
    }

    /// Shows `units` (references such as `acme@1:api`) of `lane` as `queued`
    /// the moment start `action` is sent, the way the daemon shows them once
    /// it has the request.
    fn mark_queued(&mut self, lane: &str, units: &[String], action: u64) {
        let Some(summary) = self.lanes.iter_mut().find(|l| l.reference == lane) else {
            return;
        };
        for unit in summary
            .units
            .iter_mut()
            .filter(|u| units.contains(&unit_ref(lane, &u.name)) && !is_active(&u.state))
        {
            let before = Optimistic {
                action,
                state: std::mem::replace(&mut unit.state, "queued".into()),
                reason: unit.reason.take(),
            };
            self.optimistic
                .insert((lane.to_owned(), unit.name.clone()), before);
        }
    }

    /// Re-applies the local `queued` after the daemon's lanes replaced the
    /// cached ones: all of them (`None`) or only `lane`. A summary that still
    /// carries the state from before the start is older than the request, so
    /// the unit stays `queued`; any other state is the daemon's answer.
    fn keep_optimistic(&mut self, lane: Option<&str>) {
        let lanes = &mut self.lanes;
        self.optimistic.retain(|(reference, name), before| {
            if lane.is_some_and(|lane| lane != reference) {
                return true;
            }
            let Some(unit) = lanes
                .iter_mut()
                .find(|l| l.reference == *reference)
                .and_then(|l| l.units.iter_mut().find(|u| u.name == *name))
            else {
                return false;
            };
            if unit.state != before.state {
                return false;
            }
            before.reason = unit.reason.take();
            unit.state = "queued".into();
            true
        });
    }

    /// Puts back the daemon's last state on units of `lane` shown `queued`
    /// only by this TUI: those `units` names (references such as
    /// `acme@1:api`), or every one when `units` is empty, as a selection
    /// without units acts on the whole lane. An answer passes its `action` and
    /// ends only what that start set; a stop or restart being sent passes
    /// `None` and ends it whichever start set it. Returns whether there was any.
    fn clear_optimistic(&mut self, lane: &str, units: &[String], action: Option<u64>) -> bool {
        let cleared: Vec<_> = self
            .optimistic
            .extract_if(|(reference, name), before| {
                reference == lane
                    && action.is_none_or(|action| action == before.action)
                    && (units.is_empty() || units.contains(&unit_ref(lane, name)))
            })
            .collect();
        for ((reference, name), before) in &cleared {
            if let Some(unit) = self
                .lanes
                .iter_mut()
                .find(|l| l.reference == *reference)
                .and_then(|l| l.units.iter_mut().find(|u| u.name == *name))
            {
                unit.state.clone_from(&before.state);
                unit.reason.clone_from(&before.reason);
            }
        }
        !cleared.is_empty()
    }

    /// Records the end of an action on `lane`.
    fn pending_end(&mut self, lane: &str) {
        if let Some(count) = self.pending.get_mut(lane) {
            *count -= 1;
            if *count == 0 {
                self.pending.remove(lane);
            }
        }
    }

    /// Keys in list focus.
    fn list_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        // A box runs its lanes; keys that would act on them here only say
        // what to run there. Moving, folding, filtering and `o` still work.
        if self.on_box() {
            // A box unit whose log shows scrolls and selects it as any pane.
            let log = self.box_log_shown();
            let refused = match key.code {
                KeyCode::Char('c') | KeyCode::PageUp | KeyCode::PageDown if log => None,
                KeyCode::Char('s') => Some(("s", "start")),
                KeyCode::Char('S') => Some(("S", "start all")),
                KeyCode::Char('x') => Some(("x", "stop")),
                KeyCode::Char('r') => Some(("r", "restart")),
                KeyCode::Char('p') => Some(("p", "profiles")),
                KeyCode::Char('C') => Some(("C", "clean")),
                KeyCode::Char('c') => Some(("c", "logs")),
                KeyCode::PageUp => Some(("pgup", "logs")),
                KeyCode::PageDown => Some(("pgdn", "logs")),
                _ => None,
            };
            if let Some((name, verb)) = refused {
                self.box_refusal(name, verb);
                return;
            }
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(1, effects),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(-1, effects),
            KeyCode::Home | KeyCode::Char('g') => self.move_selection(isize::MIN / 2, effects),
            KeyCode::End | KeyCode::Char('G') => self.move_selection(isize::MAX / 2, effects),
            KeyCode::Enter | KeyCode::Char(' ') => self.activate(effects),
            KeyCode::Left | KeyCode::Char('h') => self.fold_or_parent(effects),
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(id) = self.selected_id().cloned()
                    && self
                        .rows()
                        .iter()
                        .any(|row| row.id == id && row.folded == Some(true))
                {
                    self.toggle_fold(&id, effects);
                }
            }
            KeyCode::Char('[') => self.step_lane(-1, effects),
            KeyCode::Char(']') => self.step_lane(1, effects),
            KeyCode::Char('t') => self.select_section(tree::Section::Tasks, effects),
            KeyCode::Char('i') => self.select_section(tree::Section::Infra, effects),
            KeyCode::Char('n') => self.next_problem(true, effects),
            KeyCode::Char('N') => self.next_problem(false, effects),
            KeyCode::Char('/') => {
                let text = self.filter.take().map(|f| f.text).unwrap_or_default();
                self.filter = Some(Filter {
                    text,
                    editing: true,
                });
            }
            // Shift+C: Option chords become characters in many macOS terminals.
            KeyCode::Char('C') => self.clean_prompt(),
            KeyCode::Char('s') => self.control(Method::Start, effects),
            KeyCode::Char('S') => self.start_everything(effects),
            KeyCode::Char('x') => self.control(Method::Stop, effects),
            KeyCode::Char('r') => self.control(Method::Restart, effects),
            KeyCode::Char('p') => self.profile_prompt(effects),
            KeyCode::Char('z') => {
                self.zoom = !self.zoom;
                // Zooming means looking at this terminal: take its size.
                let watching = self.attached.as_ref().is_some_and(|a| !a.interactive);
                if watching && self.attached.as_ref().is_some_and(|a| a.container) {
                    self.ensure_visible();
                    self.reopen_as(true, effects);
                } else {
                    self.make_interactive(effects);
                    self.resize_pane(effects);
                }
            }
            // A grey lane's hostnames lead to the lane in use instead.
            KeyCode::Char('o')
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|s| self.grey(&s.lane).is_some()) =>
            {
                self.set_notice(
                    "this lane is not in use here, so it has nothing to open. m uses it".into(),
                );
            }
            KeyCode::Char('o') => self.open_url(effects),
            KeyCode::Char('m') => {
                if let Some(reference) = self.selected.as_ref().map(|s| s.lane.clone()) {
                    self.use_lane(&reference, effects);
                }
            }
            KeyCode::Char('e') => self.open_errors(),
            KeyCode::Char('c') => self.enter_copy(),
            KeyCode::PageUp => {
                let page = self.page();
                self.scroll(page, effects);
            }
            KeyCode::PageDown => {
                let page = self.page();
                self.scroll(-page, effects);
            }
            // One step back: the kept filter, then a scrolled pane; with
            // nothing left to cancel, the Esc menu.
            KeyCode::Esc => {
                if self.filter.take().is_some() {
                    self.after_change(effects);
                } else if let Some(attached) = self
                    .attached
                    .as_mut()
                    .filter(|attached| attached.screen.scroll_offset() > 0)
                {
                    attached.screen.scroll_to_bottom();
                } else {
                    self.dialog = Some(Dialog::Menu(crate::menu::Menu::default()));
                }
            }
            _ => {}
        }
    }

    /// Enter and Space: fold a header, type into a running unit.
    fn activate(&mut self, effects: &mut Vec<Effect>) {
        let Some(id) = self.selected_id().cloned() else {
            return;
        };
        if matches!(id, RowId::Section(_) | RowId::Group(..)) {
            self.toggle_fold(&id, effects);
        } else if self.selected_unit().is_some() || matches!(id, RowId::Container(_)) {
            // A unit that does not run, or a container, says why in a notice.
            self.focus_terminal(effects);
        }
    }

    /// Whether `key` ends typing: Ctrl+] always (crossterm reports the 0x1d
    /// byte as Ctrl+5 without enhanced key codes), Esc unless the program
    /// uses the alternate screen and wants Esc itself.
    fn leaves_typing(&self, key: &KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char(']' | '5') if ctrl => true,
            KeyCode::Esc => !self.full_screen(),
            _ => false,
        }
    }

    /// The attached program draws on the alternate screen (vim, less).
    pub fn full_screen(&self) -> bool {
        self.attached
            .as_ref()
            .is_some_and(|a| a.shown().alternate_screen())
    }

    /// Keys while typing go to the unit, except the ways back. With no live
    /// stream they are dropped, never handed to list shortcuts.
    fn terminal_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        if self.leaves_typing(&key) {
            self.stop_typing();
            return;
        }
        let modes = self.modes();
        let Some(attached) = self.attached.as_mut() else {
            self.focus = Focus::List;
            return;
        };
        if attached.state != AttachState::Live {
            self.set_notice("not live: esc goes back to the list".into());
            return;
        }
        // Typing returns to the live screen, like a real terminal.
        attached.mode = PaneMode::Live;
        attached.screen.scroll_to_bottom();
        if let Some(bytes) = input::encode_key(&key, modes) {
            effects.push(Effect::Input(bytes));
        }
    }

    /// Paste goes to the field of the connect modal, or to the unit in
    /// terminal focus.
    fn paste(&mut self, text: &str, effects: &mut Vec<Effect>) {
        if self.unavailable() {
            return;
        }
        if let Some(Dialog::Connect(dialog)) = self.dialog.as_mut() {
            dialog.paste(text);
            return;
        }
        if self.focus != Focus::Terminal || self.dialog.is_some() {
            return;
        }
        let modes = self.modes();
        if self
            .attached
            .as_ref()
            .is_some_and(|a| a.state == AttachState::Live)
        {
            effects.push(Effect::Input(input::encode_paste(text, modes)));
        }
    }

    /// A key of a paste: a character for the text field that takes typing,
    /// as typed; anything else, and every key where no text field has the
    /// keys, is dropped, so a paste never submits, moves the focus, closes
    /// or confirms anything. A unit being typed into gets the paste whole,
    /// line breaks included, as a terminal passes one on.
    fn pasted_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        if self.dialog.is_none() && self.focus == Focus::Terminal && self.view == View::Project {
            self.key(key, effects);
            return;
        }
        let text = matches!(key.code, KeyCode::Char(_))
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let takes_text = self.takes_text();
        if text && takes_text {
            self.key(key, effects);
            return;
        }
        if takes_text || self.paste.told {
            return;
        }
        // Once per paste: say where pasted text goes, and close a question
        // its first key opened, which came as a typed key.
        self.paste.told = true;
        let opened_by_paste = self
            .paste
            .question
            .as_ref()
            .is_some_and(|question| question.by + 1 == self.paste.keys);
        if opened_by_paste && matches!(self.dialog, Some(Dialog::Confirm { .. })) {
            self.dialog = None;
        }
        // `n` opens the form with the pairing code row only in the Boxes view.
        let notice = if self.view == View::Boxes {
            "to pair, press n and paste"
        } else {
            "paste into a text field"
        };
        self.set_notice(notice.into());
    }

    /// Whether a text field has the keys: a row of the connect form or a
    /// question it asks, an option being typed, or a filter.
    fn takes_text(&self) -> bool {
        match &self.dialog {
            Some(Dialog::Connect(dialog)) => dialog.takes_text(),
            Some(Dialog::Settings(settings)) => settings.takes_text(),
            Some(_) => false,
            None => match self.view {
                View::Project => self.filter.as_ref().is_some_and(|f| f.editing),
                View::Daemon => self.daemon.filter_editing,
                View::Monitor => self.monitor.editing,
                View::Boxes => false,
            },
        }
    }

    /// Keys while a dialog is open.
    fn dialog_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        match dialog {
            Dialog::Help => {}
            // An answer that may be part of a paste waits; see
            // `question_settled`.
            dialog @ Dialog::Confirm { strict, .. }
                if (matches!(key.code, KeyCode::Char('y' | 'Y'))
                    || (key.code == KeyCode::Enter && !strict))
                    && !self.question_settled() =>
            {
                self.dialog = Some(dialog);
            }
            // A stray Enter must not stop or remove anything.
            Dialog::Confirm { strict, effect, .. }
                if matches!(key.code, KeyCode::Char('y' | 'Y'))
                    || (key.code == KeyCode::Enter && !strict) =>
            {
                self.begin(&effect, effects);
                effects.push(*effect);
            }
            Dialog::Confirm { effect, .. }
                if matches!(key.code, KeyCode::Char('n' | 'q') | KeyCode::Esc) =>
            {
                self.setup_declined(&effect, effects);
            }
            dialog @ Dialog::Confirm { .. } => self.dialog = Some(dialog),
            Dialog::Profiles { lane, state } => self.profiles_key(key, lane, state, effects),
            Dialog::Menu(mut menu) => {
                let action = menu.key(key);
                self.menu_action(action, menu, effects);
            }
            Dialog::Settings(mut settings) => {
                let outcome = settings.key(key, &mut self.theme, effects);
                self.settings_outcome(outcome, settings, effects);
            }
            dialog @ Dialog::Quit(_) => {
                self.dialog = Some(dialog);
                self.quit_dialog_key(key, effects);
            }
            Dialog::Targets(picker) => self.targets_key(key, picker),
            Dialog::Welcome(welcome) => {
                let action = welcome.key(key);
                self.welcome_action(action, welcome, effects);
            }
            Dialog::WhatsNew(mut dialog) => {
                let action = dialog.key(key);
                self.whats_new_action(action, dialog, effects);
            }
            Dialog::Errors(state) => self.errors_key(key, state, effects),
            Dialog::Connect(dialog) => self.connect_key(key, dialog, effects),
            Dialog::Pair(dialog) => self.pair_key(key, dialog, effects),
        }
    }

    /// Keys in the connect modal, as its [`crate::connect::Action`]s.
    fn connect_key(
        &mut self,
        key: KeyEvent,
        mut dialog: Box<crate::connect::ConnectDialog>,
        effects: &mut Vec<Effect>,
    ) {
        use crate::connect::{Action, Step};
        if dialog.step == Step::Connected {
            if !self.sponsor_key(key, &mut dialog.sponsor_choice, effects) {
                self.dialog = Some(Dialog::Connect(dialog));
            }
            return;
        }
        match dialog.key(key) {
            Action::Stay => self.dialog = Some(Dialog::Connect(dialog)),
            Action::Close => {
                if dialog.attached() {
                    effects.push(Effect::ConnectDetach);
                    // Before the box is named, the daemon may still be
                    // pairing; it goes on without this modal.
                    self.set_notice(if dialog.host.is_empty() {
                        "the daemon finishes pairing with the box".to_owned()
                    } else {
                        format!(
                            "the daemon finishes the attempt to connect {}",
                            text::clean(&dialog.host)
                        )
                    });
                    self.fetch_boxes(effects);
                }
            }
            Action::Connect => self.connect_box(dialog, effects),
            Action::Pair { p2p_code, name } => {
                self.boxes.connects += 1;
                dialog.generation = self.boxes.connects;
                dialog.link = crate::connect::Link::default();
                dialog.step = Step::Waiting;
                effects.push(Effect::ConnectP2pCode {
                    generation: dialog.generation,
                    p2p_code,
                    name,
                });
                self.dialog = Some(Dialog::Connect(dialog));
            }
            Action::Save(command) => {
                self.boxes.connects += 1;
                dialog.generation = self.boxes.connects;
                dialog.step = Step::Saving;
                effects.push(Effect::SaveBoxCommand {
                    generation: dialog.generation,
                    host: dialog.host.clone(),
                    command,
                });
                self.dialog = Some(Dialog::Connect(dialog));
            }
            Action::Answer { stream_id, answer } => {
                dialog.step = Step::Waiting;
                effects.push(Effect::ConnectAnswer { stream_id, answer });
                self.dialog = Some(Dialog::Connect(dialog));
            }
        }
    }

    /// Keys of a dialog with the sponsor notice: `s` opens the repository and
    /// `d` its sponsor dialog in the browser, up and down move `choice` in
    /// [`SPONSOR_CHOICES`] as in the quit dialog, `enter` acts on it ("don't
    /// show this again" turns the notice off in the user config as the
    /// options page would), esc closes. True when the dialog closes.
    fn sponsor_key(
        &mut self,
        key: KeyEvent,
        choice: &mut usize,
        effects: &mut Vec<Effect>,
    ) -> bool {
        use devlanes_cli::sponsor::{REPOSITORY_URL, SPONSOR_URL};
        let last = SPONSOR_CHOICES.len() - 1;
        match key.code {
            KeyCode::Char('s') => effects.push(Effect::OpenUrl(REPOSITORY_URL.to_owned())),
            KeyCode::Char('d') => effects.push(Effect::OpenUrl(SPONSOR_URL.to_owned())),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => *choice = (*choice + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                *choice = choice.saturating_sub(1);
            }
            KeyCode::Enter => {
                if *choice == 1 {
                    self.sponsor_notice = false;
                    effects.push(Effect::Settings(crate::settings::Request::Save {
                        changes: vec![(SPONSOR_NOTICE_KEY.to_owned(), Some(Value::Bool(false)))],
                    }));
                }
                return true;
            }
            KeyCode::Esc | KeyCode::Char('q') => return true,
            _ => {}
        }
        false
    }

    /// Keys in the pairing modal: `p` gets a new pairing code, `s` a short
    /// pairing code, `y` copies the pairing code, or the short one when
    /// there is no pairing code, `c` the short one next to a pairing code,
    /// `o` opens the options while connections are off, the rest closes it.
    /// Each key sends at most one request; drawing and ticks send none.
    fn pair_key(
        &mut self,
        key: KeyEvent,
        mut dialog: Box<crate::connect::PairDialog>,
        effects: &mut Vec<Effect>,
    ) {
        // Once the other machine paired, the modal is open only for the
        // sponsor notice after a pairing peer to peer; any other pairing
        // closes it in `clients_loaded`.
        if dialog.paired.is_some() {
            if !self.sponsor_key(key, &mut dialog.sponsor_choice, effects) {
                self.dialog = Some(Dialog::Pair(dialog));
            }
            return;
        }
        let copied = match key.code {
            KeyCode::Char('y') => dialog.p2p_code().or_else(|| dialog.short_code()),
            KeyCode::Char('c') if dialog.p2p_code().is_some() => dialog.short_code(),
            _ => None,
        };
        // Each request mints a code, and a pairing code starts this
        // machine's networking, so a held key or a press while one is out
        // asks nothing.
        let repeat = key.kind == crate::keys::KeyEventKind::Repeat;
        match key.code {
            KeyCode::Char('p' | 's') if repeat || dialog.asking() => {
                self.dialog = Some(Dialog::Pair(dialog));
            }
            // Windows reports no key repeat, so a held key arrives as
            // presses: each waits a second after the last answer.
            KeyCode::Char('p' | 's') if dialog.too_soon(self.now()) => {
                self.dialog = Some(Dialog::Pair(dialog));
            }
            KeyCode::Char('p') => self.pair(effects),
            KeyCode::Char('y' | 'c') => {
                if let Some(text) = copied {
                    self.copy(text.to_owned(), effects);
                }
                self.dialog = Some(Dialog::Pair(dialog));
            }
            KeyCode::Char('s') => {
                if dialog.ask_short() {
                    effects.push(Effect::MintShortCode {
                        generation: dialog.generation,
                    });
                }
                self.dialog = Some(Dialog::Pair(dialog));
            }
            KeyCode::Char('o') if matches!(dialog.state, crate::connect::PairState::Off { .. }) => {
                self.open_options("remote.allow_connections", effects);
            }
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {}
            _ => self.dialog = Some(Dialog::Pair(dialog)),
        }
    }

    /// Opens the error list on the newest error.
    fn open_errors(&mut self) {
        if self.errors.is_empty() {
            self.set_notice("no errors since this TUI started".into());
            return;
        }
        self.dialog = Some(Dialog::Errors(ErrorsDialog::default()));
    }

    /// Keys in the error list: h and l step through the errors, j and k
    /// scroll a long one, y copies it.
    fn errors_key(&mut self, key: KeyEvent, mut state: ErrorsDialog, effects: &mut Vec<Effect>) {
        let last = self.errors.len().saturating_sub(1);
        let max = state.max_scroll.get();
        // The box may have grown since the scroll was set.
        state.scroll = state.scroll.min(max);
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | 'e') => return,
            KeyCode::Left | KeyCode::Char('h') if state.index < last => {
                state.index += 1;
                state.scroll = 0;
            }
            KeyCode::Right | KeyCode::Char('l') if state.index > 0 => {
                state.index -= 1;
                state.scroll = 0;
            }
            KeyCode::Down | KeyCode::Char('j') => state.scroll = (state.scroll + 1).min(max),
            KeyCode::Up | KeyCode::Char('k') => state.scroll = state.scroll.saturating_sub(1),
            KeyCode::PageDown => state.scroll = (state.scroll + 10).min(max),
            KeyCode::PageUp => state.scroll = state.scroll.saturating_sub(10),
            KeyCode::Char('y') => {
                if let Some(entry) = self.errors.get(state.index) {
                    let text = entry.lines().join("\n");
                    self.copy(text, effects);
                }
            }
            _ => {}
        }
        self.dialog = Some(Dialog::Errors(state));
    }

    /// Opens the welcome once the first status and the dismissed notices are
    /// both in, unless it was closed before in this home. Once it is gone,
    /// opens the release highlights when the binary asked for it; never over another
    /// dialog.
    fn show_welcome(&mut self) {
        if !self.loaded || self.release.0.is_none() || self.dialog.is_some() {
            return;
        }
        let dismissed = self.release.1.iter().any(|key| key == crate::welcome::KEY);
        if !dismissed {
            self.dialog = Some(Dialog::Welcome(crate::welcome::Welcome::default()));
        } else if std::mem::take(&mut self.whats_new_pending) {
            self.dialog = Some(Dialog::WhatsNew(Default::default()));
        }
    }

    /// What a key or click in the release highlights asked for. Closing it
    /// lets the setup prompt show.
    fn whats_new_action(
        &mut self,
        action: crate::whats_new::Action,
        dialog: crate::whats_new::WhatsNewDialog,
        effects: &mut Vec<Effect>,
    ) {
        use crate::whats_new::Action;
        match action {
            Action::Stay => self.dialog = Some(Dialog::WhatsNew(dialog)),
            Action::OpenPage => {
                // No notes, no release to point at.
                if let Some(notes) = self.whats_new.as_ref().filter(|notes| !notes.is_empty()) {
                    effects.push(Effect::OpenUrl(notes.url()));
                }
                self.dialog = Some(Dialog::WhatsNew(dialog));
            }
            Action::Close => self.offer_setup(),
            Action::Quit => {
                self.global_key(
                    KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
                    effects,
                );
            }
        }
    }

    /// What a key or click in the welcome asked for. Leaving it in any way
    /// hides it for good.
    fn welcome_action(
        &mut self,
        action: crate::welcome::Action,
        welcome: crate::welcome::Welcome,
        effects: &mut Vec<Effect>,
    ) {
        use crate::welcome::{Action, DOCS_URL, KEY};
        match action {
            Action::Stay => self.dialog = Some(Dialog::Welcome(welcome)),
            Action::OpenDocs => {
                effects.push(Effect::OpenUrl(DOCS_URL.into()));
                self.dialog = Some(Dialog::Welcome(welcome));
            }
            Action::Close | Action::Quit => {
                self.release.1.push(KEY.into());
                effects.push(Effect::DismissNotice(KEY.into()));
                if action == Action::Quit {
                    self.global_key(
                        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
                        effects,
                    );
                } else {
                    self.show_welcome();
                    self.offer_setup();
                }
            }
        }
    }

    /// What a key or click in the Esc menu asked for.
    fn menu_action(
        &mut self,
        action: crate::menu::Action,
        menu: crate::menu::Menu,
        effects: &mut Vec<Effect>,
    ) {
        use crate::menu::{Action, Item};
        match action {
            Action::Stay => self.dialog = Some(Dialog::Menu(menu)),
            Action::Close => {}
            Action::Pick(Item::Options) => self.open_options("", effects),
            Action::Pick(Item::WhatsNew) => {
                self.dialog = Some(Dialog::WhatsNew(Default::default()))
            }
            Action::Pick(Item::Help) => self.dialog = Some(Dialog::Help),
            // The same path as q, so quitting asks what q asks.
            Action::Pick(Item::Quit) => {
                self.global_key(
                    KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
                    effects,
                );
            }
        }
    }

    /// Opens the options page and loads config.yaml, with setting `key`
    /// selected when one is named.
    fn open_options(&mut self, key: &str, effects: &mut Vec<Effect>) {
        let mut settings = Box::<crate::settings::Settings>::default();
        if !key.is_empty() {
            settings.select(key);
        }
        self.dialog = Some(Dialog::Settings(settings));
        effects.push(Effect::Settings(crate::settings::Request::Load));
    }

    /// What a key or click on the options page asked for.
    fn settings_outcome(
        &mut self,
        outcome: crate::settings::Outcome,
        settings: Box<crate::settings::Settings>,
        effects: &mut Vec<Effect>,
    ) {
        use crate::settings::Outcome;
        if outcome != Outcome::Stay && !settings.restart.is_empty() {
            self.set_notice("changed settings apply after a daemon restart: D, then R".into());
        }
        // Whether this machine takes connections may have changed.
        if outcome != Outcome::Stay && self.view == View::Boxes {
            self.fetch_clients(effects);
        }
        match outcome {
            Outcome::Stay => self.dialog = Some(Dialog::Settings(settings)),
            Outcome::Menu => self.dialog = Some(Dialog::Menu(crate::menu::Menu::default())),
            Outcome::Close => {}
            Outcome::Quit => {
                let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
                self.global_key(ctrl_c, effects);
            }
            Outcome::RestartDaemon => self.daemon_prompt(
                "Restart the daemon?",
                "restart",
                "This TUI reconnects on its own.",
                Effect::RestartDaemon,
            ),
        }
    }

    /// Keys in the profile picker.
    fn profiles_key(
        &mut self,
        key: KeyEvent,
        lane: String,
        state: ProfilesState,
        effects: &mut Vec<Effect>,
    ) {
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
            return;
        }
        let ProfilesState::Ready {
            mut items,
            mut index,
        } = state
        else {
            // Nothing to pick while loading or on an older daemon.
            self.dialog = Some(Dialog::Profiles { lane, state });
            return;
        };
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                index = (index + 1).min(items.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => index = index.saturating_sub(1),
            KeyCode::Char(' ') => {
                if let Some(item) = items.get_mut(index) {
                    item.checked = !item.checked;
                }
            }
            // A config without profiles has nothing to pick; Enter starts nothing.
            KeyCode::Enter if items.is_empty() => {}
            KeyCode::Enter => {
                // List order, so later profiles' env wins the way the config reads.
                let mut profiles: Vec<String> = items
                    .iter()
                    .filter(|item| item.checked)
                    .map(|item| item.profile.name.clone())
                    .collect();
                let label = if profiles.is_empty() {
                    // An empty list would make the daemon reuse the lane's last
                    // profiles; `default` is accepted even when the config has no
                    // such profile, and then means none.
                    let default = items.iter().find(|item| item.profile.is_default);
                    profiles.push(
                        default.map_or_else(|| "default".into(), |item| item.profile.name.clone()),
                    );
                    match default {
                        Some(_) => format!("start {lane} with the default profile"),
                        None => format!("start {lane} without a profile"),
                    }
                } else {
                    format!("start {lane} with {}", profiles.join(", "))
                };
                self.pending_begin(&lane);
                effects.push(Effect::Control {
                    action: self.next_action(),
                    method: Method::Start,
                    target: Target::Lane(lane.clone()),
                    lane,
                    selection: Selection {
                        profiles,
                        ..Selection::default()
                    },
                    label,
                });
                return;
            }
            _ => {}
        }
        self.dialog = Some(Dialog::Profiles {
            lane,
            state: ProfilesState::Ready { items, index },
        });
    }

    /// Fills the picker with the lane's profiles, checking the ones it runs now.
    fn profiles_loaded(
        &mut self,
        lane: String,
        result: Result<crate::api::ProfileList, ApiError>,
        effects: &mut Vec<Effect>,
    ) {
        let open =
            matches!(&self.dialog, Some(Dialog::Profiles { lane: open, .. }) if *open == lane);
        let current = self
            .lanes
            .iter()
            .find(|l| l.reference == lane)
            .map(lane_profiles)
            .unwrap_or_default();
        match result {
            Ok(list) if open => {
                let items: Vec<ProfileChoice> = list
                    .items
                    .into_iter()
                    .map(|profile| ProfileChoice {
                        checked: current.contains(&profile.name),
                        profile,
                    })
                    .collect();
                self.dialog = Some(Dialog::Profiles {
                    lane,
                    state: ProfilesState::Ready { items, index: 0 },
                });
            }
            // The picker was closed while loading; nothing to show.
            Ok(_) => {}
            Err(error) if crate::api::is_unsupported(&error) => {
                if open {
                    self.dialog = Some(Dialog::Profiles {
                        lane,
                        state: ProfilesState::Unsupported,
                    });
                }
            }
            Err(error) => {
                if open {
                    self.dialog = None;
                }
                self.api_error(&format!("load profiles of {lane}"), None, error, effects);
            }
        }
    }

    /// What the monitor asks `metrics` for: one raw sample per second for as
    /// many seconds as the widest graph has columns (before the first frame,
    /// two per terminal column), at most the daemon's raw ring.
    pub fn metrics_query(&self) -> MetricsQuery {
        let seconds = match self.monitor_seconds.get() {
            0 => usize::from(self.size.0) * 2,
            seconds => seconds,
        };
        let range_ms = (seconds as u64 * 1000).clamp(60_000, crate::monitor::RAW_RANGE_MS);
        MetricsQuery {
            range_ms,
            points: 0,
        }
    }

    /// Keys on the monitor.
    fn monitor_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        let rows = self.monitor_rows();
        let page = usize::from(self.size.1 / 2).max(1);
        let index = self.monitor.index;
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.monitor.select_index(&rows, index + 1),
            KeyCode::Char('k') | KeyCode::Up => {
                self.monitor.select_index(&rows, index.saturating_sub(1));
            }
            KeyCode::PageDown => self.monitor.select_index(&rows, index + page),
            KeyCode::PageUp => self.monitor.select_index(&rows, index.saturating_sub(page)),
            KeyCode::Char('g') | KeyCode::Home => self.monitor.select_index(&rows, 0),
            KeyCode::Char('G') | KeyCode::End => self.monitor.select_index(&rows, usize::MAX),
            KeyCode::Left | KeyCode::Char('<') => self.monitor.sort = self.monitor.sort.step(-1),
            KeyCode::Right | KeyCode::Char('>') => self.monitor.sort = self.monitor.sort.step(1),
            KeyCode::Char('i') => self.monitor.reverse = !self.monitor.reverse,
            KeyCode::Char('e') => self.monitor.flat = !self.monitor.flat,
            KeyCode::Char('/') => self.monitor.editing = true,
            KeyCode::Char('z') => self.monitor.zoom = !self.monitor.zoom,
            KeyCode::Char('c') => self.monitor.memory_first = false,
            KeyCode::Char('m') => self.monitor.memory_first = true,
            KeyCode::Char('h') => match rows.get(index) {
                Some(MonitorRow::Group(group)) => {
                    self.monitor.folded.insert(group.key.clone());
                }
                Some(MonitorRow::Entry(entry)) if !self.monitor.flat => {
                    self.monitor.selected = Some(MonitorId::Group(entry.lane.clone()));
                }
                _ => {}
            },
            KeyCode::Char('l') => {
                if let Some(MonitorRow::Group(group)) = rows.get(index) {
                    self.monitor.folded.remove(&group.key);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => match rows.get(index) {
                Some(MonitorRow::Group(group)) => {
                    if !self.monitor.folded.remove(&group.key) {
                        self.monitor.folded.insert(group.key.clone());
                    }
                }
                Some(MonitorRow::Entry(entry)) => self.open_from_monitor(entry, effects),
                Some(MonitorRow::Daemon(_)) | None => {}
            },
            KeyCode::Char('s') => self.monitor_control(Method::Start, &rows, effects),
            KeyCode::Char('x') => self.monitor_control(Method::Stop, &rows, effects),
            KeyCode::Char('r') => self.monitor_control(Method::Restart, &rows, effects),
            _ => {}
        }
        self.clamp_monitor();
        // Keys bring the selection into view, wherever the wheel left it.
        if self.monitor.index != index {
            let height = self.monitor_height();
            let scrolling = crate::monitor::scrolling(&self.monitor_rows());
            self.monitor.reveal(height, scrolling);
        }
    }

    /// Rows the monitor table shows; before its first frame, half the screen.
    fn monitor_height(&self) -> usize {
        match self.monitor_table_rows.get() {
            0 => usize::from(self.size.1 / 2),
            rows => rows,
        }
    }

    /// Esc on the monitor steps back one thing at a time: the detail zoom,
    /// then a kept filter; true when it did one of them.
    fn monitor_back(&mut self) -> bool {
        if self.monitor.zoom {
            self.monitor.zoom = false;
        } else if !self.monitor.filter.is_empty() {
            self.monitor.filter.clear();
            self.clamp_monitor();
        } else {
            return false;
        }
        true
    }

    /// Enter on a unit row: its project, lane and row, with its terminal.
    fn open_from_monitor(&mut self, entry: &crate::monitor::Entry, effects: &mut Vec<Effect>) {
        if entry.is_container() {
            self.set_notice(format!(
                "{} is a container: it has no terminal",
                entry.label
            ));
            return;
        }
        if entry.metrics.removed {
            self.set_notice(format!("{} no longer exists", entry.metrics.lane));
            return;
        }
        if !self.lanes.iter().any(|l| l.reference == entry.lane) {
            return;
        }
        self.view = View::Project;
        self.select(Selected::unit(&entry.lane, &entry.unit), effects);
    }

    /// `s`, `x` and `r` on the monitor: a unit row acts on the unit, a lane
    /// row on the whole lane. Containers start and stop with their lane.
    fn monitor_control(&mut self, method: Method, rows: &[MonitorRow], effects: &mut Vec<Effect>) {
        let verb = method_verb(method);
        match rows.get(self.monitor.index) {
            // The reference may name a newer lane by now, which the key must
            // not start or stop.
            Some(MonitorRow::Entry(entry)) if entry.metrics.removed => {
                self.set_notice(format!("{} no longer exists", entry.metrics.lane));
            }
            Some(MonitorRow::Group(group)) if group.removed => {
                self.set_notice(format!(
                    "{} no longer exists",
                    group
                        .key
                        .strip_suffix(crate::monitor::REMOVED)
                        .unwrap_or(&group.key)
                ));
            }
            Some(MonitorRow::Entry(entry)) if entry.is_container() => {
                self.set_notice(format!(
                    "{} starts and stops with its lane; select the lane row",
                    entry.label
                ));
            }
            Some(MonitorRow::Entry(entry)) => {
                let state = entry.summary.as_ref().map(|u| u.state.as_str());
                let reference = unit_ref(&entry.lane, &entry.unit);
                if method == Method::Start && state.is_some_and(is_active) {
                    self.set_notice(if state == Some("queued") {
                        format!("{reference} is already queued")
                    } else {
                        format!("{reference} already running")
                    });
                    return;
                }
                self.pending_begin(&entry.lane);
                let target = Target::Unit {
                    lane: entry.lane.clone(),
                    unit: entry.unit.clone(),
                };
                let action = self.next_action();
                if method == Method::Start {
                    self.mark_queued(&entry.lane, std::slice::from_ref(&reference), action);
                } else {
                    self.clear_optimistic(&entry.lane, std::slice::from_ref(&reference), None);
                }
                effects.push(Effect::Control {
                    action,
                    method,
                    lane: entry.lane.clone(),
                    selection: devlanes_proto::Selection {
                        units: vec![reference.clone()],
                        ..Default::default()
                    },
                    label: format!("{verb} {reference}"),
                    target,
                });
            }
            Some(MonitorRow::Group(group)) if !group.shared => {
                // As on the lane's row in the list: `r` reloads a lane with changes,
                // and does not start a stopped lane by restarting it.
                let lane = self.lanes.iter().find(|lane| lane.reference == group.key);
                let reloads = method == Method::Restart && lane.is_some_and(tree::reloads_on_r);
                let (method, verb) = if reloads {
                    (Method::Reload, method_verb(Method::Reload))
                } else {
                    (method, verb)
                };
                if method == Method::Restart && lane.is_some_and(|lane| !tree::lane_is_live(lane)) {
                    self.set_notice(format!("nothing running in {}", group.key));
                    return;
                }
                self.pending_begin(&group.key);
                let target = Target::Lane(group.key.clone());
                if method != Method::Start {
                    self.clear_optimistic(&group.key, &[], None);
                }
                effects.push(Effect::Control {
                    action: self.next_action(),
                    method,
                    lane: group.key.clone(),
                    selection: devlanes_proto::Selection::default(),
                    label: format!("{verb} {}", group.key),
                    target,
                });
            }
            Some(MonitorRow::Group(group)) => {
                self.set_notice(format!("{} starts and stops with its lanes", group.key));
            }
            Some(MonitorRow::Daemon(_)) => {
                self.set_notice("The daemon starts and stops from the daemon page (D)".to_owned());
            }
            None => {}
        }
    }

    /// `S`: every service of the shown lane that does not run yet, autostart
    /// or not, named one by one.
    fn start_everything(&mut self, effects: &mut Vec<Effect>) {
        let Some(lane) = self.selected_lane() else {
            return;
        };
        let reference = lane.reference.clone();
        let units: Vec<String> = lane
            .units
            .iter()
            .filter(|u| tree::role(u) == tree::Role::Service && !is_active(&u.state))
            .map(|u| unit_ref(&reference, &u.name))
            .collect();
        if units.is_empty() {
            self.set_notice(format!("every service in {reference} already runs"));
            return;
        }
        self.pending_begin(&reference);
        let action = self.next_action();
        self.mark_queued(&reference, &units, action);
        effects.push(Effect::Control {
            action,
            method: Method::Start,
            lane: reference.clone(),
            selection: Selection {
                units,
                ..Selection::default()
            },
            label: format!("start every service in {reference}"),
            target: Target::Lane(reference),
        });
    }

    /// Keys while the monitor filter takes typing.
    fn monitor_filter_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        match key.code {
            KeyCode::Esc => {
                self.monitor.filter.clear();
                self.monitor.editing = false;
            }
            KeyCode::Enter => self.monitor.editing = false,
            KeyCode::Backspace => {
                self.monitor.filter.pop();
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.quit(effects);
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.monitor.filter.push(c);
            }
            _ => {}
        }
        self.clamp_monitor();
    }

    // ---- actions ----------------------------------------------------------

    /// `s`, `x` and `r` on the selected row: the whole lane, a section or
    /// group (its units), one unit, or a task (`s` and `r` run it).
    fn control(&mut self, method: Method, effects: &mut Vec<Effect>) {
        let Some(lane) = self.selected_lane() else {
            return;
        };
        let reference = lane.reference.clone();
        let Some(row) = self.selected_id().cloned() else {
            return;
        };
        let method =
            if method == Method::Restart && row == RowId::WholeLane && tree::reloads_on_r(lane) {
                Method::Reload
            } else {
                method
            };
        let verb = method_verb(method);
        // An external port has no process to start or stop.
        if let RowId::Unit(name) = &row
            && lane
                .units
                .iter()
                .any(|u| u.name == *name && tree::role(u) == tree::Role::External)
        {
            self.set_notice(format!(
                "{name} is an infra.external port, which devlanes does not start or stop"
            ));
            return;
        }
        // `(unit, what run takes)`: a setup step's unit `setup.db` runs as `infra.setup.db`.
        let task = match &row {
            RowId::Task(name) => Some((name.clone(), name.clone())),
            RowId::Unit(name) => lane
                .units
                .iter()
                .find(|u| u.name == *name)
                .and_then(tree::run_name)
                .map(|run| (name.clone(), run)),
            _ => None,
        };
        if let Some((unit, task)) = task {
            let running = lane
                .units
                .iter()
                .any(|u| u.name == unit && is_active(&u.state));
            match method {
                Method::Stop if running => {}
                Method::Stop => {
                    self.set_notice(format!("{unit} is not running"));
                    return;
                }
                _ => {
                    self.run_task(reference, task, effects);
                    return;
                }
            }
        }
        let (units, target, error_target) = match &row {
            // A start of what already runs would only come back as `already_running`.
            RowId::Unit(name)
                if method == Method::Start
                    && lane
                        .units
                        .iter()
                        .any(|u| u.name == *name && is_active(&u.state)) =>
            {
                let queued = lane
                    .units
                    .iter()
                    .any(|u| u.name == *name && u.state == "queued");
                let unit = unit_ref(&reference, name);
                self.set_notice(if queued {
                    format!("{unit} is already queued")
                } else {
                    format!("{unit} already running")
                });
                return;
            }
            RowId::Unit(name) => {
                let unit = unit_ref(&reference, name);
                let error = Target::Unit {
                    lane: reference.clone(),
                    unit: name.clone(),
                };
                (vec![unit.clone()], unit, error)
            }
            RowId::Section(_) | RowId::Group(..) => {
                let nodes = self.nodes();
                let members = tree::headers(&nodes)
                    .into_iter()
                    .find(|node| node.id == row)
                    .map(Node::leaves)
                    .unwrap_or_default();
                // Start sends every unit; stop and restart only what runs.
                let runnable: Vec<&UnitSummary> = members
                    .iter()
                    .filter_map(|id| match id {
                        RowId::Unit(name) => lane.units.iter().find(|u| u.name == *name),
                        _ => None,
                    })
                    .filter(|u| matches!(tree::role(u), tree::Role::Service | tree::Role::Exec))
                    .collect();
                let units: Vec<String> = runnable
                    .iter()
                    .filter(|u| (method == Method::Start) != is_active(&u.state))
                    .map(|u| unit_ref(&reference, &u.name))
                    .collect();
                if units.is_empty() {
                    let queued = runnable.iter().any(|u| u.state == "queued");
                    self.set_notice(match method {
                        Method::Start if queued => {
                            "everything here is already running or queued".into()
                        }
                        Method::Start => "everything here is already running".into(),
                        _ => "nothing running here".into(),
                    });
                    return;
                }
                let count = units.len();
                let what = match count {
                    1 => units[0].clone(),
                    n => format!("{n} units in {reference}"),
                };
                (units, what, Target::Lane(reference.clone()))
            }
            RowId::Container(_) => {
                self.set_notice(
                    "containers follow the lane: s on the whole lane starts them".into(),
                );
                return;
            }
            // A whole-lane restart of a stopped lane would start it, which is `s`.
            RowId::WholeLane if method == Method::Restart && !tree::lane_is_live(lane) => {
                self.set_notice(format!("nothing running in {reference}"));
                return;
            }
            RowId::WholeLane | RowId::Task(_) => (
                Vec::new(),
                reference.clone(),
                Target::Lane(reference.clone()),
            ),
            RowId::Gap(_) => return,
        };
        // `s` on the lane brings back what it ran before, as a plain `devlanes
        // start` does, or with `start.restore: false` its default selection;
        // `S` starts everything.
        let profiles = if method == Method::Start && row == RowId::WholeLane && self.start_default {
            vec![devlanes_proto::DEFAULT_PROFILE.to_owned()]
        } else {
            Vec::new()
        };
        self.pending_begin(&reference);
        let action = self.next_action();
        if method == Method::Start {
            if matches!(row, RowId::Unit(_) | RowId::Section(_) | RowId::Group(..)) {
                self.mark_queued(&reference, &units, action);
            }
        } else {
            // A stop or restart decides what its units are next; the daemon
            // reports them. Units it does not name keep their local `queued`.
            self.clear_optimistic(&reference, &units, None);
        }
        effects.push(Effect::Control {
            action,
            method,
            lane: reference,
            selection: Selection {
                units,
                profiles,
                ..Selection::default()
            },
            label: format!("{verb} {target}"),
            target: error_target,
        });
    }

    /// Runs a task; asks first only when its config sets `confirm`, as
    /// `devlanes run` does.
    fn run_task(&mut self, lane: String, task: String, effects: &mut Vec<Effect>) {
        // Teardown entries undo setup (drop a database, a bucket) on one key.
        let teardown = task.starts_with("infra.teardown.");
        let confirm = teardown
            || self
                .task_info(&lane, &task)
                .is_some_and(|info| info.confirm);
        let effect = Effect::Run {
            lane: lane.clone(),
            params: RunParams {
                task: task.clone(),
                env: BTreeMap::new(),
                // The TUI shows the task in its pane instead of streaming the request.
                detach: true,
                terminal: true,
            },
            // Only a confirmed dialog answers the task's confirm.
            yes: confirm,
        };
        if confirm {
            self.dialog = Some(Dialog::Confirm {
                title: "run",
                prompt: format!("Run {task} in {lane}?"),
                detail: vec![if teardown {
                    "Teardown entries undo what setup made, such as the lane's database.".into()
                } else {
                    "Its config asks for a confirmation first.".into()
                }],
                action: "run",
                strict: false,
                effect: Box::new(effect),
            });
            return;
        }
        self.begin(&effect, effects);
        effects.push(effect);
    }

    /// Selects the task that just started; interactive tasks also get focus.
    fn run_done(
        &mut self,
        lane: String,
        task: String,
        result: Result<Value, ApiError>,
        effects: &mut Vec<Effect>,
    ) {
        self.pending_end(&lane);
        let unit = tree::run_unit(&task).to_owned();
        let target = Target::Unit {
            lane: lane.clone(),
            unit: unit.clone(),
        };
        match result {
            Ok(value) => {
                self.target_errors.remove(&target);
                self.set_notice(format!("started {task} in {lane}"));
                self.select(Selected::unit(&lane, &unit), effects);
                let interactive = value.get("interactive").and_then(Value::as_bool) == Some(true);
                if interactive {
                    // The task's stream becomes interactive; focus follows once it is live.
                    self.focus_terminal(effects);
                }
            }
            Err(error) => {
                // A task with a row (a unit, or one `task.list` names) keeps its
                // error there; any other attaches it to the lane.
                let listed = self
                    .lanes
                    .iter()
                    .find(|l| l.reference == lane)
                    .is_some_and(|l| l.units.iter().any(|u| u.name == unit))
                    || self.task_info(&lane, &unit).is_some();
                let target = if listed {
                    target
                } else {
                    Target::Lane(lane.clone())
                };
                self.api_error(
                    &format!("run {task} in {lane}"),
                    Some(target),
                    error,
                    effects,
                );
            }
        }
    }

    /// Opens the profile picker and asks the daemon for the lane's profiles.
    fn profile_prompt(&mut self, effects: &mut Vec<Effect>) {
        if let Some(lane) = self.selected_lane() {
            let lane = lane.reference.clone();
            self.dialog = Some(Dialog::Profiles {
                lane: lane.clone(),
                state: ProfilesState::Loading,
            });
            effects.push(Effect::FetchProfiles { lane });
        }
    }

    /// Opens the unit's address, or the lane's first unit address.
    fn open_url(&mut self, effects: &mut Vec<Effect>) {
        // `public_url` is the first host of `hosts` over https (with the
        // proxy's https port when it is not 443), the address people use;
        // older daemons only list it among `urls`, after the plain URL.
        let preferred = |unit: &UnitSummary| {
            unit.public_url
                .as_ref()
                .or_else(|| unit.urls.iter().find(|url| url.starts_with("https://")))
                .or_else(|| unit.urls.first())
                .cloned()
        };
        let url = match self.selected_unit() {
            Some(unit) => preferred(unit),
            None => self
                .selected_lane()
                .and_then(|lane| lane.units.iter().find_map(preferred)),
        };
        match url {
            Some(url) => effects.push(Effect::OpenUrl(url)),
            None => {
                let notice = match (self.selected_unit(), self.selected_lane()) {
                    (Some(unit), _) => format!("{} has no url", unit.label()),
                    (None, Some(lane)) => format!("no unit in {} has a url", lane.reference),
                    (None, None) => "no url".into(),
                };
                self.set_notice(notice);
            }
        }
    }

    // ---- scrollback and copy ---------------------------------------------

    /// Half a pane, the scroll step for page keys.
    fn page(&self) -> isize {
        isize::try_from(self.pane_size().1 / 2).unwrap_or(1).max(1)
    }

    /// Scrolls the pane over the lines above the unit's screen; nearing the
    /// oldest kept reads the page before it from the log.
    fn scroll(&mut self, delta: isize, effects: &mut Vec<Effect>) {
        let Some(attached) = self.attached.as_mut() else {
            return;
        };
        if matches!(attached.mode, PaneMode::Copy(_)) {
            return;
        }
        attached.screen.scroll_by(delta);
        effects.extend(older_page(attached));
    }

    /// Puts a page of log lines above the oldest the pane keeps.
    fn logs(
        &mut self,
        generation: u64,
        result: Result<Page<LogLine>, ApiError>,
        effects: &mut Vec<Effect>,
    ) {
        // A page for a unit that is no longer shown has no place to go.
        let Some(attached) = self.attached_mut(generation) else {
            return;
        };
        match result {
            Ok(page) => {
                attached.screen.prepend(page);
                // A short page leaves the top in view: the next one is due.
                effects.extend(older_page(attached));
            }
            Err(error) => {
                attached.screen.older_failed();
                let what = match &attached.remote {
                    // The pane or its banner says these; the next scroll asks again.
                    Some(_) if quiet_box_error(&error) => None,
                    Some(remote) => Some(box_log_what("load", remote, &attached.unit)),
                    None => Some(format!(
                        "load logs of {}",
                        unit_ref(&attached.lane, &attached.unit)
                    )),
                };
                if let Some(what) = what {
                    self.api_error(&what, None, error, effects);
                }
            }
        }
    }

    /// Enters copy mode with the cursor at the bottom-left of the pane.
    fn enter_copy(&mut self) {
        let Some(attached) = self.attached.as_mut() else {
            self.set_notice("select a unit with output first".into());
            return;
        };
        // The pane shows the container's facts then, not a grid to select in.
        if (attached.container || attached.remote.is_some())
            && matches!(attached.state, AttachState::Failed(_))
        {
            self.set_notice("no logs to select: the pane says why".into());
            return;
        }
        let (rows, _) = attached.screen.size();
        attached.mode = PaneMode::Copy(CopyState {
            cursor: (rows.saturating_sub(1), 0),
            anchor: None,
        });
    }

    /// Keys in copy mode.
    fn copy_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        let Some(attached) = self.attached.as_mut() else {
            return;
        };
        let (rows, columns) = attached.screen.size();
        let PaneMode::Copy(state) = &mut attached.mode else {
            return;
        };
        let last_column = columns.saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => attached.mode = PaneMode::Live,
            KeyCode::Char('h') | KeyCode::Left => state.cursor.1 = state.cursor.1.saturating_sub(1),
            KeyCode::Char('l') | KeyCode::Right => {
                state.cursor.1 = (state.cursor.1 + 1).min(last_column);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if state.cursor.0 == 0 {
                    // At the top edge the view scrolls instead of the cursor.
                    attached.screen.scroll_by(1);
                    effects.extend(older_page(attached));
                } else {
                    state.cursor.0 -= 1;
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if state.cursor.0 + 1 >= rows {
                    attached.screen.scroll_by(-1);
                } else {
                    state.cursor.0 += 1;
                }
            }
            KeyCode::Char('0') | KeyCode::Home => state.cursor.1 = 0,
            KeyCode::Char('$') | KeyCode::End => state.cursor.1 = last_column,
            KeyCode::Char('v') | KeyCode::Char(' ') => {
                state.anchor = match state.anchor {
                    Some(_) => None,
                    None => Some(state.cursor),
                };
            }
            KeyCode::Char('y') | KeyCode::Enter => {
                // Without a selection, the cursor's line is copied.
                let (start, end) = match state.anchor {
                    Some(anchor) => (anchor, state.cursor),
                    None => ((state.cursor.0, 0), (state.cursor.0, last_column)),
                };
                let text = attached.screen.text_between(start, end);
                attached.mode = PaneMode::Live;
                let text = text.trim_end().to_owned();
                if !text.is_empty() {
                    self.copy(text, effects);
                }
            }
            _ => {}
        }
    }

    // ---- mouse ------------------------------------------------------------

    /// Clicks on tabs, chips, hints and rows; the wheel scrolls; a click in the
    /// pane types into the unit and a drag there selects text.
    fn mouse(&mut self, mouse: MouseEvent, effects: &mut Vec<Effect>) {
        let press = matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left));
        let position: Position = (mouse.column, mouse.row).into();
        match self.dialog.take() {
            Some(Dialog::Menu(mut menu)) => {
                let action = menu.mouse(mouse);
                self.menu_action(action, menu, effects);
                return;
            }
            Some(Dialog::Settings(mut settings)) => {
                let outcome = settings.mouse(mouse, &mut self.theme, effects);
                self.settings_outcome(outcome, settings, effects);
                return;
            }
            Some(Dialog::Welcome(welcome)) => {
                let action = welcome.mouse(mouse);
                self.welcome_action(action, welcome, effects);
                return;
            }
            Some(Dialog::WhatsNew(mut dialog)) => {
                let action = dialog.mouse(mouse);
                self.whats_new_action(action, dialog, effects);
                return;
            }
            other => self.dialog = other,
        }
        if let Some(Dialog::Errors(state)) = self.dialog.as_mut() {
            let max = state.max_scroll.get();
            state.scroll = state.scroll.min(max);
            match mouse.kind {
                MouseEventKind::ScrollDown => state.scroll = (state.scroll + 3).min(max),
                MouseEventKind::ScrollUp => state.scroll = state.scroll.saturating_sub(3),
                _ => {}
            }
        }
        if self.dialog.is_some() {
            // The sponsor address opens as `d` does.
            let on_link = self
                .sponsor_link
                .borrow()
                .is_some_and(|rect| rect.contains(position));
            if press && on_link {
                self.key(
                    KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
                    effects,
                );
                return;
            }
            // A click outside a dialog closes it; nothing it guards happens.
            let inside = self
                .dialog_area
                .borrow()
                .is_some_and(|rect| rect.contains(position));
            if press && !inside {
                // As Esc does, so an attached `connect` is let go.
                match self.dialog.take() {
                    Some(Dialog::Connect(dialog)) if dialog.holds_clicks() => {
                        self.dialog = Some(Dialog::Connect(dialog));
                    }
                    Some(Dialog::Connect(dialog)) => {
                        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
                        self.connect_key(esc, dialog, effects);
                    }
                    Some(Dialog::Confirm { effect, .. }) => self.setup_declined(&effect, effects),
                    _ => self.dialog = None,
                }
            }
            return;
        }
        if self.unavailable() {
            // Key hints still press their key; tabs, chips and rows are stale.
            let key = press
                .then(|| {
                    self.hits
                        .borrow()
                        .iter()
                        .find(|(rect, _)| rect.contains(position))
                        .map(|(_, click)| click.clone())
                })
                .flatten();
            match key {
                Some(Click::Key(code, modifiers)) => {
                    self.key(KeyEvent::new(code, modifiers), effects);
                }
                Some(_) => {}
                None => self.daemon_mouse(mouse, effects),
            }
            return;
        }
        let Some(layout) = self.areas() else {
            return;
        };
        if press {
            let click = self
                .hits
                .borrow()
                .iter()
                .find(|(rect, _)| rect.contains(position))
                .map(|(_, click)| click.clone());
            if let Some(click) = click {
                self.stop_typing();
                self.click(click, effects);
                return;
            }
        }
        match self.view {
            View::Project => self.project_mouse(mouse, &layout, effects),
            View::Monitor => self.monitor_mouse(mouse, &layout, effects),
            View::Daemon => self.daemon_mouse(mouse, effects),
            View::Boxes => self.boxes_mouse(mouse),
        }
    }

    /// The boxes view: a press selects the box or client under it, the wheel
    /// moves the selection.
    fn boxes_mouse(&mut self, mouse: MouseEvent) {
        let at: Position = (mouse.column, mouse.row).into();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let host = self
                    .boxes
                    .host_blocks
                    .borrow()
                    .iter()
                    .find(|(rect, _)| rect.contains(at))
                    .map(|(_, index)| *index);
                if let Some(index) = host {
                    self.boxes.part = BoxPart::Hosts;
                    self.boxes.host = index;
                    self.boxes.lane = None;
                    return;
                }
                let (rows, first) = self.boxes.clients_rows.get();
                if rows.contains(at) {
                    let index = first + usize::from(mouse.row - rows.y);
                    if index < self.boxes.clients.count() {
                        self.boxes.part = BoxPart::Clients;
                        self.boxes.clients.selected = index;
                        self.boxes.lane = None;
                    }
                }
            }
            MouseEventKind::ScrollUp => self.move_box_selection(-1),
            MouseEventKind::ScrollDown => self.move_box_selection(1),
            _ => {}
        }
    }

    /// The daemon tab: the wheel scrolls the checks box under the pointer and
    /// the log anywhere else. A press focuses the box it lands in; a drag
    /// there selects text as copy mode does and the release copies it.
    fn daemon_mouse(&mut self, mouse: MouseEvent, effects: &mut Vec<Effect>) {
        let checks = self.daemon_checks_view.get();
        let over_checks = self
            .daemon_checks_box
            .get()
            .contains((mouse.column, mouse.row).into());
        let shown = self.daemon_shown().1.len();
        let max = self.daemon_log_layout(shown).max_scroll;
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if over_checks => {
                let scroll = self.daemon.checks_scroll.min(checks.max_scroll);
                self.daemon.checks_scroll = if mouse.kind == MouseEventKind::ScrollUp {
                    scroll.saturating_sub(3)
                } else {
                    (scroll + 3).min(checks.max_scroll)
                };
            }
            MouseEventKind::Down(MouseButton::Left) if over_checks => {
                self.daemon.focus = DaemonBox::Checks;
                // The cells are mapped through the rows as drawn, which use the clamped scroll.
                self.daemon.checks_scroll = self.daemon.checks_scroll.min(checks.max_scroll);
                // A release lost outside the window would leave the log's press
                // to take over the next drag; copy mode follows the focus.
                self.daemon.press = None;
                self.daemon.copy = None;
                self.daemon.checks_press = self.checks_cell(mouse.column, mouse.row, false);
                if self.daemon.checks_press.is_some() {
                    self.daemon.checks_copy = None;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.daemon.checks_press.is_some() => {
                if let Some(anchor) = self.daemon.checks_press
                    && let Some(cursor) = self.checks_cell(mouse.column, mouse.row, true)
                {
                    self.daemon.checks_copy = Some(LogCopy {
                        cursor,
                        anchor: Some(anchor),
                    });
                }
            }
            MouseEventKind::Up(MouseButton::Left) if self.daemon.checks_press.is_some() => {
                let press = self.daemon.checks_press.take();
                let dragged = self.daemon.checks_copy.is_some_and(|copy| {
                    copy.anchor.is_some()
                        && copy.anchor == press
                        && copy.anchor != Some(copy.cursor)
                });
                if dragged {
                    let copy = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
                    self.checks_copy_key(copy, effects);
                }
            }
            MouseEventKind::ScrollUp => {
                self.daemon.scroll = (self.daemon.scroll + 3).min(max);
                if self.daemon.scroll > 0 {
                    self.daemon.paused = true;
                }
            }
            MouseEventKind::ScrollDown => {
                self.daemon.scroll = self.daemon.scroll.saturating_sub(3);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // The cells are mapped through the lines as drawn, which use the clamped scroll.
                self.daemon.scroll = self.daemon.scroll.min(max);
                if crate::blockcopy::contains(self.daemon_log_view.get(), mouse.column, mouse.row) {
                    self.daemon.focus = DaemonBox::Log;
                }
                self.daemon.checks_press = None;
                self.daemon.press = self.daemon_cell(mouse.column, mouse.row, false);
                if self.daemon.press.is_some() {
                    self.daemon.copy = None;
                    self.daemon.checks_copy = None;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(anchor) = self.daemon.press
                    && let Some(cursor) = self.daemon_cell(mouse.column, mouse.row, true)
                {
                    self.daemon.copy = Some(LogCopy {
                        cursor,
                        anchor: Some(anchor),
                    });
                    // Arriving lines would move the text under the selection.
                    self.daemon.paused = true;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let press = self.daemon.press.take();
                let dragged = self.daemon.copy.is_some_and(|copy| {
                    copy.anchor.is_some()
                        && copy.anchor == press
                        && copy.anchor != Some(copy.cursor)
                });
                if dragged {
                    let page = usize::from(self.size.1 / 2).max(1);
                    let copy = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
                    self.daemon_copy_key(copy, page, effects);
                }
            }
            _ => {}
        }
    }

    /// The daemon log cell at screen `(column, row)`. Outside the lines shown
    /// it is `None`, or with `clamp` the nearest cell, so a drag past the
    /// box's edge selects up to its first or last line.
    fn daemon_cell(&self, column: u16, row: u16, clamp: bool) -> Option<crate::daemonlog::LogPos> {
        let view = self.daemon_log_view.get();
        if view.height == 0 {
            return None;
        }
        crate::blockcopy::cell(view, &self.daemon_visible(), column, row, clamp)
    }

    /// The checks box cell at screen `(column, row)`, as [`App::daemon_cell`]
    /// finds one in the log.
    fn checks_cell(&self, column: u16, row: u16, clamp: bool) -> Option<crate::daemonlog::LogPos> {
        let view = self.daemon_checks_view.get();
        if view.height == 0 {
            return None;
        }
        let checks = self.daemon_check_blocks();
        crate::blockcopy::cell(view, &self.checks_visible(&checks), column, row, clamp)
    }

    /// What a click on a chrome item does.
    fn click(&mut self, click: Click, effects: &mut Vec<Effect>) {
        match click {
            Click::Project(name) => self.select_project(&name, effects),
            // A chip, like the list's title, shows the lane's status.
            Click::Lane(lane) => {
                self.view = View::Project;
                self.select(Selected::lane(&lane), effects);
            }
            Click::StartLane(lane) => {
                self.view = View::Project;
                self.select(Selected::lane(&lane), effects);
            }
            Click::FirstProblem => {
                self.view = View::Project;
                if let Some(first) = self.problems().into_iter().next() {
                    self.select(first, effects);
                }
            }
            Click::Errors => self.open_errors(),
            Click::Key(code, modifiers) => self.key(KeyEvent::new(code, modifiers), effects),
            Click::MonitorRow(id) => {
                // A second click on the selected row is Enter: open or fold it.
                if self.monitor.selected.as_ref() == Some(&id) {
                    self.monitor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), effects);
                } else {
                    self.monitor.selected = Some(id);
                    self.clamp_monitor();
                }
            }
        }
    }

    /// The monitor: the wheel scrolls the table three rows and leaves the
    /// selection where it is; clicks on rows come through their hit areas.
    fn monitor_mouse(&mut self, mouse: MouseEvent, layout: &Areas, effects: &mut Vec<Effect>) {
        let _ = (layout, effects);
        let rows = crate::monitor::scrolling(&self.monitor_rows());
        let height = self.monitor_height();
        match mouse.kind {
            MouseEventKind::ScrollUp => self.monitor.scroll(-3, rows, height),
            MouseEventKind::ScrollDown => self.monitor.scroll(3, rows, height),
            _ => {}
        }
    }

    /// The list and the pane of the project view.
    fn project_mouse(&mut self, mouse: MouseEvent, layout: &Areas, effects: &mut Vec<Effect>) {
        let position: Position = (mouse.column, mouse.row).into();
        let layout = *layout;
        if layout.pane_inner.contains(position) {
            let modes = self.modes();
            let live = self.attached.as_ref().is_some_and(|a| {
                a.state == AttachState::Live
                    && matches!(a.mode, PaneMode::Live)
                    && a.screen.scroll_offset() == 0
            });
            if self.focus == Focus::Terminal && live {
                let column = mouse.column - layout.pane_inner.x;
                let row = mouse.row - layout.pane_inner.y;
                if let Some(bytes) = input::encode_mouse(&mouse, column, row, modes) {
                    effects.push(Effect::Input(bytes));
                    return;
                }
            }
            // A box unit whose log failed shows its details, no grid.
            if self
                .attached
                .as_ref()
                .is_some_and(|a| a.remote.is_some() && matches!(a.state, AttachState::Failed(_)))
            {
                self.pane_press = None;
                return;
            }
            // A box unit's log sits under its details, at the pane's bottom. A
            // press on the details does nothing; a drag past them stops at the
            // log's first row.
            let top = layout.pane_inner.y
                + self
                    .box_log_size()
                    .map_or(0, |(rows, _)| layout.pane_inner.height.saturating_sub(rows));
            if mouse.row < top && matches!(mouse.kind, MouseEventKind::Down(_)) {
                return;
            }
            let cell = (
                mouse.row.saturating_sub(top),
                mouse.column - layout.pane_inner.x,
            );
            match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll(WHEEL_LINES, effects),
                MouseEventKind::ScrollDown => self.scroll(-WHEEL_LINES, effects),
                MouseEventKind::Down(MouseButton::Left) if self.focus == Focus::List => {
                    self.pane_press = Some(cell);
                }
                // A drag selects text like copy mode; the release copies it.
                MouseEventKind::Drag(MouseButton::Left) if self.focus == Focus::List => {
                    if let (Some(anchor), Some(attached)) =
                        (self.pane_press, self.attached.as_mut())
                        && matches!(attached.mode, PaneMode::Live | PaneMode::Copy(_))
                    {
                        attached.mode = PaneMode::Copy(CopyState {
                            cursor: cell,
                            anchor: Some(anchor),
                        });
                    }
                }
                MouseEventKind::Up(MouseButton::Left) if self.focus == Focus::List => {
                    let dragged = self.attached.as_ref().is_some_and(|a| {
                        matches!(
                            a.mode,
                            PaneMode::Copy(CopyState {
                                anchor: Some(_),
                                ..
                            })
                        )
                    }) && self.pane_press.is_some_and(|press| press != cell);
                    let pressed = self.pane_press.take().is_some();
                    if dragged {
                        self.copy_key(
                            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
                            effects,
                        );
                    } else if pressed
                        // A box unit's pane holds its details, nothing to type into.
                        && !self.on_box()
                        && self.selected_unit().is_some_and(|u| is_active(&u.state))
                    {
                        if let Some(attached) = self.attached.as_mut() {
                            attached.mode = PaneMode::Live;
                        }
                        self.focus_terminal(effects);
                    }
                }
                MouseEventKind::Up(_) => self.pane_press = None,
                _ => {}
            }
            return;
        }
        if matches!(mouse.kind, MouseEventKind::Up(_)) {
            self.pane_press = None;
        }
        let Some(list) = layout.list.filter(|list| list.contains(position)) else {
            return;
        };
        match mouse.kind {
            // The wheel scrolls the list; the selection stays.
            MouseEventKind::ScrollUp => self.scroll_list(-WHEEL_LINES),
            MouseEventKind::ScrollDown => self.scroll_list(WHEEL_LINES),
            MouseEventKind::Down(MouseButton::Left) => {
                self.stop_typing();
                let index = self.list_offset + usize::from(mouse.row - list.y);
                let rows = self.rows();
                let Some(row) = rows.get(index).cloned() else {
                    return;
                };
                let now = web_time::Instant::now();
                let double = self.last_click.as_ref().is_some_and(|(at, id)| {
                    *id == row.id && now.duration_since(*at).as_millis() <= DOUBLE_CLICK_MS
                });
                self.last_click = Some((now, row.id.clone()));
                let selected = self.selected_id() == Some(&row.id);
                // Like Enter: a click on the arrow, or on a header already
                // selected, folds or unfolds it.
                let arrow = list.x + row_indent(row.depth);
                let on_arrow = mouse.column >= arrow && mouse.column < arrow + 2;
                self.select_row(row.id.clone(), effects);
                if row.folded.is_some() && (selected || on_arrow) {
                    self.toggle_fold(&row.id, effects);
                } else if double {
                    // A third click is a new first one, not another double.
                    self.last_click = None;
                    self.activate(effects);
                }
            }
            _ => {}
        }
    }

    // ---- misc -------------------------------------------------------------

    /// Ages the notice, polls metrics on the monitor and follows the daemon
    /// tab's facts and log and the boxes view's `host.list` while visible.
    fn tick(&mut self, effects: &mut Vec<Effect>) {
        if let Some(switch) = self.switch.as_mut().filter(|s| s.stopped) {
            switch.ticks = switch.ticks.saturating_sub(1);
            // One on its way gets its answer first.
            if switch.ticks == 0 && !switch.sent {
                self.give_up_switch();
            }
        }
        self.send_switch(effects);
        if self.notice_ticks > 0 {
            self.notice_ticks -= 1;
            if self.notice_ticks == 0 {
                self.notice = None;
                self.refusal = None;
            }
        }
        let online =
            self.connection == Connection::Online && self.daemon_state == DaemonState::Online;
        if self.view == View::Monitor && online {
            effects.push(Effect::FetchMetrics(self.metrics_query()));
        }
        self.boxes.age += 1;
        // Connected-for times count on between answers.
        self.boxes.clients.age += 1;
        // The retry and code countdowns count from when their state came.
        match self.dialog.as_mut() {
            Some(Dialog::Connect(dialog)) => dialog.link.age += 1,
            Some(Dialog::Pair(dialog)) => dialog.age += 1,
            _ => {}
        }
        // Sync counters and retry times move without an event.
        if self.view == View::Boxes && online {
            self.boxes.ticks += 1;
            if self.boxes.ticks >= DAEMON_REFRESH_TICKS {
                self.boxes.ticks = 0;
                self.fetch_boxes(effects);
            }
            self.boxes.clients.ticks += 1;
            if self.boxes.clients.ticks >= CLIENTS_REFRESH_TICKS {
                self.boxes.clients.ticks = 0;
                self.fetch_clients(effects);
            }
        }
        // Phase timings and the spinner on terminals that only redraw per tick.
        self.spin = self.spin.wrapping_add(1);
        for phases in self.phases.values_mut() {
            if !phases.running.is_empty() {
                phases.seconds += 1;
                if let Some(step) = phases
                    .steps
                    .iter_mut()
                    .rev()
                    .find(|step| step.state == "started")
                {
                    step.seconds += 1;
                }
            }
        }
        // The daemon button's `!` comes from doctor: refreshed now and then
        // in the background, since doctor asks Docker for its version.
        if self.view != View::Daemon && online {
            self.daemon.background = self.daemon.background.saturating_sub(1);
            if self.daemon.background == 0 {
                self.daemon.background = DOCTOR_BACKGROUND_TICKS;
                effects.push(Effect::FetchDaemon);
            }
        }
        // The log is a local file, readable even while the daemon is down,
        // and the unavailable screen shows it in every view.
        if self.view == View::Daemon || self.daemon_state != DaemonState::Online {
            effects.push(Effect::ReadDaemonLog {
                from: self.daemon.log_position,
            });
        }
        if self.view == View::Daemon {
            self.daemon.ticks += 1;
            if self.daemon.ticks >= DAEMON_REFRESH_TICKS {
                self.daemon.ticks = 0;
                if online {
                    effects.push(Effect::FetchDaemon);
                    effects.push(Effect::FetchMetrics(DAEMON_PAGE_METRICS));
                }
            }
        }
        self.daemon_moved(Cause::Tick, effects);
        // A dialog or typing held the setup prompt back; it may fit now.
        self.offer_setup();
    }

    /// The version notice for the header, from `daemon.status`: a daemon
    /// newer than this TUI first, then a release newer than this TUI, then a
    /// daemon older than it. `None` while versions match and nothing is out.
    pub fn release_notice(&self) -> Option<ReleaseNotice> {
        use devlanes_update::version::is_newer;
        let status = self.daemon.status.as_ref()?;
        let own = self.version;
        let daemon = status
            .get("version")
            .and_then(Value::as_str)
            .map(text::clean);
        if let Some(daemon) = daemon.as_deref()
            && is_newer(daemon, own)
        {
            return Some(ReleaseNotice::Reload {
                daemon: daemon.to_owned(),
            });
        }
        let update = status
            .get("update")
            .cloned()
            .and_then(|update| {
                serde_json::from_value::<devlanes_proto::release::UpdateInfo>(update).ok()
            })
            .filter(|info| is_newer(&info.latest, own));
        if let Some(info) = update {
            return Some(ReleaseNotice::Update {
                latest: text::clean(&info.latest),
                state: info.state,
                breaking: info.bump == "minor",
            });
        }
        daemon
            .filter(|daemon| is_newer(own, daemon))
            .map(|_| ReleaseNotice::Ready {
                version: own.to_owned(),
            })
    }

    /// `U` while the header shows a version notice: a newer daemon reloads
    /// the TUI at once; an update asks first with what changes and what
    /// restarts, since the daemon stops every lane and starts them again.
    fn update_prompt(&mut self, effects: &mut Vec<Effect>) {
        let Some(notice) = self.release_notice() else {
            return;
        };
        let (prompt, action, version) = match &notice {
            ReleaseNotice::Reload { .. } => {
                self.reload(None, effects);
                return;
            }
            ReleaseNotice::Update { latest, state, .. } if state == "ready" => (
                format!("Restart into devlanes {latest}?"),
                "restart",
                latest.clone(),
            ),
            ReleaseNotice::Update { latest, .. } => (
                format!("Update devlanes to {latest}?"),
                "update",
                latest.clone(),
            ),
            ReleaseNotice::Ready { version } => (
                format!("Restart the daemon into devlanes {version}?"),
                "restart",
                version.clone(),
            ),
        };
        let update = self.daemon.status.as_ref().and_then(|s| s.get("update"));
        let mut detail = Vec::new();
        if let ReleaseNotice::Update { state, .. } = &notice
            && state == "failed"
        {
            let error = update
                .and_then(|u| u.get("error"))
                .and_then(Value::as_str)
                .map_or_else(|| "it did not finish".to_owned(), text::clean);
            detail.push(format!("The last try failed: {error}"));
        }
        let notes: Vec<devlanes_proto::release::UpdateNote> = update
            .and_then(|u| u.get("notes"))
            .cloned()
            .and_then(|notes| serde_json::from_value(notes).ok())
            .unwrap_or_default();
        // What may break comes first; each group keeps the daemon's order.
        let (minor, patch): (Vec<_>, Vec<_>) = notes
            .into_iter()
            .filter(|note| devlanes_update::version::is_newer(&note.version, self.version))
            .filter(|note| !devlanes_update::version::is_newer(&note.version, &version))
            .partition(|note| note.level == "minor");
        detail.extend(
            minor
                .iter()
                .chain(&patch)
                .map(|note| format!("  {}", text::clean(&note.line))),
        );
        // An empty sentence is a blank line between the notes and the rest.
        if !minor.is_empty() || !patch.is_empty() {
            detail.push(String::new());
        }
        let running = self.lanes.iter().filter(|l| tree::lane_is_live(l)).count();
        detail.push(match running {
            0 => "The daemon restarts; no lanes run now.".to_owned(),
            1 => "The daemon restarts and starts the 1 running lane again.".to_owned(),
            n => format!("The daemon restarts and starts the {n} running lanes again."),
        });
        detail.push("This TUI closes and opens again on the same lane.".into());
        self.dialog = Some(Dialog::Confirm {
            title: "update",
            prompt,
            detail,
            action,
            strict: true,
            effect: Box::new(Effect::Exit(crate::ExitReason::Update)),
        });
    }

    /// Closes the TUI for the binary to act on `reason`.
    fn close_for(&mut self, reason: crate::ExitReason, effects: &mut Vec<Effect>) {
        self.exit = Some(reason);
        effects.push(Effect::Exit(reason));
    }

    /// Reloads into the TUI installed now, once [`Msg::ReloadChecked`] says
    /// it is newer than this one; closing for an older or the same version
    /// would only open this TUI again. `lost`: the daemon on a newer
    /// protocol that ended the connection. A loss while a check runs (one
    /// `U` started) is kept, so the TUI reconnects if it stays.
    fn reload(&mut self, lost: Option<devlanes_proto::Hello>, effects: &mut Vec<Effect>) {
        match &mut self.reload_pending {
            Some(pending) => {
                if lost.is_some() {
                    *pending = lost;
                }
            }
            None => {
                self.reload_pending = Some(lost);
                effects.push(Effect::CheckReload);
            }
        }
    }

    /// The answer to [`Self::reload`]: closes for [`crate::ExitReason::Reload`]
    /// when the installed devlanes is newer than this TUI, else stays with a
    /// notice, reconnecting when the daemon ended the connection.
    fn reload_checked(&mut self, installed: Option<String>, effects: &mut Vec<Effect>) {
        let lost = self.reload_pending.take().flatten();
        if installed
            .as_deref()
            .is_some_and(|version| devlanes_update::version::is_newer(version, self.version))
        {
            self.close_for(crate::ExitReason::Reload, effects);
            return;
        }
        self.reload_refused = true;
        // The loss goes to the error list; the notice says why the TUI stays.
        if let Some(peer) = lost {
            self.lost_connection(Some(&ApiError::Incompatible { peer }), effects);
        }
        self.set_notice(match installed {
            Some(version) => format!(
                "the installed devlanes is {}, not newer than this TUI; update it to reload",
                text::clean(&version)
            ),
            None => "the installed devlanes does not answer; reinstall it to reload".into(),
        });
    }

    /// Offers `devlanes setup` once per session, when the daemon or this
    /// side found a step missing that a lane of the project on screen needs:
    /// the CA for an `https://` address, the hosts helper or resolver for a
    /// hostname. Only after both answered and the welcome is gone, never
    /// over another dialog, the unavailable screen or typing, and not within
    /// a day of the same steps being turned down here or named after a
    /// `devlanes start` (both record `setup:<steps>` in the notice log).
    fn offer_setup(&mut self) {
        let welcomed = self.release.1.iter().any(|key| key == crate::welcome::KEY);
        let Some(local) = self.setup_missing.as_ref() else {
            return;
        };
        let Some(status) = self.daemon.status.as_ref() else {
            return;
        };
        if self.setup_offered
            || !welcomed
            || !self.loaded
            || self.dialog.is_some()
            || self.unavailable()
            || self.focus != Focus::List
            || self.filter.as_ref().is_some_and(|f| f.editing)
        {
            return;
        }
        let missing = local.with_daemon(
            status
                .pointer("/setup/missing")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        );
        let urls = self.project_urls();
        let (missing, _) =
            devlanes_client::setup::needed(&missing, urls.iter().map(String::as_str));
        if missing.is_empty() {
            return;
        }
        let key = format!("setup:{}", missing.join(","));
        if self.release.1.contains(&key) {
            return;
        }
        self.setup_offered = true;
        self.setup_key = Some(key);
        let mut detail: Vec<String> = missing
            .iter()
            .map(|step| {
                match step.as_str() {
                    "ca" => "HTTPS: the devlanes CA is not trusted, so browsers warn on https:// addresses.",
                    "hosts" => "Hostnames: a lane needs the /etc/hosts helper, which is not installed.",
                    "resolver" => "Hostnames: hostnames.tld does not reach the devlanes DNS server.",
                    other => return format!("{}: not set up.", text::clean(other)),
                }
                .to_owned()
            })
            .collect();
        detail.push(
            "devlanes setup runs in this terminal, then the TUI opens again on the same lane."
                .into(),
        );
        detail.push("It may ask for your password once.".into());
        self.dialog = Some(Dialog::Confirm {
            title: "setup",
            prompt: "Set up HTTPS and hostnames?".into(),
            detail,
            action: "set up",
            strict: false,
            effect: Box::new(Effect::Exit(crate::ExitReason::Setup)),
        });
    }

    /// A turned-down setup prompt (the confirm whose `effect` closes for
    /// setup) waits a day: its key is recorded as shown.
    fn setup_declined(&mut self, effect: &Effect, effects: &mut Vec<Effect>) {
        if matches!(effect, Effect::Exit(crate::ExitReason::Setup))
            && let Some(key) = self.setup_key.take()
        {
            self.release.1.push(key.clone());
            effects.push(Effect::NoticeShown(key));
        }
    }

    /// The addresses the lanes of the project on screen serve on this
    /// machine, its units' and containers'.
    fn project_urls(&self) -> Vec<String> {
        self.project_lanes()
            .into_iter()
            .filter(|lane| self.box_lane(&lane.reference).is_none())
            .flat_map(|lane| {
                lane.units
                    .iter()
                    .flat_map(|unit| &unit.urls)
                    .chain(lane.containers.iter().flat_map(|container| &container.urls))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// q, Ctrl+C or the menu's quit: closes at once unless lanes of the
    /// project on screen run, then does what `tui.on_quit` says (asks by
    /// default). Pressed again while stopping, it closes without waiting.
    pub fn quit(&mut self, effects: &mut Vec<Effect>) {
        // A box's lanes are the box's to stop.
        let running: Vec<String> = self
            .project_lanes()
            .into_iter()
            .filter(|lane| tree::lane_is_live(lane) && self.box_lane(&lane.reference).is_none())
            .map(|lane| lane.reference.clone())
            .collect();
        if self.quitting || running.is_empty() {
            effects.push(Effect::Quit);
            return;
        }
        match self.on_quit {
            OnQuit::Keep => effects.push(Effect::Quit),
            OnQuit::Stop => self.quit_with(running, None, effects),
            OnQuit::Ask => {
                self.dialog = Some(Dialog::Quit(QuitDialog {
                    lanes: running,
                    index: 0,
                    remember: false,
                }));
            }
        }
    }

    /// Saves the remembered choice and stops `stop`, then quits.
    fn quit_with(
        &mut self,
        stop: Vec<String>,
        remember: Option<OnQuit>,
        effects: &mut Vec<Effect>,
    ) {
        if stop.is_empty() && remember.is_none() {
            effects.push(Effect::Quit);
            return;
        }
        self.quitting = true;
        if !stop.is_empty() {
            self.set_notice(format!("stopping {}… q closes now", stop.join(", ")));
        }
        effects.push(Effect::QuitWith { stop, remember });
    }

    /// Keys of the quit dialog: up and down pick, space ticks "remember",
    /// enter acts, esc or n stays, q closes keeping the lanes, Ctrl+C closes.
    fn quit_dialog_key(&mut self, key: KeyEvent, effects: &mut Vec<Effect>) {
        let Some(Dialog::Quit(dialog)) = &mut self.dialog else {
            return;
        };
        let last = QUIT_CHOICES.len() - 1;
        let choice = match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.dialog = None;
                effects.push(Effect::Quit);
                return;
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                dialog.index = (dialog.index + 1).min(last);
                return;
            }
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                dialog.index = dialog.index.saturating_sub(1);
                return;
            }
            KeyCode::Char(' ' | 'r') => {
                dialog.remember = !dialog.remember;
                return;
            }
            KeyCode::Esc | KeyCode::Char('n') => last,
            KeyCode::Char('q') => 0,
            KeyCode::Enter => dialog.index,
            _ => return,
        };
        self.choose_quit(choice, effects);
    }

    /// Acts on quit dialog choice `index` (see [`QUIT_CHOICES`]).
    pub fn choose_quit(&mut self, index: usize, effects: &mut Vec<Effect>) {
        let Some(Dialog::Quit(dialog)) = self.dialog.take() else {
            return;
        };
        let choice = match index {
            0 => OnQuit::Keep,
            1 => OnQuit::Stop,
            _ => return,
        };
        let remember = dialog.remember.then_some(choice);
        if let Some(choice) = remember {
            self.on_quit = choice;
        }
        let stop = if choice == OnQuit::Stop {
            dialog.lanes
        } else {
            Vec::new()
        };
        self.quit_with(stop, remember, effects);
    }

    /// Shows a short status message in the header; errors go through [`App::report`].
    pub fn set_notice(&mut self, notice: String) {
        self.notice = Some(Notice {
            text: text::clean(&notice),
            error: false,
        });
        self.notice_ticks = NOTICE_TICKS;
        self.refusal = None;
    }

    /// Rows of the monitor table: from metrics when the daemon sent them,
    /// else the running units of lane status.
    pub fn monitor_rows(&self) -> Vec<MonitorRow> {
        crate::monitor::rows(self.metrics.as_ref(), &self.lanes, &self.monitor)
    }

    /// Puts the monitor's selection back on its row after the rows changed.
    fn clamp_monitor(&mut self) {
        let rows = self.monitor_rows();
        self.monitor.settle(&rows);
    }

    /// The listed state of the attached unit.
    pub fn attached_unit(&self) -> Option<&UnitSummary> {
        // A container may share its name with a unit; its stream is not that unit's.
        let attached = self.attached.as_ref().filter(|a| !a.container)?;
        self.lanes
            .iter()
            .find(|lane| lane.reference == attached.lane)?
            .units
            .iter()
            .find(|unit| unit.name == attached.unit)
    }
}

/// The project index for Shift+1-9: the digit with SHIFT (kitty keyboard
/// protocol), or the US layout's shifted symbol.
fn project_digit(c: char, modifiers: KeyModifiers) -> Option<usize> {
    if c.is_ascii_digit() && c != '0' && modifiers.contains(KeyModifiers::SHIFT) {
        return Some(usize::from(c as u8 - b'1'));
    }
    "!@#$%^&*(".find(c)
}

/// `rows` with a blank row between sections, as the mockups draw them.
fn with_gaps(rows: Vec<Row>) -> Vec<Row> {
    let mut out = Vec::with_capacity(rows.len() + 3);
    let mut gaps = 0u8;
    for row in rows {
        if matches!(row.id, RowId::Section(_)) && !out.is_empty() {
            out.push(Row {
                id: RowId::Gap(gaps),
                depth: 0,
                folded: None,
                members: Vec::new(),
            });
            gaps += 1;
        }
        out.push(row);
    }
    out
}

/// `acme@2` + `api` gives `acme@2:api`, the unit reference the daemon resolves.
pub fn unit_ref(lane: &str, unit: &str) -> String {
    format!("{lane}:{unit}")
}

/// A service that failed during a start: its reason (or exit code) and the
/// last lines of its log, for the details pane.
fn failure_words(failure: &devlanes_proto::UnitFailureData) -> Worded {
    let mut worded = match (&failure.reason, failure.exit_code) {
        (Some(reason), _) => words::rpc(reason),
        (None, Some(code)) => Worded::local(&format!("exited with code {code}")),
        (None, None) => Worded::local("never became ready"),
    };
    worded
        .detail
        .extend(failure.log_tail.iter().map(|line| text::clean(line)));
    worded
        .hint
        .get_or_insert_with(|| format!("devlanes logs {}", unit_ref(&failure.lane, &failure.unit)));
    worded
}

/// States with a live process behind them, or one about to start. Orphans
/// count: their process runs, so their lane is expanded and restart covers them.
pub fn is_active(state: &str) -> bool {
    matches!(
        state,
        "queued" | "starting" | "ready" | "running" | "stopping" | ORPHANED
    )
}

/// A process a previous daemon left running: no output stream to attach to.
pub fn is_orphaned(unit: &UnitSummary) -> bool {
    unit.state == ORPHANED
}

/// Display order: devlanes.yaml's (`order`), with ad-hoc exec units after
/// the declared ones. The sort is stable, so units without an `order` (an
/// older daemon, exec units) keep the daemon's order at the end of their kind.
pub fn sort_units(units: &mut [UnitSummary]) {
    units.sort_by_key(|unit| (unit.kind == "exec", unit.order.unwrap_or(u32::MAX)));
}

/// The notice for a finished action: `restarted acme@0:api`, `acme@0:api
/// already running` when a start started nothing because it all ran, or
/// `acme@0 has nothing to reload`.
fn done_notice(label: &str, value: &Value) -> String {
    let list = |key: &str| value.get(key).and_then(Value::as_array).map(Vec::len);
    let (verb, rest) = label.split_once(' ').unwrap_or((label, ""));
    if verb == "start" && list("started") == Some(0) && list("already_running").unwrap_or(0) > 0 {
        let what = rest.split(" with ").next().unwrap_or(rest);
        return format!("{what} already running");
    }
    let nothing = value
        .get("warnings")
        .and_then(Value::as_array)
        .is_some_and(|warnings| warnings.iter().any(|w| w["code"] == "nothing_to_reload"));
    if verb == "reload" && nothing {
        return format!("{rest} has nothing to reload");
    }
    let done = match verb {
        "start" => "started",
        "stop" => "stopped",
        "restart" => "restarted",
        "reload" => "reloaded",
        other => return format!("{other} {rest}: done"),
    };
    format!("{done} {rest}")
}

/// How long a question must be on screen, and how long the key before an
/// answer must come before it, where pastes arrive as key presses. A paste
/// read in pieces (conhost still parsing it, ConPTY writing it in parts, a
/// slow frame) starts each piece with a key that reads as typed; a third of
/// a second is far longer than any of those gaps and short enough that a
/// person who reads the question does not notice it.
pub const QUESTION_SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

/// Whether a question first drawn at `drawn_at` (`None` while it has not
/// been) takes an answer at `now`, when the key before that answer came at
/// `previous_key`.
pub fn question_settled(
    drawn_at: Option<web_time::Instant>,
    previous_key: Option<web_time::Instant>,
    now: web_time::Instant,
) -> bool {
    let long_enough =
        |since: web_time::Instant| now.saturating_duration_since(since) >= QUESTION_SETTLE;
    drawn_at.is_some_and(long_enough) && previous_key.is_none_or(long_enough)
}

/// The question on screen, for the paste guards.
#[derive(Debug)]
struct Question {
    /// The key count when it opened: the key that opened it.
    by: u64,
    /// What it asks, which tells it from a question that replaced it.
    prompt: String,
}

/// What the paste guards remember where pastes arrive as key presses.
#[derive(Debug, Default)]
pub struct PasteGuard {
    /// Pastes arrive as key presses here (Windows), so the guards are on.
    pub on: bool,
    /// Keys taken so far, typed or pasted.
    keys: u64,
    last_key_at: Option<web_time::Instant>,
    /// When the key before the one being handled came.
    previous_key_at: Option<web_time::Instant>,
    /// The open question.
    question: Option<Question>,
    /// When the open question was first drawn, which the wait counts from.
    pub drawn_at: std::cell::Cell<Option<web_time::Instant>>,
    /// The paste whose keys are being dropped was told about.
    told: bool,
}

impl PasteGuard {
    /// Counts a key that arrived at `now`; a typed one starts a new paste.
    fn key(&mut self, now: web_time::Instant, typed: bool) {
        self.keys += 1;
        self.previous_key_at = self.last_key_at;
        self.last_key_at = Some(now);
        if typed {
            self.told = false;
        }
    }
}

/// [`connected_notice`] where the sponsor notice's "Connected to NAME" does
/// not say it all: the box kept its name from an earlier pairing.
fn kept_notice(dialog: &crate::connect::ConnectDialog) -> Option<String> {
    dialog
        .paired
        .as_ref()
        .filter(|paired| paired.kept)
        .map(|_| connected_notice(dialog))
}

/// The notice once the connect modal's box connected: `connected to acme`,
/// or after pairing the name the box is kept under, since the box chose it
/// and it may differ from what was typed.
fn connected_notice(dialog: &crate::connect::ConnectDialog) -> String {
    let name = text::clean(&dialog.host);
    match &dialog.paired {
        Some(paired) if paired.name_ignored => format!(
            "connected to {name}, its name from an earlier pairing. The name you typed was ignored."
        ),
        Some(paired) if paired.kept => {
            format!("connected to {name}, its name from an earlier pairing")
        }
        Some(_) => format!("paired and connected to {name}"),
        None => format!("connected to {name}"),
    }
}

/// The notice once `disconnect` for `host` answered: a throwaway box was
/// forgotten, and its synced folders were deleted or kept, with why.
fn disconnected_notice(host: &str, answer: &Value) -> String {
    let names = |key: &str| {
        answer
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|name| name.as_str() == Some(host)))
    };
    if !names("forgotten") {
        return format!("disconnected {host}");
    }
    let kept = answer
        .get("kept_synced")
        .and_then(Value::as_array)
        .and_then(|list| {
            list.iter()
                .find(|kept| kept.get("host").and_then(Value::as_str) == Some(host))
        })
        .map(|kept| {
            kept.get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
        });
    forgotten_notice(host, names("removed_synced"), kept)
}

/// The notice once box `host` is forgotten: its synced folders were
/// deleted (`removed`), kept for `kept`'s reason, or there were none.
fn forgotten_notice(host: &str, removed: bool, kept: Option<&str>) -> String {
    if removed {
        return format!("forgot {host} and deleted the folders synced from it");
    }
    match kept {
        Some("name_held") => {
            format!("forgot {host}. Its synced folders stay: another box has that name.")
        }
        // The Daemon view, on `D`, shows the daemon log with the reason.
        Some("removal_failed") => format!(
            "forgot {host}. Its synced folders could not be deleted. Press D to read why in the \
             daemon log."
        ),
        // A reason this devlanes does not know yet still says the folders stay.
        Some(_) => format!("forgot {host}. Its synced folders stay."),
        None => format!("forgot {host}"),
    }
}

/// Plain verb for notices.
fn method_verb(method: Method) -> &'static str {
    match method {
        Method::Start => "start",
        Method::Stop => "stop",
        Method::Restart => "restart",
        Method::Reload => "reload",
        _ => "request",
    }
}

/// The lane reference of a target.
pub fn target_lane(target: &Target) -> &str {
    match target {
        Target::Lane(lane) | Target::Unit { lane, .. } => lane,
    }
}

/// `follow logs of acme@1:web on hetzner`: what failed on the box log
/// `attached` shows, for the errors list.
fn box_log_what(verb: &str, remote: &BoxLog, unit: &str) -> String {
    format!(
        "{verb} logs of {} on {}",
        unit_ref(&remote.lane, unit),
        remote.host
    )
}

/// Box log failures the pane says without the errors list: a box too old to
/// send logs, whose pane shows the daemon's words, a box that is away, which
/// its banner names, and a box with no stream left, which is asked again on
/// each `host.list` and would fill the list.
fn quiet_box_error(error: &ApiError) -> bool {
    matches!(error, ApiError::Rpc(rpc) if matches!(
        rpc.code.as_str(),
        "box_logs_unsupported" | "box_not_connected" | "box_log_streams_full"
    ))
}

/// The read of the log page before the oldest line `attached`'s pane keeps,
/// when the pane shows near the top of what it keeps.
fn older_page(attached: &mut Attached) -> Option<Effect> {
    if attached.container {
        // A container's older lines stay with Docker; devlanes stores none.
        return None;
    }
    let cursor = attached.screen.wants_older()?;
    if let Some(remote) = &attached.remote {
        return Some(Effect::FetchBoxLogs {
            generation: attached.generation,
            params: LogsParams {
                host: remote.host.clone(),
                lane: remote.lane.clone(),
                unit: attached.unit.clone(),
                tail: Some(LOG_PAGE),
                cursor: Some(cursor),
                styled: true,
                ..LogsParams::default()
            },
        });
    }
    Some(Effect::FetchLogs {
        generation: attached.generation,
        lane: attached.lane.clone(),
        query: log_query(&attached.lane, &attached.unit, Some(cursor)),
    })
}

/// Newest lines of one unit, older than `cursor` when given, with their colors.
fn log_query(lane: &str, unit: &str, cursor: Option<String>) -> LogQuery {
    LogQuery {
        units: vec![unit_ref(lane, unit)],
        tail: Some(LOG_PAGE),
        cursor,
        styled: true,
        ..LogQuery::default()
    }
}

/// The commands that stop the own containers a `local_lane_running`
/// refusal names in `compose_project` and `containers`, for either `holds`.
fn refusal_containers(error: &RpcError) -> Vec<String> {
    let data = &error.data;
    let containers: Vec<String> = data
        .get("containers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    crate::boxes::containers_commands(
        data.get("compose_project").and_then(Value::as_str),
        &containers,
    )
}

/// A `remote.warning`'s `message` as a header notice: without the
/// `fork-b: ` the CLI prints it with, since the message names the box, and
/// without the final period, as the TUI's notices go.
fn warning_message(data: &Value) -> Option<String> {
    let message = data.get("message").and_then(Value::as_str)?;
    let message = data
        .get("host")
        .and_then(Value::as_str)
        .and_then(|host| message.strip_prefix(&format!("{host}: ")))
        .unwrap_or(message);
    Some(message.trim_end_matches('.').to_owned())
}

/// `fork-b's shop@0`, or `this machine's shop@0` without a box: how every
/// message names a lane that may run in more than one place.
fn lane_of(host: Option<&str>, lane: &str) -> String {
    format!("{}'s {lane}", host.unwrap_or("this machine"))
}

/// Whether `lane` serves hostname `host`: a unit URL names it, or it falls
/// under the lane's domain.
fn serves_host(lane: &LaneSummary, host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let under = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    lane.units.iter().flat_map(|u| &u.urls).any(|url| {
        url.strip_prefix("https://")
            .and_then(|rest| rest.split([':', '/']).next())
            .is_some_and(|named| named.eq_ignore_ascii_case(&host))
    }) || lane.domain.as_deref().is_some_and(under)
}

/// Projects by name, lanes by index, unassigned lanes last; units sorted
/// inside each lane.
fn sort_lanes(lanes: &mut [LaneSummary]) {
    for lane in lanes.iter_mut() {
        sort_units(&mut lane.units);
    }
    lanes.sort_by(|a, b| {
        (
            a.project.as_str(),
            a.index.is_none(),
            a.index,
            a.reference.as_str(),
        )
            .cmp(&(
                b.project.as_str(),
                b.index.is_none(),
                b.index,
                b.reference.as_str(),
            ))
    });
}

/// True for units started by an agent; the list shows a badge for them.
pub fn started_by_agent(unit: &UnitSummary) -> bool {
    unit.actor.kind == ActorKind::Agent
}

/// The profiles of the lane's last start. Older daemons send only `profile`.
pub fn lane_profiles(lane: &LaneSummary) -> Vec<String> {
    if lane.profiles.is_empty() {
        lane.profile.iter().cloned().collect()
    } else {
        lane.profiles.clone()
    }
}
