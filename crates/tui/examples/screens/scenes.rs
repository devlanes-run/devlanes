//! Every TUI page and interaction state, drawn against a fake daemon, and the
//! committed text of each: the screen, then the colors and attributes of its
//! cells. Shared by the `screens` example and the `screens_are_current` test,
//! which include this file with `#[path]`.

use std::{
    collections::{BTreeMap, VecDeque},
    error::Error,
    fmt::Write as _,
    fs,
    path::Path,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use devlanes_proto::{AttachResult, Event, Page, RpcError, events, remote::LogsParams};
use devlanes_tui::{
    ApiError,
    app::{App, Dialog, Effect, MonitorId, Msg, RowId, Section, Selected, Target},
    logfile::{LogChunk, LogPosition},
    settings,
    start::StartFrame,
    theme::{Glyphs, Theme, Tier},
    ui,
};
use devlanes_update::InstallMethod;
use ratatui::{
    Terminal,
    backend::TestBackend,
    buffer::{Buffer, Cell},
    style::{Color, Modifier},
};
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use super::data;

/// Where the committed screens live, from the crate root.
pub const DIR: &str = "screens";

/// Terminal sizes every state is drawn at.
const SIZES: [(u16, u16); 3] = [(200, 60), (120, 40), (80, 24)];
/// Messages one step may cause before the fake daemon stops answering.
const STEP_BUDGET: usize = 2_000;

/// The TUI with a fake daemon that answers every effect at once.
struct Fake {
    app: App,
    queue: VecDeque<Msg>,
    /// What `status` answers; a scene may swap it, as [`idle`] does.
    lanes: fn() -> Vec<devlanes_proto::LaneSummary>,
    /// What `host.list` answers: no boxes until a scene connects them.
    boxes: serde_json::Value,
    /// What `remote.clients` answers: nobody until a scene pairs some.
    clients: serde_json::Value,
    /// What `remote.pair` with `p2p_code` answers: a pairing code unless a
    /// scene says otherwise.
    pairing: Result<serde_json::Value, RpcError>,
    /// What `remote.pair` without params answers: a short pairing code
    /// unless a scene says otherwise.
    short_pairing: Result<serde_json::Value, RpcError>,
    /// What an attached `connect` to a box sends: the link connecting
    /// unless a scene has it ask something or fail.
    connect: fn(u64, &str) -> Vec<Msg>,
    /// The `paired` of a `connect` with a pairing code: studio, paired
    /// before, keeping its name, unless a scene says otherwise.
    paired: serde_json::Value,
    /// What a `remote.logs` follow sends: `live`, then the box unit's
    /// lines, unless a scene has it wait or fail.
    box_logs: fn(u64, &LogsParams) -> Vec<Msg>,
}

/// A `remote.logs.state` of the follow `generation`.
fn box_state(generation: u64, state: &str) -> Msg {
    Msg::BoxLogsState {
        generation,
        state: state.into(),
    }
}

/// A box unit's log as a follow sends it: `live`, then its lines.
fn box_logs_live(generation: u64, params: &LogsParams) -> Vec<Msg> {
    let mut msgs = vec![
        box_state(generation, "loading"),
        box_state(generation, "live"),
    ];
    msgs.extend(
        data::box_log(&params.unit)
            .into_iter()
            .map(|line| Msg::BoxLogLine { generation, line }),
    );
    msgs
}

/// A `remote.state` or `remote.prompt` event of the `connect` `generation`.
fn connect_event(generation: u64, name: &str, data: serde_json::Value) -> Msg {
    Msg::ConnectEvent {
        generation,
        event: Event {
            seq: 0,
            event: name.into(),
            data,
        },
    }
}

/// The link to `host` connecting, as `connect` reports it first.
fn connecting(generation: u64, host: &str) -> Vec<Msg> {
    vec![connect_event(
        generation,
        devlanes_proto::remote::STATE_EVENT,
        json!({"host": host, "state": "connecting", "attempt": 1}),
    )]
}

impl Fake {
    /// A TUI of `width` x `height` that subscribed and loaded the lanes.
    fn new(width: u16, height: u16) -> Self {
        let mut app = App::new(width, height);
        app.version = data::VERSION;
        // Step times count from here, so they draw the same on every run.
        app.clock = Some(std::time::Instant::now());
        // Opened from the monorepo's main worktree, whose lane the daemon answers.
        app.update(Msg::Home(devlanes_tui::api::Home {
            lanes: Vec::new(),
            here: Some("acme@0".into()),
        }));
        let mut fake = Self {
            app,
            queue: VecDeque::new(),
            lanes: data::lanes,
            boxes: json!({"items": []}),
            clients: data::no_clients(),
            pairing: Ok(data::pair_code()),
            short_pairing: Ok(data::short_code()),
            connect: connecting,
            paired: json!({"name": "studio", "kept": true, "name_ignored": true}),
            box_logs: box_logs_live,
        };
        for effect in fake.app.start() {
            fake.answer(effect);
        }
        fake.drain();
        fake
    }

    /// Applies `msg` and everything the fake daemon answers to its effects.
    fn send(&mut self, msg: Msg) {
        self.queue.push_back(msg);
        self.drain();
    }

    /// Moves the app's pinned clock on by `ms`, for step times.
    fn later(&mut self, ms: u64) {
        self.app.clock = self
            .app
            .clock
            .map(|now| now + std::time::Duration::from_millis(ms));
    }

    /// Presses `code`.
    fn key(&mut self, code: KeyCode) {
        self.send(Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    /// Presses Shift and `c`.
    fn shifted(&mut self, c: char) {
        self.send(Msg::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::SHIFT,
        )));
    }

    /// Selects `row` of lane `lane`, unfolding what hides it.
    fn select(&mut self, lane: &str, row: RowId) {
        let mut effects = Vec::new();
        self.app.select(
            Selected {
                lane: lane.into(),
                row,
            },
            &mut effects,
        );
        for effect in effects {
            self.answer(effect);
        }
        self.drain();
    }

    /// Selects the unit `name` of lane `lane`.
    fn unit(&mut self, lane: &str, name: &str) {
        self.select(lane, RowId::Unit(name.into()));
    }

    /// Selects the whole-lane row of `lane`.
    fn lane(&mut self, lane: &str) {
        self.select(lane, RowId::WholeLane);
    }

    /// Has the fake daemon advertise `remote.logs`, so box units show their
    /// log, as one subscription after a reconnect would.
    fn remote_logs(&mut self) {
        self.send(Msg::Subscribed(Ok(vec![
            devlanes_proto::features::REMOTE_LOGS.into(),
        ])));
    }

    /// Connects the fake's boxes: `host.list` lists them from now on, and a
    /// `remote.mirror.changed` makes the TUI ask.
    fn connect_boxes(&mut self) {
        self.show_boxes(data::boxes());
    }

    /// Makes `host.list` answer `boxes` and announces it.
    fn show_boxes(&mut self, boxes: serde_json::Value) {
        self.boxes = boxes;
        self.send(Msg::Event(Event {
            seq: 1,
            event: devlanes_proto::remote::MIRROR_EVENT.into(),
            data: json!({"host": "hetzner"}),
        }));
    }

    /// `n` in the boxes view, then over SSH at "Reach", with the name
    /// row taking keys: the new form opens on the pairing code row.
    fn new_ssh_box(&mut self) {
        self.key(KeyCode::Char('n'));
        self.send(Msg::Key(KeyEvent::new(
            KeyCode::BackTab,
            KeyModifiers::SHIFT,
        )));
        self.key(KeyCode::Char(' '));
        self.key(KeyCode::Tab);
    }

    /// Types `text` one key at a time.
    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            self.key(KeyCode::Char(c));
        }
    }

    /// Runs queued messages until none are left.
    fn drain(&mut self) {
        for _ in 0..STEP_BUDGET {
            let Some(msg) = self.queue.pop_front() else {
                return;
            };
            for effect in self.app.update(msg) {
                self.answer(effect);
            }
        }
    }

    /// What the fake daemon sends back for one effect.
    fn answer(&mut self, effect: Effect) {
        let unit_name = |reference: &str| {
            reference
                .rsplit_once(':')
                .map_or(reference, |(_, unit)| unit)
                .to_owned()
        };
        let reply = match effect {
            // It sends no `start.ended`, so it advertises no feature.
            Effect::Subscribe => vec![Msg::Subscribed(Ok(Vec::new()))],
            Effect::Refresh => vec![Msg::Status(Ok((self.lanes)()))],
            Effect::Attach {
                generation,
                lane,
                unit,
                columns,
                rows,
                ..
            } => vec![
                Msg::AttachOpened {
                    generation,
                    result: Ok(AttachResult {
                        stream_id: 1,
                        unit: unit.clone(),
                        lane,
                    }),
                },
                Msg::AttachView {
                    generation,
                    view: Box::new(screen_view(&unit_name(&unit), columns, rows)),
                },
            ],
            // The daemon redraws a unit's stream at its viewer's new size.
            Effect::ResizePty { columns, rows } => match &self.app.attached {
                Some(attached) if !attached.container => vec![Msg::AttachView {
                    generation: attached.generation,
                    view: Box::new(screen_view(&attached.unit, columns, rows)),
                }],
                _ => Vec::new(),
            },
            Effect::FollowContainer {
                generation,
                container,
                ..
            } => vec![
                Msg::ContainerLogsOpened {
                    generation,
                    result: Ok(()),
                },
                Msg::AttachOutput {
                    generation,
                    bytes: data::container_logs(&container),
                },
            ],
            Effect::FollowBoxLogs { generation, params } => (self.box_logs)(generation, &params),
            // The box keeps nothing older than the lines it sent.
            Effect::FetchBoxLogs { generation, .. } => vec![Msg::Logs {
                generation,
                result: Ok(Page::complete(Vec::new())),
            }],
            Effect::FetchLogs {
                generation, query, ..
            } => {
                let unit = query
                    .units
                    .first()
                    .map(|u| unit_name(u))
                    .unwrap_or_default();
                vec![Msg::Logs {
                    generation,
                    result: Ok(Page::complete(data::log_page(&unit))),
                }]
            }
            Effect::FetchMetrics(_) => vec![Msg::Metrics(Ok(data::metrics()))],
            Effect::FetchDaemon => vec![Msg::DaemonInfo {
                status: Ok(data::daemon_status()),
                doctor: Ok(data::doctor()),
            }],
            Effect::ReadDaemonLog { .. } => vec![Msg::DaemonLog(Ok(LogChunk {
                lines: data::daemon_log(),
                position: LogPosition {
                    offset: 4_096,
                    file: (1, 1),
                },
                reset: true,
            }))],
            Effect::FetchProfiles { lane } => vec![Msg::Profiles {
                result: Ok(data::profiles(&lane)),
                lane,
            }],
            Effect::FetchTasks { lane } => vec![Msg::Tasks {
                result: Ok(data::tasks(&lane)),
                lane,
            }],
            Effect::FetchBoxes => vec![Msg::Boxes(Ok(self.boxes.clone()))],
            Effect::FetchClients => vec![Msg::Clients(Ok(self.clients.clone()))],
            Effect::Pair { generation } => vec![Msg::Paired {
                generation,
                result: self.pairing.clone().map_err(ApiError::Rpc),
            }],
            Effect::Connect { generation, host } => (self.connect)(generation, &host),
            // The box the pairing code names, by default paired before and
            // keeping its name.
            Effect::ConnectP2pCode { generation, .. } => vec![connect_event(
                generation,
                devlanes_proto::remote::STATE_EVENT,
                json!({"host": "studio", "state": "connecting", "attempt": 1,
                       "paired": self.paired.clone()}),
            )],
            Effect::MintShortCode { generation } => vec![Msg::ShortCodeMinted {
                generation,
                result: self.short_pairing.clone().map_err(ApiError::Rpc),
            }],
            Effect::SaveBoxCommand { generation, .. } => vec![Msg::BoxSaved {
                generation,
                result: Ok(()),
            }],
            // The file starts as USER_CONFIG; a save writes its changes over it.
            Effect::Settings(request) => {
                let mut source = USER_CONFIG.to_owned();
                if let settings::Request::Save { changes } = request {
                    for (key, value) in changes {
                        if let Ok(text) =
                            devlanes_config::edit_user_source(&source, &key, value.as_ref())
                        {
                            source = text;
                        }
                    }
                }
                vec![Msg::Settings(settings::Reply::Loaded {
                    path: "~/.devlanes/config.yaml".into(),
                    source: Ok(source),
                    error: None,
                })]
            }
            _ => Vec::new(),
        };
        self.queue.extend(reply);
    }
}

/// The daemon's whole redraw of `unit`'s stream at `columns`x`rows`: its
/// screen, with older lines in the log as `log_page` has them.
fn screen_view(unit: &str, columns: u16, rows: u16) -> devlanes_proto::AttachView {
    devlanes_proto::AttachView {
        stream_id: 1,
        from: 0,
        lines: Vec::new(),
        log_unit: unit.to_owned(),
        before_seq: 60,
        columns,
        rows,
        screen: String::from_utf8_lossy(&data::screen(unit)).into_owned(),
        whole: true,
    }
}

/// One state to draw, and how to get there.
struct Scene {
    name: &'static str,
    what: &'static str,
    setup: fn(&mut Fake),
}

/// A `lane.phase` or `task` event of `acme@1`'s start.
fn start_event(name: &str, data: serde_json::Value) -> Msg {
    Msg::Start(StartFrame::Event(Event {
        seq: 1,
        event: name.into(),
        data,
    }))
}

/// A `daemon.stopping` report of the `units` step: 26 processes in 1 lane.
fn stopping(f: &mut Fake, restart: bool, state: &str, left: Option<u64>) {
    let elapsed = (state == "done").then_some(5_800);
    f.send(Msg::Event(Event {
        seq: 1,
        event: events::DAEMON_STOPPING.into(),
        data: json!({"reason": "explicit", "restart": restart, "step": "units", "state": state,
            "total": 26, "lanes": 1, "left": left, "elapsed_ms": elapsed}),
    }));
}

/// The user config the options page reads.
const USER_CONFIG: &str = "\
# machine settings for devlanes
tui:
  theme: dark
proxy:
  https_port: 8443 # 443 needs the helper
  http_port: 8080
history:
  retention: 14d
";

/// Opens the Esc menu's options page.
fn options(f: &mut Fake) {
    f.key(KeyCode::Esc);
    f.key(KeyCode::Char('o'));
}

/// Moves the options page's selection to `key` on its tab.
fn option(f: &mut Fake, key: &str) {
    for _ in 0..40 {
        let at = match &f.app.dialog {
            Some(Dialog::Settings(settings)) => settings.selected().map(|item| item.key.clone()),
            _ => None,
        };
        if at.as_deref() == Some(key) {
            return;
        }
        f.key(KeyCode::Down);
    }
}

/// Options with two changes kept and not saved: proxy.lan on the network tab,
/// then history.retention typed on the storage tab, which stays selected.
fn unsaved(f: &mut Fake) {
    options(f);
    f.key(KeyCode::Tab);
    option(f, "proxy.lan");
    f.key(KeyCode::Enter);
    f.key(KeyCode::Right);
    f.key(KeyCode::Enter);
    f.key(KeyCode::Char('5'));
    option(f, "history.retention");
    f.key(KeyCode::Enter);
    f.send(Msg::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    f.type_text("21d");
    f.key(KeyCode::Enter);
}

/// `remote.clients.changed`, as the daemon sends it once a client paired or
/// connected.
fn clients_changed(f: &mut Fake) {
    f.send(Msg::Event(Event {
        seq: 1,
        event: devlanes_proto::remote::CLIENTS_EVENT.into(),
        data: json!({}),
    }));
}

/// The daemon's lanes after a quiet stretch: `acme@0` frozen, `acme@1` throttled.
fn idle(f: &mut Fake) {
    f.lanes = data::idle_lanes;
    f.send(Msg::Status(Ok(data::idle_lanes())));
}

/// This machine with `shop@0` stopped, and the forks `boxes` lists.
fn forks(f: &mut Fake, boxes: fn() -> serde_json::Value) {
    f.lanes = data::shop_stopped;
    f.send(Msg::Status(Ok(data::shop_stopped())));
    f.show_boxes(boxes());
}

/// The scene `lanes-unit`, or what `then` shows, in another color tier and
/// glyph set.
fn themed(f: &mut Fake, tier: Tier, glyphs: Glyphs, then: Option<fn(&mut Fake)>) {
    f.app.theme = Theme { tier, glyphs };
    match then {
        Some(then) => then(f),
        None => f.unit("acme@0", "api-gateway"),
    }
}

/// Selects acme@0's api-search, the busiest unit, on the open monitor and
/// brings it into view whatever the sort puts above it.
fn select_api_search(f: &mut Fake) {
    let rows = f.app.monitor_rows();
    let at = rows
        .iter()
        .position(|row| {
            matches!(row.id(), MonitorId::Row { lane, unit, .. } if lane == "acme@0" && unit == "api-search")
        })
        .expect("api-search is in the monitor");
    f.app.monitor.select_index(&rows, at);
    // A frame tells the keys how many rows the table shows, and moving
    // brings the selection into view on short screens.
    let _ = render(&f.app);
    f.key(KeyCode::Char('k'));
    f.key(KeyCode::Char('j'));
}

/// A minor release with notes in `daemon.status`, the welcome dismissed.
fn update_available(f: &mut Fake) {
    let mut status = data::daemon_status();
    status["update"] = json!({
        "latest": "1.1.0", "bump": "minor",
        "state": "available", "checked_at": 1,
        "notes": [
            {"version": "1.1.0", "level": "patch", "line": "Fixed `devlanes logs` dropping the last line of a unit that exited."},
            {"version": "1.1.0", "level": "minor", "line": "Changed `lanes.hosts_file` to default to `auto`."},
            {"version": "1.0.3", "level": "patch", "line": "Added `devlanes url --copy`."},
        ],
    });
    f.send(Msg::DaemonInfo {
        status: Ok(status),
        doctor: Ok(data::doctor()),
    });
    f.send(Msg::Notices {
        method: InstallMethod::Homebrew,
        dismissed: vec![devlanes_tui::welcome::KEY.into()],
    });
}

/// Every state, in review order.
fn scenes() -> Vec<Scene> {
    vec![
        Scene {
            name: "lanes-unit",
            what: "project view, watching a running service: tabs, lane chips, sections and groups",
            setup: |f| f.unit("acme@0", "api-gateway"),
        },
        Scene {
            name: "lanes-typing",
            what: "the same service while typing into it (Enter): the footer banner says how back",
            setup: |f| {
                f.unit("acme@0", "api-gateway");
                f.key(KeyCode::Enter);
            },
        },
        Scene {
            name: "lanes-zoomed",
            what: "the pane zoomed (z)",
            setup: |f| {
                f.unit("acme@0", "wrk-index");
                f.key(KeyCode::Char('z'));
            },
        },
        Scene {
            name: "sections-folded",
            what: "tasks and infra folded by the user (h), the lane selected through its title (g)",
            setup: |f| {
                f.select("acme@0", RowId::Section(Section::Tasks));
                f.key(KeyCode::Char('h'));
                f.select("acme@0", RowId::Section(Section::Infra));
                f.key(KeyCode::Char('h'));
                f.key(KeyCode::Char('g'));
            },
        },
        Scene {
            name: "section-selected",
            what: "the services section selected: its units with state, url, cpu and memory",
            setup: |f| f.select("acme@0", RowId::Section(Section::Services)),
        },
        Scene {
            name: "infra-shared",
            what: "infra: the lane's containers, the project's shared ones (hidden pgbouncer dimmed)",
            setup: |f| {
                f.select("acme@0", RowId::Group(Section::Infra, "shared".into()));
                f.key(KeyCode::Char('l'));
                f.key(KeyCode::Char('j'));
            },
        },
        Scene {
            name: "setup-open",
            what: "the infra section with the setup group unfolded",
            setup: |f| {
                f.select("acme@0", RowId::Group(Section::Infra, "setup".into()));
                f.key(KeyCode::Char('l'));
            },
        },
        Scene {
            name: "lane-overview",
            what: "the lane selected (its title): facts, services not up, and every lane of the project",
            setup: |f| f.lane("acme@0"),
        },
        Scene {
            name: "dialog-quit",
            what: "q while lanes of the project run: close and keep them running, selected, or close and stop them, and whether to remember the choice",
            setup: |f| {
                f.lane("acme@0");
                f.key(KeyCode::Char('q'));
            },
        },
        Scene {
            name: "lane-starting",
            what: "a lane in the middle of its start: phases in the pane, ] to reach it",
            setup: |f| {
                for data in data::start_phases() {
                    f.send(Msg::Event(Event {
                        seq: 1,
                        event: events::PHASE.into(),
                        data,
                    }));
                }
                f.key(KeyCode::Char(']'));
            },
        },
        Scene {
            name: "lane-stopped",
            what: "a lane with nothing running: every service listed, s starts it",
            setup: |f| f.lane("acme@2"),
        },
        Scene {
            name: "unit-external",
            what: "an infra.external entry: listed under infra, the pane says devlanes routes it but runs nothing for it",
            setup: |f| f.unit("acme@1", "pgadmin"),
        },
        Scene {
            name: "lane-missing-worktree",
            what: "a lane whose worktree directory is gone",
            setup: |f| f.lane("acme@3"),
        },
        Scene {
            name: "lane-frozen",
            what: "a frozen lane selected: ❄ on its services and own containers, frozen after @0, when and why in the facts",
            setup: |f| {
                idle(f);
                f.lane("acme@0");
            },
        },
        Scene {
            name: "unit-frozen",
            what: "a service of the frozen lane: ❄ frozen in the pane header",
            setup: |f| {
                idle(f);
                f.unit("acme@0", "api-gateway");
            },
        },
        Scene {
            name: "unit-throttled",
            what: "a service of a throttled lane: z throttled in the pane header",
            setup: |f| {
                idle(f);
                f.unit("acme@1", "api-orders");
            },
        },
        Scene {
            name: "frozen-ascii",
            what: "the frozen lane with ASCII glyphs: ~ frozen, z throttled",
            setup: |f| {
                f.app.theme = Theme {
                    tier: Tier::Ansi,
                    glyphs: Glyphs::Ascii,
                };
                idle(f);
                f.unit("acme@0", "api-gateway");
            },
        },
        Scene {
            name: "project-shop",
            what: "another project tab (Shift+3)",
            setup: |f| f.key(KeyCode::Char('#')),
        },
        Scene {
            name: "lane-drift",
            what: "a lane whose project file changed since it started: a marker on each changed unit, one line per unit in the pane, r reloads the changes",
            setup: |f| {
                f.key(KeyCode::Char('#'));
                f.lane("shop@0");
            },
        },
        Scene {
            name: "project-config-error",
            what: "a project whose devlanes.yaml does not load (Shift+2)",
            setup: |f| f.key(KeyCode::Char('@')),
        },
        Scene {
            name: "box-lane",
            what: "a connected box's lane in the tab of its project (@4 hetzner), selected: read-only, the pane says what to run on the box",
            setup: |f| {
                f.connect_boxes();
                f.lane("acme@4 @hetzner");
            },
        },
        Scene {
            name: "box-unit",
            what: "a box service on a daemon that cannot read box logs: state, its port in use here (relayed), the URL that opens it here, and how to read its logs on the box",
            setup: |f| {
                f.connect_boxes();
                f.unit("acme@4 @hetzner", "web-app");
            },
        },
        Scene {
            name: "box-unit-logs",
            what: "a box service with its log: state, port and URL above it, read-only in the title, where the log comes from on the rule above it",
            setup: |f| {
                f.remote_logs();
                f.connect_boxes();
                f.unit("acme@4 @hetzner", "web-app");
            },
        },
        Scene {
            name: "box-unit-downloading",
            what: "a box service while its log comes from the box: loading on the rule above the log",
            setup: |f| {
                f.box_logs = |generation, _| vec![box_state(generation, "connecting")];
                f.remote_logs();
                f.connect_boxes();
                f.unit("acme@4 @hetzner", "api-gateway");
            },
        },
        Scene {
            name: "box-unit-older-box",
            what: "a box service on a box whose devlanes cannot send logs: the daemon's words above the details, and how to read the log on the box",
            setup: |f| {
                f.box_logs = |generation, params| {
                    vec![Msg::StreamError {
                        generation,
                        error: ApiError::Rpc(RpcError::new(
                            "box_logs_unsupported",
                            json!({"host": params.host, "version": "0.9.2",
                                   "label": "devlanes 0.9.2 (linger off)",
                                   "message": format!("{} runs devlanes 0.9.2, which cannot send logs here. Update devlanes on {}.", params.host, params.host)}),
                            4,
                        )),
                    }]
                };
                f.remote_logs();
                f.connect_boxes();
                f.unit("acme@4 @hetzner", "web-app");
            },
        },
        Scene {
            name: "box-unit-sync",
            what: "a box service with a synced folder and a hostname this machine does not route, above its log",
            setup: |f| {
                f.remote_logs();
                f.connect_boxes();
                f.unit("acme@4 @hetzner", "ext-build");
            },
        },
        Scene {
            name: "lanes-boxes",
            what: "two forks of one box run shop@0, chosen for fork-a: the lanes row goes by number, this machine's lane first, then the boxes by name; fork-b's lane and this machine's stopped one are grey",
            setup: |f| {
                forks(f, data::forks);
                f.lane("shop@0 @fork-a");
            },
        },
        Scene {
            name: "lanes-boxes-long",
            what: "three forks with long names that share their start (acme-fork-a, -b, -c): the chips drop the shared start, so narrow screens still tell them apart",
            setup: |f| {
                forks(f, data::long_forks);
                f.lane("shop@0 @acme-fork-b");
            },
        },
        Scene {
            name: "lane-box-grey",
            what: "fork-b's grey shop@0: which lane is in use, and m to use this one",
            setup: |f| {
                forks(f, data::forks);
                f.lane("shop@0 @fork-b");
            },
        },
        Scene {
            name: "lane-box-local-running",
            what: "a box lane while this machine runs shop@0: grey, and m offers to stop the local lane and switch; the unit's log still shows",
            setup: |f| {
                f.remote_logs();
                f.show_boxes(data::forks_local_running());
                f.unit("shop@0 @fork-b", "storefront");
            },
        },
        Scene {
            name: "lane-box-containers",
            what: "a box lane while only shop@0's own containers run on this machine: the pane names the commands that stop them, and m switches after that",
            setup: |f| {
                forks(f, data::forks_containers);
                f.lane("shop@0 @fork-b");
            },
        },
        Scene {
            name: "dialog-stop-and-switch",
            what: "m on fork-b's shop@0 while this machine runs shop@0: asks before stopping it, y stops it and switches",
            setup: |f| {
                f.show_boxes(data::forks_local_running());
                f.lane("shop@0 @fork-b");
                f.key(KeyCode::Char('m'));
            },
        },
        Scene {
            name: "dialog-stop-containers",
            what: "m on fork-b's shop@0 while this machine runs shop@0 with its own containers: the stop leaves them holding the ports, so y only stops, and the dialog names their commands",
            setup: |f| {
                f.show_boxes(data::forks_processes_and_containers());
                f.lane("shop@0 @fork-b");
                f.key(KeyCode::Char('m'));
            },
        },
        Scene {
            name: "boxes-forks",
            what: "the boxes view with both forks: fork-a's chosen lane, and fork-b's skipped one selected (j j), with the lane in use and m",
            setup: |f| {
                forks(f, data::forks);
                f.shifted('B');
                f.key(KeyCode::Char('j'));
                f.key(KeyCode::Char('j'));
            },
        },
        Scene {
            name: "lane-local-yielded",
            what: "this machine's stopped shop@0 after shop@0 was chosen for fork-a: grey, and m gives its hostnames back",
            setup: |f| {
                forks(f, data::forks);
                f.lane("shop@0");
            },
        },
        Scene {
            name: "box-reconnecting",
            what: "a box reached by a command while its link reconnects: the lane as last reported, a failed service, the log lines it sent before",
            setup: |f| {
                f.box_logs = |generation, params| {
                    let mut msgs = box_logs_live(generation, params);
                    msgs.push(box_state(generation, "waiting_for_box"));
                    msgs
                };
                f.remote_logs();
                f.connect_boxes();
                f.unit("shop@0 @devbox", "checkout-api");
            },
        },
        Scene {
            name: "box-refused",
            what: "r on a box service: nothing restarts; the pane's first line says why and what to run on the box",
            setup: |f| {
                f.connect_boxes();
                f.unit("acme@4 @hetzner", "api-gateway");
                f.key(KeyCode::Char('r'));
            },
        },
        Scene {
            name: "lanes-remote-project",
            what: "wiki runs only on hetzner, so its tab carries the remote mark; acme has lanes here and on hetzner and carries none",
            setup: |f| {
                f.show_boxes(data::boxes_remote_project());
                f.lane("wiki@0 @hetzner");
            },
        },
        Scene {
            name: "boxes",
            what: "the boxes view (B): link state, errors and fixes, box info, proxy port, skipped lanes and hostnames, syncs, warnings; this machine's clients below; hetzner selected, so enter disconnects",
            setup: |f| {
                f.clients = data::clients();
                f.connect_boxes();
                f.shifted('B');
            },
        },
        Scene {
            name: "boxes-clients",
            what: "the boxes view with the selection on this machine's clients (j past the boxes): laptop selected, x revokes",
            setup: |f| {
                f.clients = data::clients();
                f.connect_boxes();
                f.shifted('B');
                // hetzner, its skipped lane, devbox, gpu and studio come first.
                for _ in 0..5 {
                    f.key(KeyCode::Char('j'));
                }
            },
        },
        Scene {
            name: "boxes-clients-unpaired",
            what: "this machine's clients with remote.require_pairing false: the note, and a tablet connected without pairing",
            setup: |f| {
                f.clients = data::clients_unpaired();
                f.connect_boxes();
                f.shifted('B');
            },
        },
        Scene {
            name: "boxes-connections-off",
            what: "the boxes view with remote.allow_connections false: this machine says connections are off",
            setup: |f| {
                f.clients = data::no_clients_off();
                f.connect_boxes();
                f.shifted('B');
            },
        },
        Scene {
            name: "boxes-pairing",
            what: "the boxes view while hetzner waits for a short code after this machine lost its token: the box's reason and both commands, its last known state kept",
            setup: |f| {
                f.show_boxes(data::boxes_pairing());
                f.shifted('B');
            },
        },
        Scene {
            name: "boxes-revoked",
            what: "the boxes view after hetzner revoked this machine: revoked, the box's reason and both commands, nothing of it mirrored",
            setup: |f| {
                f.show_boxes(data::boxes_revoked());
                f.shifted('B');
            },
        },
        Scene {
            name: "boxes-p2p-pairing",
            what: "the boxes view on studio, paired peer to peer, which revoked this machine: revoked, the daemon's reason, and n pairs with a new pairing code",
            setup: |f| {
                f.show_boxes(data::boxes_p2p_pairing());
                f.shifted('B');
                // Past hetzner, its skipped lane, devbox and gpu.
                for _ in 0..4 {
                    f.key(KeyCode::Char('j'));
                }
            },
        },
        Scene {
            name: "boxes-long-name",
            what: "the boxes view with a box paired peer to peer under the longest name it can have, 63 characters",
            setup: |f| {
                f.show_boxes(data::boxes_long_name());
                f.shifted('B');
                for _ in 0..4 {
                    f.key(KeyCode::Char('j'));
                }
            },
        },
        Scene {
            name: "boxes-one-box",
            what: "the boxes view with one box paired peer to peer on the local network, selected: the path with its address, the latency and what it mirrors",
            setup: |f| {
                f.show_boxes(data::boxes_one_box());
                f.shifted('B');
            },
        },
        Scene {
            name: "boxes-mixed",
            what: "the boxes view with a box of each kind and state: a direct path over the internet, a relay path, a throwaway box that is away, SSH with a ping, SSH needing a sign-in, a failed command; studio selected (G)",
            setup: |f| {
                f.show_boxes(data::boxes_mixed());
                f.shifted('B');
                f.key(KeyCode::Char('G'));
            },
        },
        Scene {
            name: "boxes-no-path-data",
            what: "the boxes of boxes-mixed from a daemon that sends no path and no ping: the table has no path column",
            setup: |f| {
                f.show_boxes(data::boxes_no_path_data());
                f.shifted('B');
                f.key(KeyCode::Char('G'));
            },
        },
        Scene {
            name: "boxes-this-machine",
            what: "this machine with four clients connected: peer to peer on the local network, peer to peer on a relay path, over SSH, and through a command for a machine paired peer to peer before; laptop selected",
            setup: |f| {
                f.clients = data::clients_this_machine();
                f.show_boxes(data::boxes_one_box());
                f.shifted('B');
                f.key(KeyCode::Char('j'));
            },
        },
        Scene {
            name: "boxes-this-machine-older",
            what: "the same four clients from a daemon that does not say how each connects: the view guesses, and takes the machine paired peer to peer before as connected peer to peer",
            setup: |f| {
                f.clients = data::clients_this_machine_older();
                f.show_boxes(data::boxes_one_box());
                f.shifted('B');
                f.key(KeyCode::Char('j'));
            },
        },
        Scene {
            name: "boxes-clients-no-boxes",
            what: "this machine's four clients and no box: the boxes keep their empty state, the clients take the rest, with laptop's detail under the rows",
            setup: |f| {
                f.clients = data::clients_this_machine();
                f.shifted('B');
            },
        },
        Scene {
            name: "boxes-port-problem",
            what: "hetzner selected with two ports a program here uses: each port and its holder, then the box's proxy port and port range",
            setup: |f| {
                f.show_boxes(data::boxes_port_problem());
                f.shifted('B');
            },
        },
        Scene {
            name: "dialog-forget",
            what: "f on studio, paired peer to peer: asks before forgetting it",
            setup: |f| {
                f.connect_boxes();
                f.shifted('B');
                // Past hetzner, its skipped lane, devbox and gpu.
                for _ in 0..4 {
                    f.key(KeyCode::Char('j'));
                }
                f.key(KeyCode::Char('f'));
            },
        },
        Scene {
            name: "box-pairing",
            what: "a service of a box that waits for pairing: the last known state, and what to run on the box and here",
            setup: |f| {
                f.show_boxes(data::boxes_pairing());
                f.unit("acme@4 @hetzner", "web-app");
            },
        },
        Scene {
            name: "boxes-empty",
            what: "the boxes view before any box connected or any client paired: n connects a box, p shows a pairing code",
            setup: |f| f.shifted('B'),
        },
        Scene {
            name: "dialog-connect",
            what: "a new connection (n, then over SSH at Reach): a box reached by its SSH name",
            setup: |f| {
                f.shifted('B');
                f.new_ssh_box();
                f.type_text("hetzner");
            },
        },
        Scene {
            name: "dialog-connect-p2p",
            what: "a new connection (n) with a pairing code pasted, shown by its start and length only, and a name typed",
            setup: |f| {
                f.shifted('B');
                f.key(KeyCode::Char('n'));
                f.send(Msg::Paste(format!("{}\n", data::whole_p2p_code())));
                f.key(KeyCode::Tab);
                f.type_text("studio");
            },
        },
        Scene {
            name: "dialog-connect-paired",
            what: "enter on a pasted pairing code of studio, listed already: it was paired before, so it keeps its name and the typed one is ignored; the pairing code is gone from the screen",
            setup: |f| {
                f.connect_boxes();
                f.shifted('B');
                f.key(KeyCode::Char('n'));
                f.send(Msg::Paste(data::whole_p2p_code()));
                f.key(KeyCode::Tab);
                f.type_text("work");
                f.key(KeyCode::Enter);
            },
        },
        Scene {
            name: "dialog-connected",
            what: "a first pairing with a pasted pairing code of studio, once the link is up: the form ends in the sponsor notice, s and d open the repository, close is selected and don't show this again turns the notice off",
            setup: |f| {
                f.paired = json!({"name": "studio", "kept": false, "name_ignored": false});
                f.shifted('B');
                f.key(KeyCode::Char('n'));
                f.send(Msg::Paste(data::whole_p2p_code()));
                f.key(KeyCode::Enter);
                let generation = match &f.app.dialog {
                    Some(Dialog::Connect(dialog)) => dialog.generation,
                    _ => 0,
                };
                // Connected, the view fetches the list, which has studio now.
                f.boxes = data::boxes_studio_connected();
                f.send(connect_event(
                    generation,
                    devlanes_proto::remote::STATE_EVENT,
                    json!({"host": "studio", "state": "connected"}),
                ));
            },
        },
        Scene {
            name: "dialog-connect-empty",
            what: "the new connection form before anything is typed, with the keys on how the box is reached (shift+tab): the pairing code and name placeholders",
            setup: |f| {
                f.shifted('B');
                f.key(KeyCode::Char('n'));
                f.send(Msg::Key(KeyEvent::new(
                    KeyCode::BackTab,
                    KeyModifiers::SHIFT,
                )));
            },
        },
        Scene {
            name: "dialog-connect-command",
            what: "a new connection reached by a command (shift+tab, left, tab, then tab to the command): saved as remote.boxes.acme.command",
            setup: |f| {
                f.shifted('B');
                f.key(KeyCode::Char('n'));
                f.send(Msg::Key(KeyEvent::new(
                    KeyCode::BackTab,
                    KeyModifiers::SHIFT,
                )));
                f.key(KeyCode::Left);
                f.key(KeyCode::Tab);
                f.type_text("acme");
                f.key(KeyCode::Tab);
                f.type_text("docker exec -i acme devlanes tunnel --stdio");
            },
        },
        Scene {
            name: "dialog-connect-code",
            what: "connecting to a box that asks for a short pairing code: the code typed so far",
            setup: |f| {
                f.connect = |generation, host| {
                    let mut msgs = connecting(generation, host);
                    msgs.push(connect_event(
                        generation,
                        devlanes_proto::remote::PROMPT_EVENT,
                        json!({"host": host, "kind": "code", "stream_id": 3,
                               "prompt": "short pairing code from `devlanes daemon pair --short` on the box:"}),
                    ));
                    msgs
                };
                f.shifted('B');
                f.new_ssh_box();
                f.type_text("hetzner");
                f.key(KeyCode::Enter);
                f.type_text("K7QM-3X");
            },
        },
        Scene {
            name: "dialog-connect-secret",
            what: "enter on gpu, which needs a sign-in: ssh asks for the key's passphrase, typed masked",
            setup: |f| {
                f.connect = |generation, host| {
                    let mut msgs = connecting(generation, host);
                    msgs.push(connect_event(
                        generation,
                        devlanes_proto::remote::PROMPT_EVENT,
                        json!({"host": host, "kind": "secret", "stream_id": 4,
                               "prompt": "Enter passphrase for key '/Users/acme/.ssh/id_ed25519': "}),
                    ));
                    msgs
                };
                f.connect_boxes();
                f.shifted('B');
                // Past hetzner, its skipped lane and devbox.
                for _ in 0..3 {
                    f.key(KeyCode::Char('j'));
                }
                f.key(KeyCode::Enter);
                f.type_text("hunter2");
            },
        },
        Scene {
            name: "dialog-connect-waiting",
            what: "enter on devbox while it reconnects: the link's state and its last error",
            setup: |f| {
                f.connect = |generation, host| {
                    vec![connect_event(
                        generation,
                        devlanes_proto::remote::STATE_EVENT,
                        json!({"host": host, "state": "reconnecting", "retry_in_ms": 4_000,
                               "error": "docker exec exited 1: Error response from daemon: container devbox is not running"}),
                    )]
                };
                f.connect_boxes();
                f.shifted('B');
                // Past hetzner and its skipped lane.
                f.key(KeyCode::Char('j'));
                f.key(KeyCode::Char('j'));
                f.key(KeyCode::Enter);
            },
        },
        Scene {
            name: "dialog-connect-refused",
            what: "connecting to a box with remote.allow_connections false: the box's reason, enter tries again",
            setup: |f| {
                f.connect = |generation, host| {
                    vec![Msg::ConnectDone {
                        generation,
                        result: Err(ApiError::Rpc(data::connect_refused(host))),
                    }]
                };
                f.shifted('B');
                f.new_ssh_box();
                f.type_text("hetzner");
                f.key(KeyCode::Enter);
            },
        },
        Scene {
            name: "dialog-connect-failed",
            what: "enter on devbox, whose one attempt failed: the error, and enter tries again; nothing retries meanwhile",
            setup: |f| {
                f.connect = |generation, host| {
                    vec![connect_event(
                        generation,
                        devlanes_proto::remote::STATE_EVENT,
                        json!({"host": host, "state": "failed",
                               "error": "docker exec exited 1: Error response from daemon: container devbox is not running"}),
                    )]
                };
                f.show_boxes(data::boxes_throwaway());
                f.shifted('B');
                // Past hetzner and its skipped lane.
                f.key(KeyCode::Char('j'));
                f.key(KeyCode::Char('j'));
                f.key(KeyCode::Enter);
            },
        },
        Scene {
            name: "dialog-disconnect-throwaway",
            what: "d on studio, paired as throwaway and not connected: asks before forgetting it and deleting the folders synced from it",
            setup: |f| {
                f.show_boxes(data::boxes_throwaway());
                f.shifted('B');
                // Past hetzner, its skipped lane, devbox and gpu.
                for _ in 0..4 {
                    f.key(KeyCode::Char('j'));
                }
                f.key(KeyCode::Char('d'));
            },
        },
        Scene {
            name: "dialog-disconnect",
            what: "enter on a connected box: asks before disconnecting it",
            setup: |f| {
                f.connect_boxes();
                f.shifted('B');
                f.key(KeyCode::Enter);
            },
        },
        Scene {
            name: "dialog-pair",
            what: "pairing another machine (p): the pairing code with its countdown and what to do there, and s for a short pairing code",
            setup: |f| {
                f.shifted('B');
                f.key(KeyCode::Char('p'));
                f.send(Msg::Tick);
            },
        },
        Scene {
            name: "dialog-pair-paired",
            what: "the pairing modal once studio paired peer to peer with its pairing code: it says so above the sponsor notice; without the notice it closes and the top bar says so",
            setup: |f| {
                f.shifted('B');
                f.key(KeyCode::Char('p'));
                f.clients = data::clients_just_paired(false);
                clients_changed(f);
            },
        },
        Scene {
            name: "dialog-pair-connected",
            what: "the pairing modal once studio paired with its pairing code and connected",
            setup: |f| {
                f.shifted('B');
                f.key(KeyCode::Char('p'));
                f.clients = data::clients_just_paired(true);
                clients_changed(f);
            },
        },
        Scene {
            name: "dialog-pair-long",
            what: "pairing another machine with a 250-character pairing code, as a box with more addresses gives: the keys stay on the modal",
            setup: |f| {
                f.pairing = Ok(data::pair_long_code());
                f.shifted('B');
                f.key(KeyCode::Char('p'));
            },
        },
        Scene {
            name: "dialog-pair-short",
            what: "s in the pairing modal: the short pairing code below the pairing code, with its own countdown and the command for a box reached over SSH or through a command",
            setup: |f| {
                f.shifted('B');
                f.key(KeyCode::Char('p'));
                f.send(Msg::Tick);
                // `s` waits a second after the pairing code's answer.
                f.later(1_000);
                f.key(KeyCode::Char('s'));
            },
        },
        Scene {
            name: "dialog-pair-short-paused",
            what: "s while 5 wrong short codes keep them paused: the pairing code stays, and how long the short ones stay paused",
            setup: |f| {
                f.short_pairing = Err(data::pairing_paused());
                f.shifted('B');
                f.key(KeyCode::Char('p'));
                f.later(1_000);
                f.key(KeyCode::Char('s'));
            },
        },
        Scene {
            name: "dialog-pair-old-daemon",
            what: "p with a daemon older than this devlanes, which answers a short code: no pairing code, how to start this release's daemon, and the short code it made",
            setup: |f| {
                f.pairing = Ok(data::short_code());
                f.shifted('B');
                f.key(KeyCode::Char('p'));
            },
        },
        Scene {
            name: "dialog-pair-expired",
            what: "the pairing modal once its pairing code expired: p gets a new one",
            setup: |f| {
                f.shifted('B');
                f.key(KeyCode::Char('p'));
                for _ in 0..600 {
                    f.send(Msg::Tick);
                }
            },
        },
        Scene {
            name: "dialog-pair-off",
            what: "p with remote.allow_connections false: no code, and how to turn connections on",
            setup: |f| {
                f.pairing = Err(data::connections_off());
                f.clients = data::no_clients_off();
                f.shifted('B');
                f.key(KeyCode::Char('p'));
            },
        },
        Scene {
            name: "unit-failed",
            what: "a failed service: failure card above its last output",
            setup: |f| f.unit("acme@0", "wrk-export"),
        },
        Scene {
            name: "unit-orphan",
            what: "a process an earlier daemon left running",
            setup: |f| f.unit("acme@0", "stub-twilio"),
        },
        Scene {
            name: "unit-stopped",
            what: "a service that is not running (autostart off); hidden services are dimmed",
            setup: |f| f.unit("acme@0", "web-storybook"),
        },
        Scene {
            name: "task-never-run",
            what: "a task from task.list that never ran",
            setup: |f| f.select("acme@0", RowId::Task("lint".into())),
        },
        Scene {
            name: "unit-logs",
            what: "a unit scrolled back past its screen into its log (PgUp)",
            setup: |f| {
                f.unit("acme@0", "api-orders");
                f.key(KeyCode::PageUp);
                f.key(KeyCode::PageUp);
            },
        },
        Scene {
            name: "filter",
            what: "the list filtered with /wrk while typing the filter",
            setup: |f| {
                f.unit("acme@0", "api-gateway");
                f.key(KeyCode::Char('/'));
                f.type_text("wrk");
            },
        },
        Scene {
            name: "start-in-progress",
            what: "devlanes start running inside the TUI: phase in the top bar",
            setup: |f| {
                f.app.open_start("start".into());
                f.send(start_event(
                    events::PHASE,
                    json!({"lane": "acme@1", "phase": "tasks", "state": "started", "start_id": 7}),
                ));
                f.send(start_event(
                    events::TASK,
                    json!({"lane": "acme@1", "task": "migrate", "state": "started"}),
                ));
            },
        },
        Scene {
            name: "dialog-clean",
            what: "clean confirmation (C)",
            setup: |f| {
                f.lane("acme@2");
                f.shifted('C');
            },
        },
        Scene {
            name: "dialog-profiles",
            what: "profile picker (p)",
            setup: |f| {
                f.lane("acme@0");
                f.key(KeyCode::Char('p'));
            },
        },
        Scene {
            name: "dialog-run-task",
            what: "a task whose config asks first (s on seed)",
            setup: |f| {
                f.unit("acme@0", "seed");
                f.key(KeyCode::Char('s'));
            },
        },
        Scene {
            name: "dialog-help",
            what: "every key (?), this screen's first",
            setup: |f| f.key(KeyCode::Char('?')),
        },
        Scene {
            name: "welcome",
            what: "the first launch in a home: banner, features, first keys and the docs link",
            setup: |f| {
                f.send(Msg::Notices {
                    method: InstallMethod::Homebrew,
                    dismissed: Vec::new(),
                });
            },
        },
        Scene {
            name: "whats-new",
            what: "the first TUI after an update: release highlights since the one seen before, breaking changes first",
            setup: |f| {
                f.app.whats_new = Some(data::whats_new());
                f.app.whats_new_pending = true;
                f.send(Msg::Notices {
                    method: InstallMethod::Homebrew,
                    dismissed: vec![devlanes_tui::welcome::KEY.into()],
                });
            },
        },
        Scene {
            name: "theme-dark",
            what: "true color on a dark background",
            setup: |f| themed(f, Tier::Dark, Glyphs::Unicode, None),
        },
        Scene {
            name: "theme-light",
            what: "true color on a light background",
            setup: |f| themed(f, Tier::Light, Glyphs::Unicode, None),
        },
        Scene {
            name: "theme-no-color",
            what: "NO_COLOR: shapes, words, bold and reverse video",
            setup: |f| themed(f, Tier::Plain, Glyphs::Unicode, None),
        },
        Scene {
            name: "glyphs-ascii",
            what: "ASCII glyphs (ui.glyphs: ascii, or a locale without UTF-8)",
            setup: |f| themed(f, Tier::Ansi, Glyphs::Ascii, None),
        },
        Scene {
            name: "lanes-boxes-ascii",
            what: "the scene lanes-boxes with ASCII glyphs and NO_COLOR: grey lanes are in parentheses, so they read without color",
            setup: |f| {
                themed(
                    f,
                    Tier::Plain,
                    Glyphs::Ascii,
                    Some(|f| {
                        forks(f, data::forks);
                        f.lane("shop@0 @fork-a");
                    }),
                );
            },
        },
        Scene {
            name: "monitor",
            what: "the monitor (M): grouped by lane, sorted by name, api-search selected",
            setup: |f| {
                f.shifted('M');
                f.send(Msg::Tick);
                select_api_search(f);
            },
        },
        Scene {
            name: "monitor-sorted-filtered",
            what: "flat (e), sorted by memory (left three times), filtered with /acme",
            setup: |f| {
                f.shifted('M');
                f.key(KeyCode::Char('e'));
                for _ in 0..3 {
                    f.key(KeyCode::Left);
                }
                f.key(KeyCode::Char('/'));
                f.type_text("acme");
                f.key(KeyCode::Enter);
                f.key(KeyCode::Char('j'));
                f.key(KeyCode::Char('j'));
                f.key(KeyCode::Char('j'));
            },
        },
        Scene {
            name: "monitor-ended",
            what: "a stopped lane (acme@2) and a removed one (an earlier acme@1): kept for their history, no meters; acme@0 folded, the removed lane's web-app selected",
            setup: |f| {
                f.shifted('M');
                f.app.monitor.folded.insert("acme@0".into());
                f.app.monitor.selected = Some(MonitorId::Row {
                    lane: "acme@1 (removed)".into(),
                    unit: "web-app".into(),
                    series: Some("unit:1:7:web-app".into()),
                });
                f.send(Msg::Metrics(Ok(data::metrics_with_ended())));
                // A frame tells the keys how many rows the table shows, and
                // moving brings the selection into view on short screens.
                let _ = render(&f.app);
                f.key(KeyCode::Char('k'));
                f.key(KeyCode::Char('j'));
            },
        },
        Scene {
            name: "monitor-detail",
            what: "the detail graphs zoomed (z) on api-search",
            setup: |f| {
                f.shifted('M');
                select_api_search(f);
                f.key(KeyCode::Char('z'));
            },
        },
        Scene {
            name: "daemon",
            what: "the daemon page (D): facts, doctor checks and the daemon log",
            setup: |f| f.shifted('D'),
        },
        Scene {
            name: "daemon-restarting",
            what: "a restart someone else ran, 3.4 s into stopping: the unavailable screen with its steps and the daemon log",
            setup: |f| {
                f.unit("acme@0", "api-gateway");
                stopping(f, true, "started", None);
                f.later(3_400);
                stopping(f, true, "progress", Some(4));
            },
        },
        Scene {
            name: "daemon-stopped",
            what: "after a stop someone else asked for: s starts the daemon",
            setup: |f| {
                stopping(f, false, "started", None);
                stopping(f, false, "done", None);
                f.send(Msg::EventsEnded(None));
            },
        },
        Scene {
            name: "daemon-not-answering",
            what: "the daemon gone without a word for a tick: the TUI retries on its own",
            setup: |f| {
                f.send(Msg::EventsEnded(None));
                f.send(Msg::Tick);
            },
        },
        Scene {
            name: "dialog-revoke",
            what: "revoking laptop (x on a client in the boxes view): asks first, y revokes",
            setup: |f| {
                f.clients = data::clients();
                f.connect_boxes();
                f.shifted('B');
                // hetzner, its skipped lane, devbox, gpu and studio come first.
                for _ in 0..5 {
                    f.key(KeyCode::Char('j'));
                }
                f.key(KeyCode::Char('x'));
            },
        },
        Scene {
            name: "dialog-revoke-p2p",
            what: "revoking laptop, paired peer to peer: it needs a new pairing code to connect again",
            setup: |f| {
                f.clients = data::clients_p2p();
                f.shifted('B');
                f.key(KeyCode::Char('x'));
            },
        },
        Scene {
            name: "dialog-revoke-unpaired",
            what: "revoking laptop with remote.require_pairing false: it can connect again without a code",
            setup: |f| {
                f.clients = data::clients_unpaired();
                f.shifted('B');
                f.key(KeyCode::Char('x'));
            },
        },
        Scene {
            name: "daemon-targets",
            what: "the target picker on the daemon page (T): gate checked",
            setup: |f| {
                f.shifted('D');
                f.shifted('T');
                f.key(KeyCode::Char(' '));
            },
        },
        Scene {
            name: "daemon-targets-applied",
            what: "the daemon log narrowed to the gate target (T, space, enter)",
            setup: |f| {
                f.shifted('D');
                f.shifted('T');
                f.key(KeyCode::Char(' '));
                f.key(KeyCode::Enter);
            },
        },
        Scene {
            name: "daemon-search",
            what: "a search on the daemon log (/ wrk-export, enter): matches marked",
            setup: |f| {
                f.shifted('D');
                f.key(KeyCode::Char('/'));
                f.type_text("wrk-export");
                f.key(KeyCode::Enter);
            },
        },
        Scene {
            name: "daemon-copy",
            what: "copy mode on the daemon log (c, v, k): two lines selected",
            setup: |f| {
                f.shifted('D');
                f.key(KeyCode::Char('c'));
                f.key(KeyCode::Char('k'));
                f.key(KeyCode::Char('v'));
                f.key(KeyCode::Char('k'));
            },
        },
        Scene {
            name: "unit-start-failed",
            what: "a start that failed: badge on the row, full error in the pane",
            setup: |f| {
                f.unit("acme@0", "wrk-export");
                f.send(Msg::ActionDone {
                    action: 0,
                    label: "start acme@0:wrk-export".into(),
                    target: Target::Unit {
                        lane: "acme@0".into(),
                        unit: "wrk-export".into(),
                    },
                    units: vec!["acme@0:wrk-export".into()],
                    result: Err(ApiError::Rpc(RpcError::new(
                        "compose_failed",
                        json!({"message": "`docker compose -p acme up -d --wait` failed (exit status: 1): container acme-postgres-1 is unhealthy\nlast lines of its log follow"}),
                        1,
                    ))),
                });
            },
        },
        Scene {
            name: "dialog-errors",
            what: "the error list (e): the newest error in full, the header cuts it",
            setup: |f| {
                f.unit("acme@0", "wrk-export");
                f.send(Msg::ActionDone {
                    action: 0,
                    label: "start acme@0:wrk-export".into(),
                    target: Target::Unit {
                        lane: "acme@0".into(),
                        unit: "wrk-export".into(),
                    },
                    units: vec!["acme@0:wrk-export".into()],
                    result: Err(ApiError::Rpc(RpcError::new(
                        "not_found",
                        json!({"reference": "setup.buckets", "candidates": ["acme@0:api-auth", "acme@0:api-billing", "acme@0:api-users", "acme@0:wrk-export", "acme@0:wrk-mailer", "acme@0:web-portal"]}),
                        3,
                    ))),
                });
                f.key(KeyCode::Char('e'));
            },
        },
        Scene {
            name: "update-badge",
            what: "a newer release in the header once no start has it: U updates",
            setup: |f| {
                idle(f);
                update_available(f);
                f.unit("acme@0", "web-app");
            },
        },
        Scene {
            name: "dialog-update",
            what: "U on a newer release: its changes, breaking first, and the lanes the restart starts again",
            setup: |f| {
                update_available(f);
                f.unit("acme@0", "web-app");
                f.shifted('U');
            },
        },
        Scene {
            name: "daemon-older-protocol",
            what: "the daemon runs a release on an older protocol: U updates, R restarts it",
            setup: |f| {
                f.send(Msg::EventsEnded(Some(ApiError::Incompatible {
                    peer: devlanes_proto::Hello {
                        protocol: devlanes_proto::PROTOCOL_VERSION - 1,
                        version: "0.8.4".into(),
                        build_id: "release".into(),
                        features: Vec::new(),
                        managed_processes: 41,
                    },
                })));
            },
        },
        Scene {
            name: "dialog-setup",
            what: "the setup prompt after the welcome: the CA is not trusted and a lane needs the hosts helper",
            setup: |f| {
                let mut status = data::daemon_status();
                status["setup"] = json!({"missing": ["hosts"]});
                f.send(Msg::DaemonInfo {
                    status: Ok(status),
                    doctor: Ok(data::doctor()),
                });
                f.send(Msg::Notices {
                    method: InstallMethod::Homebrew,
                    dismissed: vec![devlanes_tui::welcome::KEY.into()],
                });
                f.send(Msg::SetupMissing(vec!["ca".to_owned()].into()));
            },
        },
        Scene {
            name: "menu",
            what: "the Esc menu: banner over lane lines, version, options, highlights, help, quit",
            setup: |f| f.key(KeyCode::Esc),
        },
        Scene {
            name: "menu-light",
            what: "the Esc menu in true color on a light background, quit selected",
            setup: |f| {
                f.app.theme = Theme {
                    tier: Tier::Light,
                    glyphs: Glyphs::Unicode,
                };
                f.key(KeyCode::Esc);
                f.key(KeyCode::Up);
            },
        },
        Scene {
            name: "menu-ascii",
            what: "the Esc menu with ASCII glyphs",
            setup: |f| {
                f.app.theme = Theme {
                    tier: Tier::Ansi,
                    glyphs: Glyphs::Ascii,
                };
                f.key(KeyCode::Esc);
            },
        },
        Scene {
            name: "options",
            what: "options (Esc, o): the general tab, tui.theme with its values",
            setup: |f| {
                options(f);
                option(f, "tui.theme");
            },
        },
        Scene {
            name: "options-error",
            what: "a typed value the config refuses: proxy.https_port equal to http_port",
            setup: |f| {
                options(f);
                f.key(KeyCode::Tab);
                option(f, "proxy.https_port");
                f.key(KeyCode::Enter);
                f.send(Msg::Key(KeyEvent::new(
                    KeyCode::Char('u'),
                    KeyModifiers::CONTROL,
                )));
                f.type_text("8080");
                f.key(KeyCode::Enter);
            },
        },
        Scene {
            name: "options-relays",
            what: "remote.relays typed as a list the config refuses: the relay that is not an http or https URL, in the config's words",
            setup: |f| {
                options(f);
                f.key(KeyCode::Char('3'));
                option(f, "remote.relays");
                f.key(KeyCode::Enter);
                f.send(Msg::Key(KeyEvent::new(
                    KeyCode::Char('u'),
                    KeyModifiers::CONTROL,
                )));
                f.type_text("https://relay.example.invalid, ftp://relay.example.invalid");
                f.key(KeyCode::Enter);
            },
        },
        Scene {
            name: "options-remote",
            what: "the remote tab of options (3): the remote.* keys, which connect boxes and pair machines",
            setup: |f| {
                options(f);
                f.key(KeyCode::Char('3'));
            },
        },
        Scene {
            name: "options-preview",
            what: "tui.theme in edit mode (Enter, →): light previews before saving",
            setup: |f| {
                options(f);
                option(f, "tui.theme");
                f.key(KeyCode::Enter);
                f.key(KeyCode::Right);
            },
        },
        Scene {
            name: "options-unsaved",
            what: "two changes kept with Enter and not saved yet: the count in the title, s or [save] writes them",
            setup: unsaved,
        },
        Scene {
            name: "options-discard",
            what: "Esc with unsaved changes: save changes, discard or keep editing",
            setup: |f| {
                unsaved(f);
                f.key(KeyCode::Esc);
            },
        },
        Scene {
            name: "options-restart",
            what: "after s: what was saved and the daemon restart it needs, R to restart",
            setup: |f| {
                unsaved(f);
                f.key(KeyCode::Char('s'));
            },
        },
        Scene {
            name: "options-editing",
            what: "typing a duration on the storage tab (5, Enter)",
            setup: |f| {
                options(f);
                f.key(KeyCode::Char('5'));
                option(f, "history.retention");
                f.key(KeyCode::Enter);
                f.key(KeyCode::Backspace);
                f.key(KeyCode::Backspace);
                f.key(KeyCode::Backspace);
                f.type_text("21d");
            },
        },
    ]
}

/// Draws the app into a buffer of its size.
pub fn render(app: &App) -> Result<Buffer, Box<dyn Error>> {
    let mut terminal = Terminal::new(TestBackend::new(app.size.0, app.size.1))?;
    terminal.draw(|frame| ui::render(app, frame))?;
    Ok(terminal.backend().buffer().clone())
}

/// One state at one terminal size.
pub struct Shot {
    pub scene: &'static str,
    pub what: &'static str,
    /// `<scene>-<width>x<height>`: the file name without its extension.
    pub base: String,
    pub app: App,
}

impl Shot {
    /// The state `fake` reached for `scene`.
    fn new(scene: &'static str, what: &'static str, fake: Fake) -> Self {
        Self {
            scene,
            what,
            base: format!("{scene}-{}x{}", fake.app.size.0, fake.app.size.1),
            app: fake.app,
        }
    }
}

/// Scene `name` reached on a terminal of `width` x `height`; `None` for a
/// name no scene has.
pub fn scene_at(name: &str, width: u16, height: u16) -> Option<App> {
    let scene = scenes().into_iter().find(|scene| scene.name == name)?;
    let mut fake = Fake::new(width, height);
    (scene.setup)(&mut fake);
    Some(fake.app)
}

/// Every state at every size, in review order.
pub fn shots() -> Vec<Shot> {
    let mut shots = Vec::new();
    for scene in scenes() {
        for (width, height) in SIZES {
            let app = scene_at(scene.name, width, height).expect("the scene exists");
            shots.push(Shot {
                scene: scene.name,
                what: scene.what,
                base: format!("{}-{width}x{height}", scene.name),
                app,
            });
        }
    }
    // The Esc menu falls back to the plain word when the banner does not fit.
    let mut narrow = Fake::new(56, 16);
    narrow.key(KeyCode::Esc);
    shots.push(Shot::new(
        "menu-narrow",
        "the Esc menu without room for the banner",
        narrow,
    ));
    // The release highlights scroll only on the smallest size.
    let mut notes = Fake::new(80, 24);
    notes.app.whats_new = Some(data::whats_new());
    notes.key(KeyCode::Esc);
    notes.key(KeyCode::Char('l'));
    // A frame tells the keys how far the notes scroll.
    let _ = render(&notes.app);
    notes.key(KeyCode::Char('G'));
    shots.push(Shot::new(
        "whats-new-scrolled",
        "release highlights from the Esc menu (l), scrolled to its end (G)",
        notes,
    ));
    // Below the minimum size the TUI only says so.
    shots.push(Shot::new(
        "small-terminal",
        "below the minimum size",
        Fake::new(36, 7),
    ));
    shots
}

/// The top of `index.md`.
const INDEX_HEAD: &str = "\
# devlanes TUI screens

Every TUI state drawn against a fake daemon by `crates/tui/examples/screens/`. Each `.txt` \
is the screen, then the colors and attributes of its cells. These files are committed: \
the `screens_are_current` test fails when one is stale, and `AGENTS.md` here says how to \
update them. The PNG and ANSI files linked below are drawn by \
`cargo run -p devlanes-tui --example screens` and are not committed.
";

/// The committed files by name: `index.md` and one `.txt` per shot.
pub fn files() -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let mut files = BTreeMap::new();
    let mut index = String::from(INDEX_HEAD);
    let mut scene = "";
    for shot in shots() {
        if shot.scene != scene {
            scene = shot.scene;
            let _ = write!(index, "\n## {scene}\n\n{}\n\n", shot.what);
        }
        let (width, height) = shot.app.size;
        let base = &shot.base;
        let _ = writeln!(
            index,
            "- {width}x{height}: [txt]({base}.txt) · [png]({base}.png) · [ansi]({base}.ansi)"
        );
        files.insert(format!("{base}.txt"), screen(&render(&shot.app)?));
    }
    files.insert("index.md".to_owned(), index);
    Ok(files)
}

/// Writes the committed files to `dir` and removes the `.txt` files of states
/// that are no longer drawn.
pub fn bless(dir: &Path) -> Result<(), Box<dyn Error>> {
    let files = files()?;
    fs::create_dir_all(dir)?;
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.ends_with(".txt") && !files.contains_key(&name) {
            fs::remove_file(dir.join(&name))?;
        }
    }
    for (name, text) in &files {
        let path = dir.join(name);
        if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            fs::write(path, text)?;
        }
    }
    Ok(())
}

/// The committed text of a buffer: its rows, then one line per row with
/// styled cells, `row: columns style, ...`. Rows and columns count from 0;
/// cells in the terminal's default style are left out.
pub fn screen(buffer: &Buffer) -> String {
    let mut out = text(buffer);
    out.push_str("\n--- styles (row: columns style) ---\n");
    for y in 0..buffer.area.height {
        let mut runs: Vec<(u16, u16, String)> = Vec::new();
        for x in 0..buffer.area.width {
            let style = style(&buffer[(x, y)]);
            match runs.last_mut() {
                Some((_, end, last)) if *last == style => *end = x,
                _ => runs.push((x, x, style)),
            }
        }
        let runs: Vec<String> = runs
            .into_iter()
            .filter(|(_, _, style)| !style.is_empty())
            .map(|(start, end, style)| {
                if start == end {
                    format!("{start} {style}")
                } else {
                    format!("{start}-{end} {style}")
                }
            })
            .collect();
        if !runs.is_empty() {
            let _ = writeln!(out, "{y}: {}", runs.join(", "));
        }
    }
    out
}

/// The buffer's rows, each a line of text with trailing spaces trimmed.
fn text(buffer: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buffer.area.height {
        let mut line = String::new();
        let mut skip = 0;
        for x in 0..buffer.area.width {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let symbol = buffer[(x, y)].symbol();
            skip = symbol.width().saturating_sub(1);
            line.push_str(symbol);
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// A cell's attributes and colors in words (`bold #f5c542 on #3b3423`);
/// empty for the terminal's default style.
fn style(cell: &Cell) -> String {
    let mut words: Vec<String> = [
        (Modifier::BOLD, "bold"),
        (Modifier::DIM, "dim"),
        (Modifier::ITALIC, "italic"),
        (Modifier::UNDERLINED, "underlined"),
        (Modifier::SLOW_BLINK, "blink"),
        (Modifier::RAPID_BLINK, "rapid-blink"),
        (Modifier::REVERSED, "reversed"),
        (Modifier::HIDDEN, "hidden"),
        (Modifier::CROSSED_OUT, "crossed-out"),
    ]
    .into_iter()
    .filter(|(flag, _)| cell.modifier.contains(*flag))
    .map(|(_, word)| word.to_owned())
    .collect();
    words.extend(color(cell.fg));
    words.extend(color(cell.bg).map(|bg| format!("on {bg}")));
    words.join(" ")
}

/// A color as `#rrggbb`, `color<n>` for the 256-color palette or its ANSI
/// name; `None` for the terminal default.
fn color(color: Color) -> Option<String> {
    Some(match color {
        Color::Reset => return None,
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Indexed(index) => format!("color{index}"),
        named => format!("{named:?}").to_lowercase(),
    })
}
