//! Boxes in the TUI: box lanes in the tab of their project, read-only lanes
//! whose keys say where to act instead, the details pane and the boxes view.

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use devlanes_proto::LogLine;
use devlanes_proto::remote::{LogsParams, MIRROR_EVENT};
use devlanes_tui::app::{App, Dialog, Effect, Focus, Msg, RowId, Section, Selected, View};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};

use super::{TestResult, draw, key, loaded, select, shifted};
use crate::fake::{FakeApi, mixed_lanes};

/// `host.list` with `hetzner` connected over ssh, running `acme@1` with a
/// mirrored `web`, a `worker` whose port is taken here, a task and a `db`
/// container whose port cannot be bound here, and `devbox` reached by a
/// command, waiting for a sign-in.
fn hosts() -> Value {
    let lane = json!({"project": "acme", "lane": "1"});
    let unit = |kind: &str, name: &str, state: &str, ports: Value, hosts: Value| {
        json!({"key": {"lane": lane, "kind": kind, "name": name}, "hidden": false,
               "state": state, "ports": ports, "hosts": hosts})
    };
    json!({"items": [
        {
            "host": "hetzner", "state": "connected", "transport": "ssh",
            "connected_since_ms": 1_792_000_000_000u64,
            "ports": [
                {"port": 24100, "lane": "acme@1", "unit": "web", "kind": "service",
                 "state": "bound", "addresses": ["127.0.0.1", "::1"], "conflicts": [],
                 "relay": null, "last_error": null},
                {"port": 24101, "lane": "acme@1", "unit": "worker", "kind": "service",
                 "state": "in_use", "addresses": [], "relay": null, "last_error": null,
                 "conflicts": [{"holder": "postgres (pid 812)",
                                "message": "port 24101 is not mirrored because postgres (pid 812) uses it here"}]},
                {"port": 24110, "lane": "acme@1", "unit": "db", "kind": "container",
                 "state": "failed", "addresses": [], "relay": null, "last_error": null,
                 "conflicts": [{"holder": null,
                                "message": "port 24110 is not mirrored because binding it on 127.0.0.1 failed: access denied"}]},
            ],
            "routes": [{"host": "web.acme1.localhost", "port": 24100, "lane": "acme@1",
                        "unit": "web", "url": "https://web.acme1.localhost", "state": "ready"}],
            "skipped_lanes": [], "skipped_hosts": [], "syncs": [],
            "warnings": ["the box runs devlanes 0.0.1 and this machine X. Install the same release on both."],
            "registry": {
                "lanes": [{"key": lane, "index": 1, "domain": "acme1.localhost"}],
                "units": [
                    unit("service", "web", "ready", json!([{"name": "default", "port": 24100}]),
                         json!([{"host": "web.acme1.localhost", "port": 24100}])),
                    unit("service", "worker", "running", json!([{"name": "default", "port": 24101}]), json!([])),
                    unit("task", "migrate", "running", json!([]), json!([])),
                    unit("container", "db", "running", json!([{"name": "5432", "port": 24110}]), json!([])),
                ],
            },
            "box": {"version": "0.0.1", "https_port": 443, "ports_range": "24000-24999"},
            "suffixes": ["localhost"],
            "proxy": {"https_port": 443, "box_port": null, "open": false},
        },
        {
            "host": "devbox", "state": "needs_auth", "transport": "command",
            "error": "Permission denied (publickey).", "fix": "devlanes remote connect devbox",
            "ports": [], "routes": [], "skipped_lanes": [], "skipped_hosts": [], "syncs": [],
            "warnings": [], "registry": {"lanes": [], "units": []},
        },
    ]})
}

/// The screen's rows, one line each.
fn screen_text(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// An app with `mixed_lanes` and the boxes of [`hosts`] loaded.
async fn with_boxes(width: u16, height: u16) -> App {
    let api = FakeApi::with_lanes(mixed_lanes());
    let (mut app, _) = loaded(&api, width, height).await;
    app.update(Msg::Boxes(Ok(hosts())));
    app
}

/// The header's notice.
fn notice(app: &App) -> String {
    app.notice
        .as_ref()
        .map(|n| n.text.clone())
        .unwrap_or_default()
}

/// The refusal line the pane shows first.
fn refusal(app: &App) -> String {
    app.refusal
        .as_ref()
        .map(|(_, text)| text.clone())
        .unwrap_or_default()
}

/// Effects that would act on a unit or lane, or open its stream.
fn acts(effects: &[Effect]) -> bool {
    effects.iter().any(|effect| {
        matches!(
            effect,
            Effect::Control { .. }
                | Effect::Run { .. }
                | Effect::Attach { .. }
                | Effect::FollowContainer { .. }
                | Effect::FetchLogs { .. }
                | Effect::FetchProfiles { .. }
                | Effect::FetchTasks { .. }
                | Effect::CleanLane { .. }
                | Effect::Input(_)
        )
    })
}

#[tokio::test]
async fn box_lanes_join_the_tab_of_their_project() -> TestResult {
    let mut app = with_boxes(100, 24).await;
    assert_eq!(app.projects(), ["acme", "shop"]);
    let lanes: Vec<&str> = app
        .project_lanes()
        .iter()
        .map(|lane| lane.reference.as_str())
        .collect();
    assert_eq!(lanes, ["acme@0", "acme@1", "acme@1 @hetzner", "acme@2"]);
    // 3: the box lane, by its place in the bar.
    let effects = app.update(key(KeyCode::Char('3')));
    assert!(!acts(&effects), "{effects:?}");
    assert_eq!(app.project(), Some("acme"));
    assert_eq!(
        app.selected.as_ref().map(|s| s.lane.as_str()),
        Some("acme@1 @hetzner")
    );
    // This machine's shared containers stay out of the box lane's infra.
    assert!(
        app.rows()
            .iter()
            .all(|row| !matches!(&row.id, RowId::Container(name) if name != "db")),
        "{:?}",
        app.rows()
    );
    // g: the lane itself, with the box's facts.
    app.update(key(KeyCode::Char('g')));
    assert_eq!(app.selected_id(), Some(&RowId::WholeLane));
    assert_screen!("box_project", draw(&app)?.backend());
    Ok(())
}

#[tokio::test]
async fn a_box_unit_shows_its_details_instead_of_a_terminal() -> TestResult {
    let mut app = with_boxes(100, 24).await;
    let effects = select(&mut app, Selected::unit("acme@1 @hetzner", "worker"));
    assert!(!acts(&effects), "no stream for a box unit: {effects:?}");
    assert!(app.attached.is_none());
    let text = screen_text(&draw(&app)?);
    assert!(text.contains("in use here by postgres"), "{text}");
    // Read-only is said once, in the pane's title beside the box.
    assert!(text.contains("read-only on hetzner"), "{text}");
    assert!(!text.contains("Read-only"), "{text}");
    assert_screen!("box_unit", draw(&app)?.backend());
    select(&mut app, Selected::unit("acme@1 @hetzner", "web"));
    // The URL that opens it here is a link like every unit URL.
    assert!(
        app.link_targets()
            .contains(&"https://web.acme1.localhost".to_owned())
    );
    let effects = app.update(key(KeyCode::Char('o')));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::OpenUrl(url) if url == "https://web.acme1.localhost")),
        "{effects:?}"
    );
    Ok(())
}

/// [`with_boxes`] on a daemon that answers `remote.logs`.
async fn with_box_logs(width: u16, height: u16) -> App {
    let mut app = with_boxes(width, height).await;
    app.update(Msg::Subscribed(Ok(vec![
        devlanes_proto::features::REMOTE_LOGS.into(),
    ])));
    app
}

/// The `remote.logs` follows `effects` open: generation and params.
fn follows(effects: &[Effect]) -> Vec<(u64, LogsParams)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::FollowBoxLogs { generation, params } => Some((*generation, params.clone())),
            _ => None,
        })
        .collect()
}

/// Line `seq` of box unit `unit`'s log, `job <seq> done`, sent by the
/// follow `generation`.
fn log_line(generation: u64, unit: &str, seq: u64) -> Msg {
    Msg::BoxLogLine {
        generation,
        line: LogLine {
            unit: unit.into(),
            seq,
            timestamp_ms: 0,
            text: format!("job {seq} done"),
            level: None,
            styled: None,
        },
    }
}

/// A daemon error with `code` and `data`.
fn rpc(code: &str, data: Value) -> devlanes_tui::ApiError {
    devlanes_tui::ApiError::Rpc(devlanes_proto::RpcError::new(code, data, 4))
}

/// [`with_box_logs`] with box unit `worker` selected and the follow's
/// generation.
async fn following_worker(width: u16, height: u16) -> Result<(App, u64), &'static str> {
    let mut app = with_box_logs(width, height).await;
    let effects = select(&mut app, Selected::unit("acme@1 @hetzner", "worker"));
    let (generation, _) = follows(&effects).pop().ok_or("no follow")?;
    Ok((app, generation))
}

#[tokio::test]
async fn a_box_log_the_box_ended_stays_ended() -> TestResult {
    let (mut app, generation) = following_worker(100, 24).await?;
    app.update(log_line(generation, "worker", 1));
    let effects = app.update(Msg::AttachClosed { generation });
    assert!(follows(&effects).is_empty(), "{effects:?}");
    let text = screen_text(&draw(&app)?);
    assert!(text.contains("logs from hetzner · ended"), "{text}");
    assert!(text.contains("job 1 done"), "{text}");
    Ok(())
}

#[tokio::test]
async fn a_failed_box_log_follows_again_once_the_box_or_the_daemon_is_back() -> TestResult {
    let (mut app, generation) = following_worker(100, 24).await?;
    let away = || {
        rpc(
            "box_not_connected",
            json!({"host": "hetzner", "state": "reconnecting"}),
        )
    };
    app.update(Msg::StreamError {
        generation,
        error: away(),
    });
    assert!(app.errors.is_empty(), "{:?}", app.errors);
    // hetzner listed as reconnecting: nothing to follow yet.
    let mut boxes = hosts();
    boxes["items"][0]["state"] = json!("reconnecting");
    let effects = app.update(Msg::Boxes(Ok(boxes)));
    assert!(follows(&effects).is_empty(), "{effects:?}");
    let effects = app.update(Msg::Boxes(Ok(hosts())));
    let [(generation, params)] = follows(&effects).try_into().map_err(|_| "one follow")?;
    assert_eq!(params.unit, "worker");
    // A daemon that comes back reopens a follow that failed meanwhile.
    app.update(Msg::StreamError {
        generation,
        error: away(),
    });
    app.update(Msg::EventsEnded(None));
    let effects = app.update(Msg::Subscribed(Ok(vec![
        devlanes_proto::features::REMOTE_LOGS.into(),
    ])));
    assert_eq!(follows(&effects).len(), 1, "{effects:?}");
    Ok(())
}

#[tokio::test]
async fn the_mouse_selects_a_box_log_under_its_details() -> TestResult {
    let (mut app, generation) = following_worker(100, 24).await?;
    for seq in 100..140u64 {
        app.update(log_line(generation, "worker", seq));
    }
    draw(&app)?;
    let pane = app.areas().ok_or("no layout")?.pane_inner;
    let (rows, _) = app.box_log_size().ok_or("no log grid")?;
    let top = pane.y + pane.height - rows;
    assert!(top > pane.y, "details above the log");
    let at = |kind, column: u16, row: u16| {
        Msg::Mouse(MouseEvent {
            kind,
            column: pane.x + column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    // A click on the details does nothing.
    let mut effects = app.update(at(MouseEventKind::Down(MouseButton::Left), 2, pane.y));
    effects.extend(app.update(at(MouseEventKind::Up(MouseButton::Left), 2, pane.y)));
    assert!(effects.is_empty(), "{effects:?}");
    assert_eq!(app.focus, Focus::List);
    // A drag over the log's first row copies that row.
    app.update(at(MouseEventKind::Down(MouseButton::Left), 0, top));
    app.update(at(MouseEventKind::Drag(MouseButton::Left), 6, top));
    let effects = app.update(at(MouseEventKind::Up(MouseButton::Left), 6, top));
    let first = 140 - u64::from(rows);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Copy(text) if *text == format!("job {first}"))),
        "{effects:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_box_service_follows_its_log_one_at_a_time_and_pages_back_on_the_box() -> TestResult {
    let mut app = with_box_logs(100, 24).await;
    let effects = select(&mut app, Selected::unit("acme@1 @hetzner", "worker"));
    let opened = follows(&effects);
    let [(generation, params)] = opened.as_slice() else {
        panic!("one follow: {effects:?}");
    };
    assert_eq!(
        (
            params.host.as_str(),
            params.lane.as_str(),
            params.unit.as_str()
        ),
        ("hetzner", "acme@1", "worker")
    );
    assert!(params.follow && params.styled && params.cursor.is_none());
    // `live` comes before the page's lines.
    app.update(Msg::BoxLogsState {
        generation: *generation,
        state: "live".into(),
    });
    for seq in 100..140u64 {
        app.update(log_line(*generation, "worker", seq));
    }
    let text = screen_text(&draw(&app)?);
    assert!(text.contains("job 139 done"), "{text}");
    assert!(text.contains("logs from hetzner"), "{text}");
    assert!(!text.contains("Logs on hetzner"), "{text}");
    // Scrolling to the oldest line reads the page before it from the box.
    let mut older = Vec::new();
    for _ in 0..10 {
        older.extend(app.update(key(KeyCode::PageUp)));
    }
    assert!(app.refusal.is_none(), "{}", refusal(&app));
    let pages: Vec<&LogsParams> = older
        .iter()
        .filter_map(|effect| match effect {
            Effect::FetchBoxLogs { params, .. } => Some(params),
            _ => None,
        })
        .collect();
    let [page] = pages.as_slice() else {
        panic!("one older page: {older:?}");
    };
    assert_eq!(page.cursor.as_deref(), Some("before:worker#100"));
    assert!(!page.follow && page.unit == "worker" && page.host == "hetzner");
    // A page the box could not send because it is away: its banner says so.
    app.update(Msg::Logs {
        generation: *generation,
        result: Err(rpc(
            "box_not_connected",
            json!({"host": "hetzner", "state": "reconnecting"}),
        )),
    });
    assert!(app.errors.is_empty(), "{:?}", app.errors);
    // Another failure is reported, and the next scroll asks again.
    let again = app.update(key(KeyCode::PageUp));
    let generation = *generation;
    assert!(
        again
            .iter()
            .any(|e| matches!(e, Effect::FetchBoxLogs { .. })),
        "{again:?}"
    );
    app.update(Msg::Logs {
        generation,
        result: Err(rpc(
            "remote_failed",
            json!({"host": "hetzner", "message": "disk full"}),
        )),
    });
    assert_eq!(app.errors.len(), 1, "{:?}", app.errors);
    // Moving on ends the follow before the next one opens.
    let effects = select(&mut app, Selected::unit("acme@1 @hetzner", "web"));
    assert!(
        matches!(effects.first(), Some(Effect::Detach)),
        "{effects:?}"
    );
    assert_eq!(follows(&effects).len(), 1, "{effects:?}");
    // A line the old follow sent late stays out of the new pane.
    app.update(log_line(generation, "worker", 140));
    let text = screen_text(&draw(&app)?);
    assert!(!text.contains("job 140"), "{text}");
    // A box container keeps its details, with no stream.
    let effects = select(
        &mut app,
        Selected {
            lane: "acme@1 @hetzner".into(),
            row: RowId::Container("db".into()),
        },
    );
    assert!(
        effects.iter().any(|e| matches!(e, Effect::Detach)),
        "{effects:?}"
    );
    assert!(
        follows(&effects).is_empty() && !acts(&effects),
        "{effects:?}"
    );
    assert!(app.attached.is_none());
    Ok(())
}

#[tokio::test]
async fn an_older_box_says_so_and_keeps_the_command_for_its_logs() -> TestResult {
    let mut app = with_box_logs(140, 30).await;
    let effects = select(&mut app, Selected::unit("acme@1 @hetzner", "web"));
    let (generation, _) = follows(&effects).pop().ok_or("no follow")?;
    app.update(Msg::StreamError {
        generation,
        error: devlanes_tui::ApiError::Rpc(devlanes_proto::RpcError::new(
            "box_logs_unsupported",
            json!({"host": "hetzner", "version": "0.0.1", "label": "devlanes 0.0.1",
                   "message": "hetzner runs devlanes 0.0.1, which cannot send logs here. Update devlanes on hetzner."}),
            4,
        )),
    });
    let text = screen_text(&draw(&app)?);
    assert!(text.contains("which cannot send logs here"), "{text}");
    assert!(
        text.contains("Logs on hetzner: ssh hetzner, then devlanes logs acme@1:web"),
        "{text}"
    );
    assert!(app.errors.is_empty(), "the pane says it: {:?}", app.errors);
    Ok(())
}

#[tokio::test]
async fn actions_on_box_units_do_nothing_and_name_the_command_for_the_box() -> TestResult {
    let mut app = with_boxes(100, 24).await;
    select(&mut app, Selected::unit("acme@1 @hetzner", "web"));
    let cases = [
        (
            key(KeyCode::Char('s')),
            "s does not start it here.",
            "devlanes start acme@1:web",
        ),
        (
            key(KeyCode::Char('x')),
            "x does not stop it here.",
            "devlanes stop acme@1:web",
        ),
        (
            key(KeyCode::Char('r')),
            "r does not restart it here.",
            "devlanes restart acme@1:web",
        ),
        (
            shifted('S'),
            "S does not start the lane here.",
            "devlanes start --lane acme@1",
        ),
        (
            key(KeyCode::Char('p')),
            "p does not start the lane with profiles here.",
            "devlanes start --lane acme@1 --profile <name>",
        ),
        (
            shifted('C'),
            "C does not clean the lane here.",
            "devlanes lane clean acme@1",
        ),
        (
            key(KeyCode::Enter),
            "enter has nothing to type into here.",
            "devlanes attach acme@1:web",
        ),
        (
            key(KeyCode::Char('c')),
            "c has no output to select here.",
            "devlanes logs acme@1:web",
        ),
        (
            key(KeyCode::PageUp),
            "pgup has no output to scroll here.",
            "devlanes logs acme@1:web",
        ),
    ];
    for (msg, refused, command) in cases {
        let shown = format!("{msg:?}");
        let effects = app.update(msg);
        assert!(!acts(&effects), "{shown}: {effects:?}");
        assert!(app.dialog.is_none(), "{shown} opened a dialog");
        assert_eq!(
            notice(&app),
            "",
            "{shown}: the pane says it, the header not"
        );
        assert_eq!(
            refusal(&app),
            format!("{refused} On hetzner: ssh hetzner, then {command}"),
            "{shown}: the pane's first line"
        );
    }
    let text = screen_text(&draw(&app)?);
    assert!(
        text.contains("! pgup has no output to scroll here."),
        "{text}"
    );
    // A box task runs again on the box; the lane stops there.
    select(&mut app, Selected::unit("acme@1 @hetzner", "migrate"));
    app.update(key(KeyCode::Char('r')));
    assert_eq!(
        refusal(&app),
        "r does not run it again here. On hetzner: ssh hetzner, then devlanes run migrate \
         --lane acme@1"
    );
    select(&mut app, Selected::lane("acme@1 @hetzner"));
    let effects = app.update(key(KeyCode::Char('x')));
    assert!(!acts(&effects), "{effects:?}");
    assert_eq!(
        refusal(&app),
        "x does not stop the lane here. On hetzner: ssh hetzner, then devlanes stop --lane \
         acme@1"
    );
    // The line goes when a notice would.
    for _ in 0..10 {
        app.update(Msg::Tick);
    }
    assert!(app.refusal.is_none() && app.notice.is_none());
    // Moving, folding and the filter still work.
    app.update(key(KeyCode::Char('j')));
    assert_ne!(app.selected_id(), Some(&RowId::WholeLane));
    Ok(())
}

#[tokio::test]
async fn quitting_never_offers_to_stop_a_boxs_lanes() {
    let mut app = with_boxes(100, 24).await;
    select(&mut app, Selected::unit("acme@1 @hetzner", "web"));
    app.update(key(KeyCode::Char('q')));
    // The tab's running lanes are this machine's acme@0 and hetzner's.
    match &app.dialog {
        Some(Dialog::Quit(dialog)) => assert_eq!(dialog.lanes, ["acme@0"]),
        other => panic!("expected the quit dialog: {other:?}"),
    }
}

#[tokio::test]
async fn the_monitor_leaves_box_units_out() {
    let app = with_boxes(100, 24).await;
    let rows = format!("{:?}", app.monitor_rows());
    assert!(!rows.contains("@hetzner"), "{rows}");
}

#[tokio::test]
async fn the_boxes_view_shows_links_errors_fixes_and_warnings() -> TestResult {
    let mut app = with_boxes(100, 30).await;
    let effects = app.update(shifted('B'));
    assert_eq!(app.view, View::Boxes);
    assert!(
        effects.iter().any(|e| matches!(e, Effect::FetchBoxes)),
        "opening the view fetches host.list: {effects:?}"
    );
    app.update(Msg::Boxes(Ok(hosts())));
    let text = screen_text(&draw(&app)?);
    for expected in [
        "Boxes · 2 issues",
        "devbox   command  needs sign-in  Permission denied (publickey)",
        "connected since 2026-10-14 ",
        "24101 worker  used here by postgres (pid 812)",
        "proxy on 443 · ports.range 24000-24999",
        "the box runs devlanes 0.0.1",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert_screen!("boxes_view", draw(&app)?.backend());
    // The detail follows the selection.
    app.update(key(KeyCode::Char('j')));
    let text = screen_text(&draw(&app)?);
    assert!(
        text.contains("error     Permission denied (publickey)."),
        "{text}"
    );
    assert!(!text.contains('`'), "backticks stripped: {text}");
    // B again, or esc, goes back.
    app.update(shifted('B'));
    assert_eq!(app.view, View::Project);
    app.update(shifted('B'));
    assert_eq!(app.view, View::Boxes);
    app.update(key(KeyCode::Esc));
    assert_eq!(app.view, View::Project);
    Ok(())
}

#[tokio::test]
async fn the_boxes_view_says_what_connecting_does_without_boxes() -> TestResult {
    let api = FakeApi::with_lanes(mixed_lanes());
    let (mut app, _) = loaded(&api, 100, 24).await;
    app.update(shifted('B'));
    let text = screen_text(&draw(&app)?);
    assert!(text.contains("no boxes yet"), "{text}");
    assert!(
        text.contains("n   connect to a box with a pairing code, its SSH name or a command"),
        "{text}"
    );
    assert!(
        text.contains("No other machine connects here yet. Press p for a pairing code."),
        "{text}"
    );
    Ok(())
}

#[tokio::test]
async fn a_box_the_restore_could_not_reopen_shows_as_failed_with_its_error() -> TestResult {
    let api = FakeApi::with_lanes(mixed_lanes());
    let (mut app, _) = loaded(&api, 100, 30).await;
    app.update(shifted('B'));
    // What `host.list` lists for a remembered box whose command left the
    // user config before the daemon restarted.
    app.update(Msg::Boxes(Ok(json!({"items": [{
        "host": "devbox", "transport": "command", "address": "devbox",
        "daemon_version": "devlanes 0.0.1", "last_connected_ms": 1_792_000_000_000u64,
        "state": "failed",
        "error": "the user config no longer has remote.boxes.devbox.command for box devbox. \
                  Add it back and run `devlanes remote connect devbox`, or run \
                  `devlanes remote disconnect devbox`",
    }]}))));
    let text = screen_text(&draw(&app)?);
    for expected in [
        "Boxes · 1 issue",
        "devbox  command  failed",
        "state     failed",
        "remote.boxes.devbox.command",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert_eq!(
        app.projects(),
        ["acme", "shop"],
        "no box project without a link"
    );
    Ok(())
}

/// A box's row keeps the first sentence of its error, without backticks,
/// in the words of this release and in those of an older box.
#[tokio::test]
async fn a_box_row_shows_the_first_sentence_of_its_error() -> TestResult {
    let api = FakeApi::with_lanes(mixed_lanes());
    let (mut app, _) = loaded(&api, 200, 30).await;
    app.update(shifted('B'));
    let unreachable = "the box is not reachable (timed out)";
    let pairing = "the box no longer accepts this machine's pairing and needs a new short";
    for (state, error, shown, cut) in [
        (
            "failed",
            "the box is not reachable (timed out). Check that its devlanes daemon is running",
            unreachable,
            Some("Check"),
        ),
        (
            "failed",
            "the box is not reachable (timed out); check that its devlanes daemon is running",
            &format!("{unreachable}; check that its devlanes daemon is running"),
            None,
        ),
        (
            "failed",
            "the command for devbox exited with code 127: sh: devlanes: not found. Check that devlanes is installed on devbox",
            "the command for devbox exited with code 127: sh: devlanes: not found",
            Some("Check"),
        ),
        (
            "failed",
            "the command for devbox exited with exit status: 127: sh: devlanes: not found. Check that devlanes is installed on devbox",
            "the command for devbox exited with exit status: 127: sh: devlanes: not found",
            Some("Check"),
        ),
        (
            "needs_pairing",
            "the box no longer accepts this machine's pairing and needs a new short pairing code from `devlanes daemon pair --short` on the box",
            &format!("{pairing} pairing code from devlanes daemon pair --short on the box"),
            None,
        ),
        (
            "needs_pairing",
            "the box no longer accepts this machine's pairing and needs a new short code from `devlanes daemon pair --short` on the box",
            &format!("{pairing} code from devlanes daemon pair --short on the box"),
            None,
        ),
        (
            "needs_pairing",
            "the box revoked this machine's pairing. Run `devlanes daemon pair --short` on the box for a new short pairing code",
            "the box revoked this machine's pairing",
            Some("Run"),
        ),
        (
            "needs_pairing",
            "the box revoked this machine's pairing and needs a new short code from `devlanes daemon pair --short` on the box",
            "the box revoked this machine's pairing and needs a new short code from devlanes daemon pair --short on the box",
            None,
        ),
        (
            "needs_pairing",
            "the box needs a short pairing code from `devlanes daemon pair --short` on the box",
            "the box needs a short pairing code from devlanes daemon pair --short on the box",
            None,
        ),
    ] {
        app.update(Msg::Boxes(Ok(json!({"items": [{
            "host": "devbox", "transport": "command", "address": "devbox",
            "daemon_version": "devlanes 0.0.1", "last_connected_ms": null,
            "state": state, "error": error,
        }]}))));
        let text = screen_text(&draw(&app)?);
        let row = text
            .lines()
            .find(|line| line.contains("devbox  command"))
            .ok_or("no row")?;
        assert!(row.contains(shown), "{error}: {row}");
        assert!(!row.contains('`'), "{error}: {row}");
        if let Some(cut) = cut {
            assert!(!row.contains(cut), "{error}: {row}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn sections_and_containers_of_a_box_lane_show_their_details() -> TestResult {
    let mut app = with_boxes(100, 24).await;
    let effects = select(
        &mut app,
        Selected {
            lane: "acme@1 @hetzner".into(),
            row: RowId::Section(Section::Services),
        },
    );
    assert!(!acts(&effects), "{effects:?}");
    let text = screen_text(&draw(&app)?);
    assert!(text.contains("name    state     url"), "{text}");
    assert!(text.contains("https://web.acme1.localhost"), "{text}");
    assert!(!text.contains("memory"), "no metrics for box units: {text}");
    // Enter folds a section of a box lane as of any lane.
    app.update(key(KeyCode::Enter));
    assert!(
        app.rows()
            .iter()
            .any(|row| row.id == RowId::Section(Section::Services) && row.folded == Some(true))
    );
    let effects = select(
        &mut app,
        Selected {
            lane: "acme@1 @hetzner".into(),
            row: RowId::Container("db".into()),
        },
    );
    assert!(
        !acts(&effects),
        "no docker logs for a box container: {effects:?}"
    );
    let text = screen_text(&draw(&app)?);
    assert!(
        text.contains("binding") && text.contains("access denied"),
        "a failed bind shows the daemon's words: {text}"
    );
    assert!(!text.contains("in use here"), "{text}");
    assert!(
        text.contains("Status on hetzner: ssh hetzner, then devlanes status"),
        "{text}"
    );
    app.update(key(KeyCode::Char('s')));
    assert!(
        refusal(&app).ends_with("devlanes start --lane acme@1"),
        "{}",
        refusal(&app)
    );
    Ok(())
}

#[tokio::test]
async fn a_port_bound_on_ipv6_alone_opens_there() -> TestResult {
    let mut boxes = hosts();
    boxes["items"][0]["ports"][0]["addresses"] = json!(["::1"]);
    let api = FakeApi::with_lanes(mixed_lanes());
    let (mut app, _) = loaded(&api, 100, 24).await;
    app.update(Msg::Boxes(Ok(boxes)));
    select(&mut app, Selected::unit("acme@1 @hetzner", "web"));
    let text = screen_text(&draw(&app)?);
    assert!(text.contains("mirrored here (IPv6 only)"), "{text}");
    assert!(
        app.link_targets()
            .contains(&"http://[::1]:24100".to_owned()),
        "{:?}",
        app.link_targets()
    );
    Ok(())
}

#[tokio::test]
async fn a_click_in_a_box_units_pane_does_nothing() -> TestResult {
    let mut app = with_boxes(100, 24).await;
    select(&mut app, Selected::unit("acme@1 @hetzner", "web"));
    draw(&app)?;
    let pane = app.areas().ok_or("no layout")?.pane_inner;
    let at = |kind| {
        Msg::Mouse(MouseEvent {
            kind,
            column: pane.x + 2,
            row: pane.y + 2,
            modifiers: KeyModifiers::NONE,
        })
    };
    let mut effects = app.update(at(MouseEventKind::Down(MouseButton::Left)));
    effects.extend(app.update(at(MouseEventKind::Up(MouseButton::Left))));
    assert!(!acts(&effects), "{effects:?}");
    assert!(app.notice.is_none() && app.refusal.is_none());
    assert_eq!(app.focus, Focus::List);
    Ok(())
}

#[tokio::test]
async fn a_box_lane_that_goes_away_leaves_the_nearest_one_of_its_box() {
    // `user@host` box names hold an `@` of their own.
    let lane =
        |index: u32| json!({"key": {"project": "acme", "lane": index.to_string()}, "index": index});
    let listing = |indexes: &[u32]| {
        json!({"items": [{"host": "me@gpu", "state": "connected", "transport": "ssh",
            "registry": {"lanes": indexes.iter().map(|i| lane(*i)).collect::<Vec<_>>(), "units": []}}]})
    };
    let api = FakeApi::with_lanes(mixed_lanes());
    let (mut app, _) = loaded(&api, 100, 24).await;
    app.update(Msg::Boxes(Ok(listing(&[0, 3, 5]))));
    select(&mut app, Selected::lane("acme@3 @me@gpu"));
    app.update(Msg::Boxes(Ok(listing(&[0, 5]))));
    assert_eq!(
        app.selected.as_ref().map(|s| s.lane.as_str()),
        Some("acme@5 @me@gpu")
    );
}

#[tokio::test]
async fn remote_events_refetch_the_boxes_once_at_a_time() {
    let api = FakeApi::with_lanes(mixed_lanes());
    let (mut app, _) = loaded(&api, 100, 24).await;
    let changed = || {
        Msg::Event(devlanes_proto::Event {
            seq: 1,
            event: MIRROR_EVENT.into(),
            data: json!({"host": "hetzner"}),
        })
    };
    let fetches = |effects: &[Effect]| {
        effects
            .iter()
            .filter(|e| matches!(e, Effect::FetchBoxes))
            .count()
    };
    assert_eq!(fetches(&app.update(changed())), 1);
    // In flight: further events only ask for one more fetch, after this one.
    assert_eq!(fetches(&app.update(changed())), 0);
    let state = Msg::Event(devlanes_proto::Event {
        seq: 2,
        event: "remote.state".into(),
        data: json!({"host": "hetzner", "state": "reconnecting"}),
    });
    assert_eq!(fetches(&app.update(state)), 0);
    assert_eq!(fetches(&app.update(Msg::Boxes(Ok(hosts())))), 1);
    assert_eq!(fetches(&app.update(Msg::Boxes(Ok(hosts())))), 0);
    assert!(app.lane("acme@1 @hetzner").is_some());
    // A box that goes away takes its lanes, and the selection moves to the
    // nearest lane left in the project.
    select(&mut app, Selected::unit("acme@1 @hetzner", "web"));
    app.update(Msg::Boxes(Ok(json!({"items": []}))));
    assert_eq!(app.projects(), ["acme", "shop"]);
    assert_eq!(
        app.selected.as_ref().map(|s| s.lane.as_str()),
        Some("acme@1")
    );
}

#[tokio::test]
async fn a_project_only_boxes_run_gets_one_tab() {
    let listing = |host: &str| {
        json!({"host": host, "state": "connected", "transport": "ssh",
            "registry": {"lanes": [{"key": {"project": "billing", "lane": "0"}, "index": 0}], "units": []}})
    };
    let api = FakeApi::with_lanes(mixed_lanes());
    let (mut app, _) = loaded(&api, 100, 24).await;
    app.update(Msg::Boxes(Ok(
        json!({"items": [listing("fork-b"), listing("fork-a")]}),
    )));
    assert_eq!(app.projects(), ["acme", "shop", "billing"]);
    app.update(key(KeyCode::Tab));
    app.update(key(KeyCode::Tab));
    assert_eq!(app.project(), Some("billing"));
    // One number, the boxes by name.
    let lanes: Vec<&str> = app
        .project_lanes()
        .iter()
        .map(|lane| lane.reference.as_str())
        .collect();
    assert_eq!(lanes, ["billing@0 @fork-a", "billing@0 @fork-b"]);
}
