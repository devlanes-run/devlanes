//! Every daemon result shape in every text mode, from fixed fake responses.
//! Agent-mode output doubles as the examples agents learn from, so its wording is
//! part of the contract.

use clap::Parser;
use devlanes_cli::*;
use devlanes_proto::{Event, Method, RpcError};
use serde_json::{Value, json};

/// Runtime for `mode` with color off, so snapshots stay readable.
fn runtime(mode: OutputMode) -> Runtime {
    let cli = Cli::parse_from(["devlanes"]);
    Runtime::resolve(
        &cli,
        Signals {
            env_output: Some(mode.as_str().into()),
            stdout_tty: mode == OutputMode::Human,
            stdin_tty: mode == OutputMode::Human,
            no_color: true,
            ..Signals::default()
        },
    )
    .expect("runtime")
}

/// A unit summary in the shape a real daemon sends (captured from `start --json`
/// of the `two-services` fixture): the loopback URL first, then the proxied one
/// with the HTTPS listener's port; units without hosts have only the first.
pub(crate) fn unit(name: &str, state: &str) -> Value {
    let port = 20100 + name.len() as u16;
    let mut urls = vec![json!(format!("http://127.0.0.1:{port}"))];
    if name != "worker" {
        urls.push(json!(format!("https://{name}.acme2.localhost:8443")));
    }
    json!({
        "name": name, "lane": "acme@2", "state": state,
        "pid": if state == "idle" { Value::Null } else { json!(4100) },
        "exit_code": if state == "failed" { json!(1) } else { Value::Null },
        "ports": {"default": port},
        "urls": urls,
        "actor": {"kind": "human"},
        "reason": if state == "failed" {
            json!({"code": "exited", "data": {"code": 1, "signal": null}, "exit_code": 1})
        } else {
            Value::Null
        },
        "kind": "service",
        "autostart": true, "hidden": false, "tags": [], "color": "blue",
        "started_at_ms": if state == "idle" { Value::Null } else { json!(1_700_000_000_000_u64) },
        "cpu_percent": if state == "ready" { json!(4.5) } else { Value::Null },
        "memory_bytes": if state == "ready" { json!(150_000_000) } else { Value::Null },
    })
}

/// A start result: two ready services with URLs, two without, one failure, one skipped task.
pub(crate) fn start_result() -> Value {
    json!({
        "lane": "acme@2", "branch": "feat/billing",
        "started": ["acme@2:api", "acme@2:web", "acme@2:admin", "acme@2:worker", "acme@2:mailer"],
        "already_running": [], "whole_lane": true, "ready": false, "timed_out": false,
        "failures": [{
            "lane": "acme@2", "unit": "admin", "exit_code": 1,
            "log_tail": ["Error: Cannot find module './env'", "    at main.ts:3:1"], "reason": null,
        }],
        "skipped_tasks": ["seed"],
        "units": [unit("api", "ready"), unit("web", "ready"), unit("admin", "failed"),
                  unit("worker", "ready"), unit("mailer", "ready")],
    })
}

/// A `lane clean --dry-run` reply in the shape the daemon sends.
pub(crate) fn lane_clean_plan() -> Value {
    json!({
        "lane": "acme@4", "project": "acme", "index": 4, "branch": "chore/deps",
        "path": "/work/acme-deps", "worktree": "present",
        "running": [
            {"unit": "acme@4:api", "actor": {"kind": "agent", "agent_id": "codex", "session_id": "s1"}},
            {"unit": "acme@4:web", "actor": {"kind": "human"}},
        ],
        "tasks": [{"name": "drop-cache", "run": "redis-cli -n ${{ lane.index }} FLUSHDB"}],
        "teardown": [{"name": "database", "run": "dropdb acme_4", "container": "postgres"}],
        "hooks_skipped": null,
        "containers": [
            {"name": "devlanes-acme-lane4-redis", "kind": "container"},
            {"name": "acme-lane4-postgres-1", "kind": "compose"},
        ],
        "compose_project": "acme-lane4",
        "volumes": [
            {"name": "acme-lane4_pgdata", "bytes": 1_288_490_188_u64},
            {"name": "devlanes-acme-lane4-cache", "bytes": null},
        ],
        "infra_error": null,
        "data_dir": {"path": "/home/dev/.devlanes/data/acme/7", "bytes": 325_058_560_u64},
        "logs_bytes": 12_345,
        "ports": {"start": 20040, "size": 10},
        "history": true,
    })
}

/// A lane summary.
pub(crate) fn lane(index: Option<u32>, branch: &str, state: &str, units: Vec<Value>) -> Value {
    json!({
        "reference": index.map_or("acme@spike".into(), |i| format!("acme@{i}")),
        "project": "acme", "index": index, "branch": branch,
        "path": format!("/work/acme-lanes/{}", branch.replace('/', "-")),
        "state": state, "config_changed": false, "units": units, "profile": null,
        "moves_to": null,
        "domain": index.map(|i| if i == 0 { "acme.localhost".to_owned() } else { format!("acme{i}.localhost") }),
        "port_block": index.map(|i| [20000 + i * 100, 20099 + i * 100]),
        "reason": null, "needs_env": false, "containers": [],
    })
}

/// A log page.
fn lines(unit: &str, texts: &[&str]) -> Vec<Value> {
    texts
        .iter()
        .enumerate()
        .map(|(seq, text)| json!({"unit": unit, "seq": seq + 1, "timestamp_ms": 1000 + seq, "text": text, "level": null}))
        .collect()
}

/// Fixed daemon answers, one per command shape.
fn fixtures() -> Vec<(&'static str, Method, Value)> {
    let queued_reason = json!({"code": "queued", "exit_code": 0, "data": {
        "position": 6, "queued": 40, "in_flight": 4, "window": 4, "hold": "window_full", "cpu_percent": 93.2,
    }});
    let mut queued_unit = unit("search", "queued");
    queued_unit["reason"] = queued_reason.clone();
    let mut status_lane = lane(
        Some(2),
        "feat/billing",
        "failed",
        vec![
            unit("api", "ready"),
            unit("admin", "failed"),
            unit("worker", "idle"),
            queued_unit.clone(),
        ],
    );
    status_lane["units"][1]["reason"] =
        json!({"code": "exited", "data": {"code": 1, "signal": null}, "exit_code": 1});
    let mut start_queued = start_result();
    start_queued["timed_out"] = json!(true);
    start_queued["units"]
        .as_array_mut()
        .expect("units")
        .push(queued_unit);
    let mut moved = lane(Some(3), "fix/login", "idle", vec![unit("api", "idle")]);
    moved["moves_to"] = json!(0);
    moved["config_changed"] = json!(true);
    let mut env_lane = lane(Some(4), "feat/search", "idle", vec![]);
    env_lane["needs_env"] = json!(true);
    let mut unassigned = lane(None, "spike/xyz", "unassigned", vec![]);
    unassigned["reason"] =
        json!({"code": "unassigned", "data": {"reason": "pool_exhausted"}, "exit_code": 1});
    let mut missing = lane(Some(5), "old/branch", "idle", vec![]);
    missing["reason"] =
        json!({"code": "worktree_missing", "data": {"path": "/work/gone"}, "exit_code": 1});
    let page = |items: Vec<Value>| json!({"items": items, "truncated": false, "next_cursor": null});
    // Idle lanes print their age; whole minutes plus a margin keep snapshots stable.
    let now = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis(),
    )
    .expect("milliseconds fit u64");
    vec![
        ("start", Method::Start, start_result()),
        ("start_queued", Method::Start, start_queued),
        // `--timeout` hit while web still starts: nothing failed.
        (
            "start_timed_out",
            Method::Start,
            json!({
                "lane": "acme@2", "branch": "feat/billing", "started": ["acme@2:api", "acme@2:web"],
                "already_running": [], "whole_lane": true, "ready": false, "timed_out": true,
                "failures": [], "skipped_tasks": [],
                "units": [unit("api", "ready"), unit("web", "starting")],
            }),
        ),
        // `start bg` while bg is a previous daemon's orphan: refused, nothing ran.
        (
            "start_refused_orphan",
            Method::Start,
            json!({
                "lane": "acme@0", "branch": "main", "started": [], "already_running": [],
                "whole_lane": false, "ready": false, "timed_out": false, "skipped_tasks": [],
                "failures": [{"lane": "acme@0", "unit": "bg", "exit_code": null, "log_tail": [],
                    "reason": {"code": "unit_orphaned", "exit_code": 1, "data": {
                        "unit": "bg", "lane": "acme@0", "pid": 4242, "started_at_ms": 1, "orphaned_since_ms": 2,
                        "command": "devlanes stop bg --lane acme@0"}}}],
                "units": [],
            }),
        ),
        ("start_warnings", Method::Start, {
            let mut ready = start_result();
            ready["ready"] = json!(true);
            ready["failures"] = json!([]);
            ready["skipped_tasks"] = json!([]);
            ready["units"][2] = unit("admin", "ready");
            ready["warnings"] = json!([
                {"code": "host_outside_ca", "data": {"lane": "acme@2", "unit": "api", "host": "api.example.com",
                 "permitted": ["localhost", "test"], "suggestion": "api.acme.test"}},
                {"code": "memory_baseline", "data": {"peak_memory_bytes": 8_589_934_592_u64,
                 "available_memory_bytes": 4_294_967_296_u64, "units": []}},
                {"code": "lanes_to_resume", "data": {"lanes": ["acme@1", "acme@3"], "others": 4}},
            ]);
            ready
        }),
        (
            "restart_ready",
            Method::Restart,
            json!({
                "lane": "acme@2", "branch": "feat/billing", "started": ["acme@2:api"],
                "already_running": [], "whole_lane": false, "ready": true, "timed_out": false,
                "failures": [], "skipped_tasks": [], "units": [unit("api", "ready")],
            }),
        ),
        // `reload` after the file dropped worker and changed api: worker stopped,
        // api restarted.
        (
            "reload_units_removed",
            Method::Reload,
            json!({
                "lane": "acme@2", "branch": "feat/billing", "started": ["acme@2:api"],
                "already_running": [], "whole_lane": false, "ready": true, "timed_out": false,
                "failures": [], "skipped_tasks": [], "units": [unit("api", "ready")],
                "warnings": [{"code": "units_removed", "data": {"lane": "acme@2", "units": ["worker"],
                    "message": "stopped worker, which the project file no longer has"}}],
            }),
        ),
        // Nothing to apply: one ok line, no warning and no `nothing to start`.
        (
            "reload_nothing",
            Method::Reload,
            json!({
                "lane": "acme@2", "started": [], "already_running": [], "whole_lane": false,
                "ready": true, "timed_out": false, "failures": [], "skipped_tasks": [], "units": [],
                "warnings": [{"code": "nothing_to_reload", "data": {"lane": "acme@2",
                    "message": "acme@2 already runs what its project file says"}}],
            }),
        ),
        // `reload web` when web has no change.
        (
            "reload_nothing_for_units",
            Method::Reload,
            json!({
                "lane": "acme@2", "started": [], "already_running": [], "whole_lane": false,
                "ready": true, "timed_out": false, "failures": [], "skipped_tasks": [], "units": [],
                "warnings": [{"code": "nothing_to_reload", "data": {"lane": "acme@2", "units": ["web"],
                    "message": "acme@2 already runs what its project file says"}}],
            }),
        ),
        // Infra changed, so the reload restarted the whole lane.
        (
            "reload_restarted_lane",
            Method::Reload,
            json!({
                "lane": "acme@2", "branch": "feat/billing", "started": ["acme@2:api", "acme@2:web"],
                "already_running": [], "whole_lane": true, "ready": true, "timed_out": false,
                "failures": [], "skipped_tasks": [],
                "units": [unit("api", "ready"), unit("web", "ready")],
                "warnings": [{"code": "exec_stopped", "data": {"lane": "acme@2", "units": ["docs"],
                    "message": "stopped exec units docs; a whole-lane restart does not run them again"}},
                    {"code": "reload_restarted_lane", "data": {"lane": "acme@2",
                    "message": "infra or ports changed, so the whole lane restarted"}}],
            }),
        ),
        (
            "resume",
            Method::Resume,
            page(vec![
                json!({
                    "lane": "acme@0", "branch": "main", "started": ["acme@0:api"], "already_running": [],
                    "whole_lane": true, "ready": true, "timed_out": false, "failures": [],
                    "skipped_tasks": [], "units": [unit("api", "ready")],
                }),
                json!({"lane": "acme@3", "error": {"code": "docker_unavailable", "data": {"message": "no Docker engine is reachable"}, "exit_code": 1}}),
            ]),
        ),
        (
            "stop",
            Method::Stop,
            page(vec![unit("api", "stopped"), unit("web", "exited")]),
        ),
        // `stop --mine` in acme while the session's units also run in shop.
        ("stop_mine_elsewhere", Method::Stop, {
            let mut stopped = page(vec![unit("api", "stopped")]);
            stopped["warnings"] = json!([{"code": "mine_elsewhere",
                "data": {"lanes": ["shop@0"], "projects": ["shop"]}}]);
            stopped
        }),
        (
            "status",
            Method::Status,
            page(vec![
                lane(
                    Some(0),
                    "main",
                    "running",
                    vec![unit("api", "ready"), unit("web", "ready")],
                ),
                status_lane.clone(),
                moved,
                env_lane,
                missing,
                unassigned,
            ]),
        ),
        ("status_one_lane", Method::Status, page(vec![status_lane])),
        // The file changed api, dropped worker and added mailer since the lane started.
        ("status_drift", Method::Status, {
            let mut api = unit("api", "ready");
            api["drift"] = json!({"kind": "changed", "fields": ["run", "env API_URL"]});
            let mut worker = unit("worker", "ready");
            worker["drift"] = json!({"kind": "removed"});
            let mut mailer = unit("mailer", "idle");
            mailer["drift"] = json!({"kind": "added"});
            let mut drifted = lane(
                Some(2),
                "feat/billing",
                "running",
                vec![api, unit("web", "ready"), worker, mailer],
            );
            drifted["config_changed"] = json!(true);
            page(vec![drifted])
        }),
        // Only the infra changed (reload restarts the lane), and a file that no longer
        // loads: `config changed` without a command, since a reload would refuse.
        ("status_drift_lane_only", Method::Status, {
            let mut infra = lane(
                Some(2),
                "feat/billing",
                "running",
                vec![unit("api", "ready")],
            );
            infra["config_changed"] = json!(true);
            infra["infra_changed"] = json!(true);
            let mut broken = lane(Some(3), "fix/login", "running", vec![unit("api", "ready")]);
            broken["config_changed"] = json!(true);
            page(vec![infra, broken])
        }),
        // An `infra.external` entry: no process, its own state word.
        ("status_external", Method::Status, {
            let mut pgadmin = unit("pgadmin", "external");
            pgadmin["kind"] = json!("external");
            pgadmin["role"] = json!("external");
            pgadmin["pid"] = Value::Null;
            pgadmin["started_at_ms"] = Value::Null;
            pgadmin["ports"] = json!({"default": 5050});
            pgadmin["urls"] = json!([
                "http://127.0.0.1:5050",
                "https://pgadmin.acme2.localhost:8443"
            ]);
            page(vec![lane(
                Some(2),
                "feat/billing",
                "running",
                vec![unit("api", "ready"), pgadmin],
            )])
        }),
        ("status_exec", Method::Status, {
            let mut docs = unit("docs", "running");
            docs["kind"] = json!("exec");
            docs["cpu_percent"] = json!(4.5);
            docs["memory_bytes"] = json!(150_000_000);
            docs["urls"] = json!([]);
            docs["ports"] = json!({});
            page(vec![lane(
                Some(2),
                "feat/billing",
                "running",
                vec![unit("api", "ready"), docs],
            )])
        }),
        // An idle lane keeps `state`; `power` adds the level and since when.
        ("status_idle", Method::Status, {
            let idle = |level: &str, minutes: u64| {
                let mut api = unit("api", "ready");
                api["power"] = json!(level);
                let mut worker = unit("worker", "ready");
                worker["power"] = json!(level);
                worker["ready_check"] = json!("started");
                (
                    vec![api, worker],
                    json!({"level": level, "since_ms": now - minutes * 60_000 - 5_000,
                           "last_activity_ms": now - (minutes + 5) * 60_000, "last_activity": "proxy"}),
                )
            };
            let (units, power) = idle("frozen", 12);
            let mut frozen = lane(Some(0), "main", "running", units);
            frozen["power"] = power;
            let (units, power) = idle("throttled", 3);
            let mut throttled = lane(Some(2), "feat/billing", "running", units);
            throttled["power"] = power;
            page(vec![
                frozen,
                throttled,
                lane(Some(3), "fix/login", "running", vec![unit("api", "ready")]),
            ])
        }),
        ("status_one_frozen_lane", Method::Status, {
            let mut api = unit("api", "ready");
            api["power"] = json!("frozen");
            let mut frozen = lane(Some(0), "main", "running", vec![api]);
            frozen["power"] = json!({"level": "frozen", "since_ms": now - 30 * 60_000 - 5_000});
            page(vec![frozen])
        }),
        (
            "debug_freeze",
            Method::DebugFreeze,
            json!({"lane": "acme@2", "level": "frozen"}),
        ),
        (
            "debug_thaw",
            Method::DebugThaw,
            json!({"lane": "acme@2", "thawed": true}),
        ),
        (
            "debug_thaw_not_idle",
            Method::DebugThaw,
            json!({"lane": "acme@2", "thawed": false}),
        ),
        (
            "events_idle",
            Method::Subscribe,
            page(vec![
                json!({"seq": 1, "event": "lane.idle", "data": {"lane": "acme@2", "level": "throttled"}}),
                json!({"seq": 2, "event": "lane.idle", "data": {"lane": "acme@2", "level": "frozen"}}),
                json!({"seq": 3, "event": "lane.thawed", "data": {"lane": "acme@2", "from": "frozen", "activity": "proxy"}}),
                json!({"seq": 4, "event": "lane.idle_failed", "data": {"lane": "acme@0", "level": "frozen",
                    "code": "freeze_failed", "message": "api: operation not permitted"}}),
                json!({"seq": 5, "event": "unit.changed", "data": {"unit": {"name": "api", "lane": "acme@2", "state": "ready", "power": "frozen"}}}),
                json!({"seq": 6, "event": "lane.thawed", "data": {"lane": "acme@0", "from": "throttled", "activity": "stop"}}),
                json!({"seq": 7, "event": "lane.idle_failed", "data": {"lane": "acme@2", "level": "normal",
                    "code": "thaw_failed", "message": "api: no such process"}}),
            ]),
        ),
        ("status_lane_warnings", Method::Status, {
            let mut warned = lane(
                Some(2),
                "feat/billing",
                "running",
                vec![unit("api", "ready")],
            );
            warned["warnings"] = json!([
                {"code": "ports_pending", "data": {"lane": "acme@2", "message": "the edited config needs a different port block"}},
                {"code": "host_conflict", "data": {"host": "api.acme.localhost", "lane": "acme@0", "other": "acme@2",
                 "message": "api.acme.localhost is routed by acme@0 and acme@2; acme@0 keeps it because it has running units"}},
            ]);
            page(vec![
                lane(Some(0), "main", "running", vec![unit("api", "ready")]),
                warned,
            ])
        }),
        (
            "lane_new",
            Method::LaneNew,
            json!({"lane": lane(Some(6), "feat/checkout", "idle", vec![]), "folder": "/src/acme/web"}),
        ),
        (
            "lane_clean",
            Method::LaneClean,
            json!({
                "lane": "acme@2", "stopped": ["api", "web"],
                // `drop-db` from a daemon before `state`; `archive` ran past its own timeout.
                "tasks": [
                    {"task": "drop-db", "exit_code": 0},
                    {"task": "archive", "exit_code": null, "state": "failed",
                     "reason": {"code": "task_timeout", "data": {"timeout_ms": 60_000}, "exit_code": 1}},
                ],
                // `vhost` from a daemon before `state`; `dns` ran past its own timeout.
                "teardown": [
                    {"entry": "vhost", "exit_code": 3, "ignored": false},
                    {"entry": "dns", "exit_code": null, "state": "failed", "ignored": false,
                     "reason": {"code": "task_timeout", "data": {"timeout_ms": 30_000}, "exit_code": 1}},
                ],
                "infra": {"compose": "acme-2"},
            }),
        ),
        // The last lane of a Compose project without the Docker CLI.
        (
            "lane_clean_docker_unavailable",
            Method::LaneClean,
            json!({
                "lane": "acme@0", "stopped": [], "tasks": [], "teardown": [], "infra": null,
                "shared_infra": {"skipped": "docker_unavailable", "message": "no Docker engine is reachable"},
            }),
        ),
        ("lane_clean_plan", Method::LaneCleanPlan, lane_clean_plan()),
        // A gone worktree runs no hooks, and Docker did not answer.
        ("lane_clean_plan_missing", Method::LaneCleanPlan, {
            let mut plan = lane_clean_plan();
            plan["worktree"] = json!("missing");
            plan["running"] = json!([]);
            plan["tasks"] = json!([]);
            plan["teardown"] = json!([]);
            plan["hooks_skipped"] = json!("worktree_missing");
            plan["containers"] = json!([]);
            plan["compose_project"] = Value::Null;
            plan["volumes"] = json!([]);
            plan["infra_error"] = json!("no Docker engine is reachable");
            plan["data_dir"]["bytes"] = Value::Null;
            plan["logs_bytes"] = Value::Null;
            plan
        }),
        (
            "lane_gc",
            Method::LaneGc,
            json!({
                "cleaned": ["acme@5"], "offsets_removed": 3,
                "shared_infra": {"acme@5": {"compose": "acme", "containers": ["acme-postgres-1"]}},
            }),
        ),
        (
            "lane_gc_kept",
            Method::LaneGc,
            json!({"cleaned": [], "kept_running": ["acme@3", "acme@4"], "offsets_removed": 0}),
        ),
        ("exec", Method::Exec, {
            let mut exec = unit("probe", "running");
            exec["kind"] = json!("exec");
            exec["urls"] = json!([]);
            exec["ports"] = json!({});
            exec["left_out"] = json!([{"key": "DATABASE_URL", "infra": "postgres"}]);
            exec
        }),
        (
            "wait_ready",
            Method::Wait,
            json!({"lane": "acme@2", "unit": "api", "state": "ready", "ready": true}),
        ),
        // A task or exec command that exited 0 on its own.
        (
            "wait_exited",
            Method::Wait,
            json!({"lane": "acme@2", "unit": "job", "state": "exited", "ready": true, "exit_code": 0}),
        ),
        (
            "wait_failed",
            Method::Wait,
            json!({
                "lane": "acme@2", "unit": "admin", "state": "failed", "ready": false, "failed": ["admin"],
                "reason": {"code": "exited", "data": {"code": 1}, "exit_code": 1}, "exit_code": 1,
                "log_tail": ["Error: Cannot find module './env'"],
            }),
        ),
        (
            "wait_idle",
            Method::Wait,
            json!({"lane": "acme@2", "unit": null, "state": "idle", "ready": false}),
        ),
        (
            "errors",
            Method::Errors,
            page(vec![
                json!({"lane": "acme@2", "unit": "api", "state": "ready", "exit_code": null, "crashes": 2,
                   "reason": null, "error_lines": ["warn: slow query"], "port_conflicts": []}),
                json!({"lane": "acme@2", "unit": "admin", "state": "failed", "exit_code": 1, "crashes": 1,
                   "reason": {"code": "exited", "data": {"code": 1}, "exit_code": 1},
                   "error_lines": ["Error: Cannot find module './env'"],
                   "port_conflicts": [{"port": 20102, "pid": 911}]}),
            ]),
        ),
        ("errors_none", Method::Errors, page(vec![])),
        (
            "why",
            Method::Why,
            json!({
                "lane": "acme@2", "unit": "admin", "state": "idle",
                "reasons": [
                    {"code": "not_in_profile", "data": {"profile": "e2e"}},
                    {"code": "needs_env", "data": {"lane": "acme@2"}},
                    {"code": "config_error", "data": {"message": "unknown field", "file": "devlanes.yaml", "line": 4, "column": 3}},
                    {"code": "port_in_use", "data": {"port": 20102, "pid": 911}},
                    {"code": "waiting_after_services", "data": {}},
                    {"code": "ready_timeout", "data": {}},
                    {"code": "ready_log_failed", "data": {"check": "log", "message": "the log writer stopped"}},
                    {"code": "exited", "data": {"code": 1, "signal": null}},
                    {"code": "stopped", "data": {"exit_code": 0, "signal": null, "requested": true}},
                    {"code": "autostart_off", "data": {}},
                    {"code": "unassigned", "data": {"reason": "lanes_max", "max": 4}},
                    {"code": "no_config", "data": {}},
                    {"code": "sudo_denied", "data": {"hosts": ["admin.acme2.localhost"], "message": "sudo said no"}},
                {"code": "queued", "data": queued_reason["data"].clone()},
                ],
            }),
        ),
        (
            "env",
            Method::Env,
            json!({"lane": "acme@2", "unit": "api", "env": {"PORT": "20101", "DATABASE_URL": "postgres://localhost:20110/acme", "MULTI": "a\nb"}}),
        ),
        (
            "env_explain",
            Method::Env,
            json!({"lane": "acme@2", "unit": "api", "items": [
            {"key": "PORT", "value": "20101", "layer": "devlanes"},
            {"key": "API_TOKEN", "value": "[redacted]", "layer": "global"},
            {"key": "NODE_ENV", "value": "development", "layer": "service"},
        ], "notes": ["npm: pnpm 10.4.1 (packageManager in package.json)"], "truncated": false, "next_cursor": null}),
        ),
        // The lane's env while a container is stopped, and while Docker is not
        // running: a value that reads one waits.
        (
            "env_left_out",
            Method::Env,
            json!({"lane": "acme@2", "env": {"DEVLANES": "1", "GREETING": "hi"},
                   "left_out": [{"key": "DATABASE_URL", "infra": "postgres"},
                                {"key": "REDIS_URL", "infra": "redis", "reason": "engine_not_running"}]}),
        ),
        (
            "url",
            Method::Url,
            json!({"lane": "acme@2", "unit": "web", "url": "https://web.acme2.localhost", "urls": ["http://127.0.0.1:20101", "https://web.acme2.localhost"]}),
        ),
        (
            "url_clients",
            Method::Url,
            json!({"lane": "acme@2", "unit": "web", "url": "https://web.acme2.localhost:8443",
            "urls": ["http://127.0.0.1:20101", "https://web.acme2.localhost:8443"],
            "clients": [
                {"client": "laptop", "id": "0123abcd", "alias": "hetzner", "url": "https://web.acme2.localhost", "reachable": true, "reason": null},
                {"client": "desktop", "id": "4567ef01", "alias": "hetzner", "url": null, "reachable": false,
                 "reason": "port 20101 is in use there by postgres (pid 812)"},
            ]}),
        ),
        (
            "hosts_clients",
            Method::Hosts,
            json!({
                "items": [
                    {"host": "api.acme2.localhost", "project": "acme", "lane": "acme@2", "unit": "api", "port": 20101, "fallback": false, "state": "ready",
                     "clients": [{"client": "laptop", "url": "https://api.acme2.localhost:9443", "reachable": true, "reason": null}]},
                    {"host": "web.acme2.localhost", "project": "acme", "lane": "acme@2", "unit": "web", "port": 20100, "fallback": false, "state": "ready",
                     "clients": [{"client": "laptop", "url": null, "reachable": false, "reason": "the lane is not mirrored there"}]},
                ],
                "proxy": {"https": {"bound": true, "port": 443, "fallback_reason": null}},
                "truncated": false, "next_cursor": null,
            }),
        ),
        (
            "hosts",
            Method::Hosts,
            json!({
                "items": [
                    {"host": "api.acme2.localhost", "project": "acme", "lane": "acme@2", "unit": "api", "port": 20101, "fallback": false, "state": "ready"},
                    {"host": "acme2.localhost", "project": "acme", "lane": "acme@2", "unit": "web", "port": 20100, "fallback": true, "state": "idle"},
                ],
                "proxy": {"http": {"bound": true, "port": 80, "fallback_reason": null},
                          "https": {"bound": true, "port": 8443, "fallback_reason": "port 443 needs root"}},
                "truncated": false, "next_cursor": null,
            }),
        ),
        (
            "hosts_warnings",
            Method::Hosts,
            json!({
                "items": [
                    {"host": "api.acme.localhost", "project": "acme", "lane": "acme@0", "unit": "api", "port": 20001, "fallback": false, "state": "ready"},
                ],
                "proxy": {"http": {"bound": true, "port": 80, "fallback_reason": null}},
                "warnings": [
                    {"code": "host_conflict", "data": {"host": "api.acme.localhost", "lane": "acme@0", "other": "acme@2",
                     "message": "api.acme.localhost is routed by acme@0 and acme@2; acme@0 keeps it because it comes first by project and lane index"}},
                    {"code": "host_rejected", "data": {"lane": "acme@2", "unit": "web", "host": "web_app.localhost",
                     "message": "`web_app.localhost` contains `_`, which DNS names cannot; the route is left out"}},
                ],
                "truncated": false, "next_cursor": null,
            }),
        ),
        (
            "logs",
            Method::Logs,
            page(lines("api", &["listening on :20101", "GET / 200"])),
        ),
        (
            "logs_merged",
            Method::Logs,
            page({
                let mut merged = lines("api", &["GET / 200"]);
                merged.extend(lines("web", &["compiled in 120ms"]));
                merged
            }),
        ),
        (
            "logs_all",
            Method::Logs,
            json!({"lane": "acme@2", "units": [
                {"unit": "api", "lines": lines("api", &["listening on :20101"]), "truncated": false},
                {"unit": "web", "lines": lines("web", &["compiled", "compiled"]), "truncated": true},
            ]}),
        ),
        (
            "run_ok",
            Method::Run,
            json!({"task": "migrate", "lane": "acme@2", "unit": "migrate", "interactive": false, "exit_code": 0, "state": "exited"}),
        ),
        (
            "run_failed",
            Method::Run,
            json!({"task": "test", "lane": "acme@2", "unit": "test", "interactive": false, "exit_code": 2, "state": "failed"}),
        ),
        (
            "run_detached",
            Method::Run,
            json!({"task": "seed", "lane": "acme@2", "unit": "seed", "interactive": false, "detached": true}),
        ),
        (
            "run_interactive",
            Method::Run,
            json!({"task": "console", "lane": "acme@2", "unit": "console", "interactive": true, "detached": false}),
        ),
        (
            "task_list",
            Method::TaskList,
            json!({
                "items": [
                    {"name": "migrate", "when": "lane.start", "after": null, "profiles": null, "steps": null, "confirm": false, "interactive": false, "run_script": {"file": "package.json", "name": "db:migrate"}},
                    {"name": "seed", "when": "lane.create", "after": "services", "profiles": ["dev"], "steps": null, "confirm": true, "interactive": false, "run_script": null},
                    {"name": "reset", "when": null, "after": null, "profiles": null, "steps": ["drop", "migrate"], "confirm": false, "interactive": false, "run_script": null},
                ],
                "sources": [{"file": "package.json", "runner": "npm"}],
                "truncated": false, "next_cursor": null,
            }),
        ),
        (
            "metrics",
            Method::Metrics,
            json!({"units": [
                {"lane": "acme@2", "unit": "api", "cpu_percent": 12.5, "memory_bytes": 314_572_800, "history": []},
                {"lane": "acme@2", "unit": "web", "cpu_percent": 0.4, "memory_bytes": 52_428_800, "history": []},
                {"lane": "acme@0", "unit": "api", "cpu_percent": null, "memory_bytes": null, "history": []},
                // Stopped within the range: sent for the monitor's graphs, left out of `top`.
                {"lane": "acme@1", "unit": "worker", "cpu_percent": null, "memory_bytes": null, "history": [[1, 3.0, 1024]], "ended": true},
            ]}),
        ),
        (
            "metrics_peaks",
            Method::Metrics,
            json!({"lane": "acme@2", "peaks": [
                {"unit": "api", "peak_memory_bytes": 1_073_741_824, "peak_cpu_percent": 125.5},
            ]}),
        ),
        (
            "events",
            Method::Subscribe,
            page(vec![
                json!({"seq": 1, "event": "lane.phase", "data": {"lane": "acme@2", "phase": "infra", "state": "done"}}),
                json!({"seq": 2, "event": "unit.changed", "data": {"unit": unit("api", "ready")}}),
                json!({"seq": 3, "event": "task", "data": {"lane": "acme@2", "task": "migrate", "state": "failed", "exit_code": 1}}),
                json!({"seq": 4, "event": "remote.state", "data": {"host": "box", "state": "connected"}}),
            ]),
        ),
        (
            "infra_up",
            Method::InfraUp,
            json!({"lane": "acme@2", "infra": {}, "endpoints": {
                "postgres": {"port": 20110, "ports": {"5432": 20110}},
                "redis": {"port": 20111, "ports": {"6379": 20111}},
            }}),
        ),
        (
            "infra_status",
            Method::InfraStatus,
            json!({"lane": "acme@2", "infra": {
                "shared": {"project": "acme", "services": [{"service": "postgres", "state": "running", "health": "healthy"}]},
            }}),
        ),
        (
            "doctor",
            Method::Doctor,
            json!({
                "version": "0.1.0", "pid": 4242, "home": "/home/u/.devlanes", "db_path": "/home/u/.devlanes/state.db",
                "schema_version": 5, "supported_schema_version": 5, "socket": "/home/u/.devlanes/run/daemon.sock",
                "sandbox": {"codex_sandbox": false, "app_sandbox": false},
                "infra": {"docker": {"reachable": false, "reason": "docker_unavailable"}, "compose": {"error": "docker_unavailable"}},
                "proxy": {"http": {"bound": true, "port": 80, "fallback_reason": null}, "https": {"bound": false, "reason": "no_ca"}},
                "ca": {"present": true, "path": "/home/u/.devlanes/ca/ca.pem", "trusted": "unknown"},
                "projects": 2, "subscribers": 1,
                "hosts": {"mode": "auto", "probe": "fails", "state": "failed", "names": null, "desired": 3, "skipped": 1,
                          "last_error": {"code": "helper_missing", "message": "the hosts helper is not installed"}, "tld_error": null},
            }),
        ),
        (
            "doctor_findings",
            Method::Doctor,
            json!({
                "version": "0.2.0", "pid": 4242, "home": "/home/u/.devlanes", "db_path": "/home/u/.devlanes/state.db",
                "schema_version": 5, "supported_schema_version": 5, "socket": "/home/u/.devlanes/run/daemon.sock",
                "sandbox": {"codex_sandbox": false, "app_sandbox": false},
                "infra": {"docker": {"reachable": true, "version": "27.1.1"}, "compose": {"version": "2.29.1", "supports_lane_overrides": true}},
                "proxy": {
                    "http": {"bound": true, "port": 80, "fallback_reason": null, "serving": false, "listeners": [
                        {"address": "127.0.0.1:80", "running": true, "accept_errors": 3, "last_error": "Too many open files (os error 24)"},
                        {"address": "[::1]:80", "running": false, "accept_errors": 0, "last_error": null},
                    ]},
                    "https": {"bound": true, "port": 443, "fallback_reason": null, "serving": true, "listeners": [
                        {"address": "127.0.0.1:443", "running": true, "accept_errors": 0, "last_error": null},
                    ], "shared_with": [{"pid": 5150, "command": "caddy"}]},
                },
                "ca": {"present": true, "kind": "devlanes", "path": "/home/u/.devlanes/ca/ca.pem", "trusted": "unknown",
                       "name_constrained": false,
                       "trust": [{"store": "system", "state": "untrusted"},
                                 {"store": "firefox", "state": "unknown", "reason": "certutil is not installed"}],
                       "hint": "the devlanes CA has no name constraints (it predates them), so a leaked key could sign certificates for any site",
                       "fix": "devlanes setup --remove && rm -r /home/u/.devlanes/ca && devlanes setup && devlanes daemon restart"},
                "route_warnings": [{"code": "host_rejected", "data": {"lane": "acme@2", "unit": "web", "host": "web_app.localhost",
                                    "message": "`web_app.localhost` contains `_`, which DNS names cannot; the route is left out"}}],
                "ca_warnings": [{"code": "host_outside_ca", "data": {
                    "lane": "acme@2", "unit": "api", "host": "api.example.com",
                    "permitted": ["localhost", "test"], "suggestion": "api.acme2.localhost",
                }}],
                "projects": 2, "subscribers": 1,
                "hosts": {"mode": "auto", "probe": "loopback", "state": "applied", "names": 3, "desired": 3, "skipped": 0,
                          "last_error": null, "tld_error": null,
                          "helper": {"state": "outdated", "level": "warning", "installed": "0.1.0", "revision": 1, "required": 2,
                                     "message": "The installed hosts helper is revision 1 and devlanes needs 2.",
                                     "fix": "devlanes setup"}},
                "user_config": {
                    "path": "/home/u/.devlanes/config.yaml", "valid": false,
                    "error": {"message": "unknown field `proxyy`", "file": "/home/u/.devlanes/config.yaml", "line": 4, "column": 1},
                    "warnings": [{"path": "tls.trust.1", "message": "mobile certificate trust is not supported yet; target ignored"}],
                },
            }),
        ),
        (
            "config_check",
            Method::ConfigCheck,
            json!({"project": "acme", "path": "/work/acme/devlanes.yaml", "warnings": [
                {"path": "templates.unused", "message": "template is never used"},
                {"code": "unknown_platform", "path": "services.api.platform",
                 "message": "no contributor provides platform `elixir`",
                 "data": {"service": "api", "platform": "elixir", "known": ["node", "python"]}},
                {"code": "host_outside_ca", "path": "services.api.hosts",
                 "message": "api.example.com is outside the names the devlanes CA can certify",
                 "host": "api.example.com", "suggestion": "api.acme.test"},
                {"code": "ports_pending", "path": "lanes", "lane": "acme@0",
                 "message": "the edited config needs a different port block"},
                {"code": "host_conflict", "path": "services.web.hosts", "host": "web.acme.localhost",
                 "lane": "shop@0", "other": "acme@0", "message": "web.acme.localhost is routed by shop@0 and acme@0"},
            ]}),
        ),
        // `lanes` holds only unset fields, so it is left out.
        (
            "config_show",
            Method::ConfigShow,
            json!({
                "project": "acme", "lane": "acme@0",
                "files": ["/work/acme/devlanes.yaml", "/work/acme/devlanes.local.yaml"],
                "config": {
                    "project": "acme",
                    "lanes": {"primary": null, "max": null},
                    "services": {"api": {
                        "extends": "node", "cwd": null,
                        "run": "npm run dev:local",
                        "env": {"NODE_ENV": "development", "TOKEN": "${{ env.API_TOKEN }}"},
                        "hosts": ["api.${{ lane.domain }}"],
                    }},
                },
            }),
        ),
        (
            "daemon_status",
            Method::DaemonStatus,
            json!({"version": "0.1.0", "pid": 4242, "uptime_ms": 7_380_000, "managed_processes": 6, "socket": "/home/u/.devlanes/run/daemon.sock"}),
        ),
        (
            "daemon_status_pipe",
            Method::DaemonStatus,
            json!({"version": "0.1.0", "pid": 4242, "uptime_ms": 0, "managed_processes": 0, "socket": r"\\.\pipe\devlanes-723741743a863791"}),
        ),
        (
            "daemon_stop",
            Method::DaemonShutdown,
            json!({"stopping": true, "processes": 6}),
        ),
        (
            "reset_state",
            Method::DaemonResetState,
            json!({"stopped": 6}),
        ),
    ]
}

/// The three text modes of one fixture, separated by mode headers.
fn render_text(method: Method, data: &Value) -> String {
    let mut output = String::new();
    for mode in [OutputMode::Human, OutputMode::Plain, OutputMode::Agent] {
        let rendered = runtime(mode)
            .reporter()
            .result(&Report::new(method, data))
            .expect("render");
        output.push_str(&format!(
            "--- {} (exit {})\n",
            mode.as_str(),
            rendered.exit_code
        ));
        output.push_str(&rendered.stdout);
        if !rendered.stderr.is_empty() {
            output.push_str(&format!("stderr: {}", rendered.stderr));
        }
    }
    output
}

#[test]
fn every_result_shape_in_every_text_mode() {
    for (name, method, data) in fixtures() {
        let json = runtime(OutputMode::Json)
            .reporter()
            .result(&Report::new(method, &data))
            .expect("json");
        let mut printed = serde_json::from_str::<Value>(&json.stdout).expect("json output");
        // doctor adds the client's own output section (tested on its own).
        if method == Method::Doctor {
            printed.as_object_mut().map(|map| map.remove("output"));
        }
        assert_eq!(
            printed, data,
            "{name}: JSON mode prints the daemon data unchanged"
        );
        let text = render_text(method, &data);
        assert!(
            !text.contains(": {"),
            "{name}: raw JSON leaked into text output\n{text}"
        );
        insta::assert_snapshot!(format!("render_{name}"), text);
    }
}

/// Doctor without a daemon: the CLI's own facts, the stopped daemon as a warning
/// (exit 0), and exit 1 once a local check fails.
#[test]
fn doctor_without_a_daemon() {
    let mut data = json!({
        "running": false, "version": "0.3.0", "home": "/home/u/.devlanes",
        "socket": "/home/u/.devlanes/run/daemon.sock", "db_path": "/home/u/.devlanes/state.db",
        "home_check": {"path": "/home/u/.devlanes", "exists": true, "mode": "700", "problem": null},
        "sandbox": {"codex_sandbox": false, "app_sandbox": false},
        "ca": {"present": true, "kind": "devlanes", "path": "/home/u/.devlanes/ca/ca.pem",
               "name_constrained": true, "hint": null, "fix": null,
               "trust": [{"store": "system", "state": "trusted"}]},
        "user_config": {"path": "/home/u/.devlanes/config.yaml", "valid": true, "error": null, "errors": [], "warnings": []},
        "port_holders": [{"listener": "https", "port": 443, "pid": 812, "command": "nginx"}],
        "hosts": {"helper": {"state": "ok", "level": "ok", "installed": "0.3.0", "revision": 1, "required": 1}},
        "release": {"version": "0.3.0", "build": "local", "daemon_version": null, "install_method": "install.sh",
                    "check": null, "latest": null},
    });
    let text = render_text(Method::Doctor, &data);
    insta::assert_snapshot!("render_doctor_without_daemon", text);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(
        !text.contains("Docker") && !text.contains("schema") && !text.contains("projects"),
        "no daemon facts invented: {text}"
    );
    // A local failure still fails doctor.
    data["ca"]["trust"] = json!([{"store": "system", "state": "untrusted"}]);
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 1)"), "{text}");
    assert!(
        text.contains("fail tls: CA not trusted by system"),
        "{text}"
    );
    // Without sudo, setup cannot change the system store: doctor skips it
    // and names the commands to run as root.
    data["ca"]["trust"] = json!([{
        "store": "system", "state": "untrusted",
        "reason": "sudo is not installed, so run this as root",
        "fix": "install -m 0644 /home/u/.devlanes/ca/ca.pem /usr/local/share/ca-certificates/devlanes.crt && update-ca-certificates",
    }]);
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(
        text.contains("CA not trusted by system: sudo is not installed, so run this as root"),
        "{text}"
    );
    assert!(
        text.contains("install -m 0644 /home/u/.devlanes/ca/ca.pem /usr/local/share/ca-certificates/devlanes.crt && update-ca-certificates"),
        "{text}"
    );
    assert!(!text.contains("fail tls"), "{text}");
}

/// Windows facts: an elevated daemon or terminal and a terminal job that kills
/// on close are warnings (exit 0); a home other accounts can reach is a warning
/// while the daemon can tighten it and a failure with the `icacls` fix after.
#[test]
fn doctor_words_the_windows_facts() {
    let mut data = json!({
        "running": false, "version": "0.3.0", "home": r"C:\Users\u\.devlanes",
        "socket": r"\\.\pipe\devlanes-0123456789abcdef", "db_path": r"C:\Users\u\.devlanes\state.db",
        "home_check": {"path": r"C:\Users\u\.devlanes", "exists": true, "problem": null},
        "sandbox": {"codex_sandbox": false, "app_sandbox": false},
        "elevated": true,
        "terminal": {"elevated": true, "job_kills_on_close": true},
    });
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(text.contains("the daemon runs as administrator"), "{text}");
    assert!(
        text.contains("this terminal runs as administrator"),
        "{text}"
    );
    assert!(text.contains("stops with it"), "{text}");
    data["elevated"] = json!(false);
    data["terminal"] = json!({"elevated": false, "job_kills_on_close": false});
    let text = render_text(Method::Doctor, &data);
    assert!(
        !text.contains("administrator") && !text.contains("stops with it"),
        "{text}"
    );

    data["home_check"] = json!({"path": r"C:\Users\u\.devlanes", "exists": true, "problem": "acl", "acl": ["S-1-1-0"], "fix": null});
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(
        text.contains("the daemon makes it private when it starts"),
        "{text}"
    );
    let fix = r#"icacls "C:\Users\u\.devlanes" /inheritance:r /grant:r "*S-1-5-21-1:(OI)(CI)F" && icacls "C:\Users\u\.devlanes\*" /reset /T /C"#;
    data["home_check"]["fix"] = json!(fix);
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 1)"), "{text}");
    assert!(text.contains("other accounts can access it"), "{text}");
    assert!(text.contains(fix), "{text}");
    data["home_check"] =
        json!({"path": r"C:\Users\u\.devlanes", "exists": true, "problem": "reparse_point"});
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("it is a symlink or junction"), "{text}");

    data["home_check"] = json!({"path": r"C:\Users\u\.devlanes", "exists": true, "problem": null});
    data["shell"] = json!({"path": null});
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 1)"), "{text}");
    assert!(text.contains("Git for Windows was not found"), "{text}");
    data["shell"] = json!({"path": r"C:\Program Files\Git\usr\bin\sh.exe"});
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(
        text.contains(r"run strings use C:\Program Files\Git\usr\bin\sh.exe"),
        "{text}"
    );
}

/// A lane port, proxy port or mirrored port in a Windows reserved port range is
/// a warning naming the `netsh` command. A range inside `ports.range` alone is
/// an ok line, since new lanes skip it, as is no overlap at all; an unreadable
/// `netsh` is a warning, and one Windows refused to start names the cause.
#[test]
fn doctor_words_reserved_port_ranges() {
    let command = "netsh int ipv4 show excludedportrange protocol=tcp";
    let mut data = json!({
        "running": false, "version": "0.3.0", "home": r"C:\Users\u\.devlanes",
        "socket": r"\\.\pipe\devlanes-0123456789abcdef", "db_path": r"C:\Users\u\.devlanes\state.db",
        "sandbox": {"codex_sandbox": false, "app_sandbox": false},
        "reserved_ports": {
            "ranges": [{"start": 27339, "end": 27339}, {"start": 8440, "end": 8449}],
            "pool": {"start": 20000, "end": 32767},
            "pool_overlaps": [{"start": 27339, "end": 27339}],
            "lanes": [{"lane": "acme@1", "ports": [27339]}],
            "proxy": [{"listener": "https", "port": 8443, "fallback": true}],
            "mirrored": [27339],
            "error": null,
            "command": command,
        },
    });
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(
        text.contains("acme@1 has port 27339 in a Windows reserved port range"),
        "{text}"
    );
    assert!(text.contains("devlanes lane clean acme@1"), "{text}");
    assert!(
        text.contains("the https proxy fallback port 8443 is in a Windows reserved port range"),
        "{text}"
    );
    assert!(text.contains("mirrored port 27339"), "{text}");
    assert!(text.contains(command), "{text}");
    assert!(!text.contains("new lanes skip"), "{text}");

    data["reserved_ports"] = json!({
        "ranges": [{"start": 27339, "end": 27339}], "pool": {"start": 20000, "end": 32767},
        "pool_overlaps": [{"start": 27339, "end": 27339}], "lanes": [], "proxy": [],
        "mirrored": [], "error": null, "command": command,
    });
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains(
            "ok ports: new lanes skip the Windows reserved ports in ports.range 20000-32767 (27339)"
        ),
        "{text}"
    );
    assert!(!text.contains("warn ports"), "{text}");

    data["reserved_ports"] = json!({
        "ranges": [{"start": 49745, "end": 49844}], "pool": {"start": 20000, "end": 32767},
        "pool_overlaps": [], "lanes": [], "proxy": [], "mirrored": [], "error": null,
        "command": command,
    });
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains("no Windows reserved port range overlaps"),
        "{text}"
    );

    data["reserved_ports"] =
        json!({"error": "ipv4: netsh failed; ipv6: netsh failed", "command": command});
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(
        text.contains("cannot read the Windows reserved port ranges: ipv4: netsh failed"),
        "{text}"
    );
    assert!(!text.contains("refused to let devlanes start"), "{text}");

    // Access denied starting netsh points at what restricts devlanes.exe.
    data["reserved_ports"] = json!({
        "error": "ipv4: cannot run netsh: Access is denied. (os error 5)",
        "spawn_denied": true, "command": command,
    });
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains("Windows refused to let devlanes start netsh"),
        "{text}"
    );
    assert!(text.contains("mark it as trusted"), "{text}");
}

/// Inside WSL the CLI adds `wsl` and the daemon `windows_drive_worktrees`:
/// interop on passes; no systemd, a `tls.trust` without `windows` and a
/// worktree on a Windows drive warn, and doctor still exits 0.
#[test]
fn doctor_inside_wsl() {
    let data = json!({
        "running": false,
        "ca": {"present": true, "kind": "devlanes", "path": "/home/u/.devlanes/ca/ca.pem",
               "trust": [{"store": "system", "state": "trusted"}]},
        "wsl": {"distro": "Ubuntu", "version": 2, "interop": true, "systemd": false},
        "windows_drive_worktrees": [{"lane": "acme@2", "path": "/mnt/c/src/acme", "drive": "C:\\"}],
    });
    let text = render_text(Method::Doctor, &data);
    insta::assert_snapshot!("render_doctor_inside_wsl", text);
    assert!(text.contains("--- plain (exit 0)"), "{text}");

    // Interop off on WSL 1 without a distro name; `windows` listed, systemd on.
    let mut quiet = data.clone();
    quiet["wsl"] = json!({"distro": null, "version": 1, "interop": false, "systemd": true});
    quiet["ca"]["trust"] = json!([{"store": "windows", "state": "untrusted"}]);
    quiet["windows_drive_worktrees"] = json!([]);
    let text = render_text(Method::Doctor, &quiet);
    assert!(
        text.contains("warn wsl: WSL 1, Windows interop off"),
        "{text}"
    );
    assert!(
        text.contains("fail tls: CA not trusted by windows"),
        "{text}"
    );
    for absent in ["leaves out windows", "systemd", "Windows drive"] {
        assert!(!text.contains(absent), "{absent}: {text}");
    }

    // Native Linux: no wsl facts, no wsl group.
    let mut native = data;
    let map = native.as_object_mut().expect("object");
    map.remove("wsl");
    map.remove("windows_drive_worktrees");
    let text = render_text(Method::Doctor, &native);
    assert!(!text.to_ascii_lowercase().contains("wsl"), "{text}");
}

/// The WSL start warning and the `daemon install` refusal name the fix.
#[test]
fn wsl_warning_and_error_are_worded() {
    let event = Event {
        seq: 1,
        event: "lane.warning".into(),
        data: json!({"lane": "acme@2", "code": "windows_drive", "data": {
            "lane": "acme@2", "path": "/mnt/c/src/acme", "drive": "C:\\",
        }}),
    };
    let line = runtime(OutputMode::Agent)
        .reporter()
        .event(Method::Subscribe, &event)
        .expect("event")
        .stdout;
    assert_eq!(
        line,
        "warn acme@2: /mnt/c/src/acme is on the Windows drive C:\\: file access is slow and file watching misses edits made from Windows; move the repository to the Linux filesystem, for example ~/src\n"
    );
    let error = RpcError::new("wsl_systemd_off", json!({"distro": "Ubuntu"}), 1);
    let rendered = runtime(OutputMode::Agent).reporter().error(&error, None);
    assert!(
        rendered
            .stderr
            .contains("systemd is not running in this WSL distro"),
        "{}",
        rendered.stderr
    );
    assert!(
        rendered
            .stderr
            .contains("set systemd=true under [boot] in /etc/wsl.conf"),
        "{}",
        rendered.stderr
    );
}

#[test]
/// `daemon stop` names what it stopped and the `lane.stop` tasks that failed.
fn daemon_stop_reports_units_and_failed_tasks() {
    let data = json!({
        "stopping": true, "processes": 2, "reason": "explicit",
        "stopped": [{"lane": "acme@0", "unit": "api"}, {"lane": "acme@0", "unit": "web"}],
        "tasks": [
            {"lane": "acme@0", "task": "flush", "exit_code": 0},
            {"lane": "acme@0", "task": "notify", "exit_code": 3},
            {"lane": "acme@1", "task": "slow", "error": {"code": "cancelled", "data": null}},
            {"lane": "acme@1", "task": "backup", "exit_code": null, "state": "failed",
             "reason": {"code": "task_timeout", "data": {"timeout_ms": 60_000}, "exit_code": 1}},
            {"lane": "acme@1", "task": "tidy", "exit_code": 0, "state": "exited"},
        ],
    });
    let text = render_text(Method::DaemonShutdown, &data);
    assert!(text.contains("stopped the daemon and 2 units"), "{text}");
    assert!(text.contains("ran 5 lane.stop tasks"), "{text}");
    assert!(text.contains("acme@0 notify: exit 3"), "{text}");
    assert!(text.contains("acme@1 slow: cancelled"), "{text}");
    assert!(
        text.contains("acme@1 backup: failed, stopped by its timeout of 1m 0s"),
        "{text}"
    );
    assert!(!text.contains("flush") && !text.contains("tidy"), "{text}");
    let idle = json!({"stopping": true, "processes": 0, "stopped": [], "tasks": []});
    let text = render_text(Method::DaemonShutdown, &idle);
    assert!(text.contains("stopped the daemon\n"), "{text}");
    assert!(!text.contains("lane.stop"), "{text}");
}

#[test]
/// A stop timeout that does not fit in the service manager's stop window is a
/// warning naming the unit and the fix; doctor still exits 0.
fn doctor_warns_about_stop_timeouts_past_the_service_window() {
    let service = |installed: bool, window: u64| {
        json!({
            "manager": "launchd agent", "path": "/u/Library/LaunchAgents/run.devlanes.daemon.plist",
            "installed": installed, "stop_window_s": window,
            "window_source": if window == 60 { "installed" } else { "default" },
            "recommended_window_s": 60,
        })
    };
    let timeouts = json!([
        {"project": "acme", "unit": "api", "timeout_ms": 10_000},
        {"project": "acme", "unit": "db", "timeout_ms": 90_000},
    ]);
    // `running: false` keeps the daemon's own checks (schema) out of the exit code.
    let data = json!({"running": false, "service": service(true, 60), "stop_timeouts": timeouts});
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(text.contains("the daemon gets 60s to stop"), "{text}");
    assert!(
        text.contains(
            "1 unit can take too long to stop for the 60s the launchd agent gives the daemon\n"
        ),
        "{text}"
    );
    assert!(text.contains("unit: acme:db (90s)\n"), "{text}");
    assert!(
        text.contains("lower services.<name>.stop.timeout to 55s or less"),
        "{text}"
    );
    assert!(!text.contains("acme:api"), "{text}");

    let data = json!({"service": service(false, 5), "stop_timeouts": timeouts});
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains("2 units can take too long to stop for the 5s a launchd agent gets by default (devlanes is not installed as a service)\n"),
        "{text}"
    );
    assert!(
        text.contains("units: acme:api (10s), acme:db (90s)\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "devlanes daemon install, and lower services.<name>.stop.timeout to 55s or less"
        ),
        "{text}"
    );

    let data = json!({"service": service(true, 5), "stop_timeouts": [timeouts[0].clone()]});
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains("gives the daemon 5s to stop, its default; devlanes now installs 60s"),
        "{text}"
    );
    assert!(
        text.contains(
            "1 unit can take too long to stop for the 5s the launchd agent gives the daemon\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("devlanes daemon install (gives the daemon 60s to stop)"),
        "{text}"
    );

    // More units than a detail line names are counted.
    let many: Vec<Value> = (0..7)
        .map(|n| json!({"project": "acme", "unit": format!("u{n}"), "timeout_ms": 10_000}))
        .collect();
    let data = json!({"service": service(false, 5), "stop_timeouts": many});
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains(
            "units: acme:u0 (10s), acme:u1 (10s), acme:u2 (10s), acme:u3 (10s), acme:u4 (10s), 2 more\n"
        ),
        "{text}"
    );
}

/// `doctor` text of `data` in one output mode.
fn doctor_in(mode: OutputMode, data: &Value) -> String {
    runtime(mode)
        .reporter()
        .result(&Report::new(Method::Doctor, data))
        .expect("render")
        .stdout
}

#[test]
/// Each state of the peer-to-peer section gets its mark, its opening words
/// and its fix in human and agent output (a router that offers a mapping
/// gets no advice to turn one on), and only a box whose paired
/// machines cannot connect fails doctor. A network nobody checked, or one
/// without relays, reads as a plain statement, never a fault.
fn doctor_words_each_p2p_state() {
    let idle =
        json!({"clients": 0, "listening": false, "listen_error": null, "load_failed": false});
    let with = |extra: Value| {
        let mut p2p = idle.clone();
        for (key, value) in extra.as_object().expect("object") {
            p2p[key] = value.clone();
        }
        p2p
    };
    let report = |outlook: &str, reason: Value, extra: Value| {
        let mut report = json!({
            "relays": 2, "checked": true, "relays_answered": 2, "udp_v4": true, "udp_v6": false,
            "varies_by_destination_v4": false, "varies_by_destination_v6": null,
            "port_mapping": false, "relay_connected": true, "relay": "relay1.devlanes.run",
            "relay_latency_ms": 20,
            "captive_portal": false,
        });
        for (key, value) in extra.as_object().expect("object") {
            report[key] = value.clone();
        }
        with(json!({"outlook": outlook, "reason": reason, "report": report}))
    };
    // (state, p2p, mark, opening words, fix)
    let rows = [
        (
            "no daemon",
            json!({"no_daemon": true}),
            "warn",
            "network not checked: the daemon is not running",
            Some("devlanes daemon start, then devlanes doctor --p2p"),
        ),
        (
            "not bound",
            idle.clone(),
            "ok",
            "not checked yet: devlanes doctor --p2p checks",
            None,
        ),
        (
            "not finished",
            report("unknown", json!("not_finished"), json!({"checked": false})),
            "ok",
            "checking the network",
            None,
        ),
        (
            "not finished within 10 s",
            {
                let mut p2p = report("unknown", json!("not_finished"), json!({"checked": false}));
                p2p["checked_now"] = json!(true);
                p2p
            },
            "warn",
            "the network check did not finish within 10 seconds",
            Some("devlanes doctor --p2p"),
        ),
        (
            "no relays",
            report(
                "unknown",
                json!("no_relays"),
                json!({"relays": 0, "relay_connected": null}),
            ),
            "ok",
            "not checked: remote.relays is empty",
            None,
        ),
        (
            "no relay answered",
            report(
                "unknown",
                json!("no_relay_answered"),
                json!({"relays_answered": 0, "udp_v4": false, "relay_connected": false, "captive_portal": true}),
            ),
            "warn",
            "no relay answered: whether direct connections work across networks is unknown",
            Some(
                "check this machine's internet connection and that the relays in remote.relays \
                 are up, or connect over SSH or Tailscale",
            ),
        ),
        (
            "nothing found",
            report("likely", Value::Null, json!({})),
            "ok",
            "nothing on this machine's network blocks direct connections",
            None,
        ),
        (
            "no UDP",
            report("blocked", json!("no_udp"), json!({"udp_v4": false})),
            "warn",
            "direct connections are unlikely: this network blocks UDP",
            Some(
                "ask whoever runs this network to allow outgoing UDP, or connect over SSH or Tailscale",
            ),
        ),
        (
            "changing ports",
            report(
                "limited",
                json!("varies_by_destination"),
                json!({"varies_by_destination_v4": true}),
            ),
            "warn",
            "direct connections may fail: the router changes the port for each destination",
            Some(
                "if the box has no public address or forwarded port, turn on UPnP or NAT-PMP on \
                 the router, or connect over SSH or Tailscale",
            ),
        ),
        (
            "changing ports behind a router that offers a mapping",
            report(
                "limited",
                json!("varies_by_destination"),
                json!({"varies_by_destination_v4": true, "port_mapping": true}),
            ),
            "warn",
            "direct connections may fail: the router changes the port for each destination",
            Some(
                "if the box has no public address or forwarded port and connecting fails, connect \
                 over SSH or Tailscale",
            ),
        ),
        (
            "changing ports on the test socket behind a router that offers a mapping",
            report(
                "limited",
                json!("varies_by_destination"),
                json!({"varies_by_destination_v4": null, "probed_v4": true, "probed_relays": 2,
                       "probe_finished": true, "port_mapping": true}),
            ),
            "warn",
            "direct connections may fail: the router changes the port for each destination",
            Some(
                "if the box has no public address or forwarded port and connecting fails, connect \
                 over SSH or Tailscale",
            ),
        ),
        (
            "listener failure",
            with(
                json!({"clients": 2, "listen_error": "peer-to-peer key /u/.devlanes/p2p-key: denied"}),
            ),
            "fail",
            "this box is not listening: peer-to-peer key /u/.devlanes/p2p-key: denied",
            Some("fix what the error names, then devlanes daemon restart"),
        ),
        (
            "failed load",
            with(json!({"load_failed": true})),
            "fail",
            "cannot read the clients paired peer to peer",
            Some("devlanes daemon restart once the state database is readable"),
        ),
        (
            "bind error",
            with(
                json!({"checked_now": true, "check_error": "starting peer-to-peer networking: denied"}),
            ),
            "warn",
            "cannot start peer-to-peer networking: starting peer-to-peer networking: denied",
            Some("devlanes daemon logs"),
        ),
    ];
    for (state, p2p, mark, opening, fix) in rows {
        let data = json!({"running": false, "p2p": p2p});
        let agent = doctor_in(OutputMode::Agent, &data);
        let human = doctor_in(OutputMode::Human, &data);
        let symbol = match mark {
            "ok" => "✓",
            "warn" => "!",
            _ => "✗",
        };
        assert!(
            agent.contains(&format!("{mark} p2p: {opening}")),
            "{state}: {agent}"
        );
        assert!(
            human.contains(&format!("  {symbol} {opening}")),
            "{state}: {human}"
        );
        // The check's own detail and fix lines are indented under it.
        for (text, under) in [(&agent, "  "), (&human, "    ")] {
            let fixes: Vec<&str> = text
                .lines()
                .skip_while(|line| !line.contains(opening))
                .skip(1)
                .take_while(|line| line.starts_with(under))
                .filter_map(|line| line.trim_start().strip_prefix("fix: "))
                .collect();
            assert_eq!(
                fixes,
                fix.into_iter().collect::<Vec<_>>(),
                "{state}: {text}"
            );
        }
        let exit = runtime(OutputMode::Plain)
            .reporter()
            .result(&Report::new(Method::Doctor, &data))
            .expect("render")
            .exit_code;
        assert_eq!(exit, u8::from(mark == "fail"), "{state}");
    }
    // The detail line in full for each way the ports came out. The first
    // two rows are what real runs on a network with IPv4 and IPv6 gave
    // against relay1 and relay2: before `--p2p` compared them, and after.
    let head = "last check: connected to relay1.devlanes.run, 20 ms; UDP over IPv4 and IPv6; ";
    let dual = json!({"udp_v6": true, "varies_by_destination_v4": null});
    let with = |extra: Value, unknown: Value| {
        let mut changes = dual.clone();
        for (key, value) in extra.as_object().into_iter().flatten() {
            changes[key] = value.clone();
        }
        let mut p2p = report("likely", Value::Null, changes);
        p2p["ports_unknown"] = unknown;
        p2p
    };
    let rows = [
        (
            "not compared yet",
            with(json!({}), json!("not_compared_yet")),
            "ports not compared yet: devlanes doctor --p2p compares them",
        ),
        (
            "compared by the doctor",
            with(
                json!({"probed_v4": false, "probed_relays": 2, "probe_finished": true}),
                Value::Null,
            ),
            "one port for all destinations over IPv4 (IPv6 not compared)",
        ),
        (
            "one relay configured",
            with(json!({}), json!("one_relay_configured")),
            "ports not compared: remote.relays has one relay",
        ),
        (
            "no relay answered the comparison",
            with(
                json!({"probed_relays": 0, "probe_finished": true}),
                json!("fewer_than_two_answered"),
            ),
            "ports not compared: fewer than two relays answered",
        ),
        (
            "the comparison is running",
            with(json!({"probe_running": true}), json!("comparing")),
            "ports not compared yet: the comparison is running",
        ),
        (
            "the comparison was cut off",
            with(json!({"probe_finished": false}), json!("did_not_finish")),
            "ports not compared: the comparison did not finish",
        ),
        (
            "the test socket's ports changed, the router offers a mapping",
            with(
                json!({"probed_v4": true, "probed_relays": 2, "probe_finished": true,
                       "port_mapping": true}),
                Value::Null,
            ),
            "a test socket got a new port per destination; the router's mapping may avoid that",
        ),
        (
            "iroh's answer and the doctor's disagree",
            with(
                json!({"varies_by_destination_v4": true, "probed_v4": false}),
                Value::Null,
            ),
            "a new port per destination over IPv4 (checks disagreed; IPv6 not compared)",
        ),
        (
            "IPv6 alone",
            with(
                json!({"udp_v4": false, "varies_by_destination_v6": false}),
                Value::Null,
            ),
            "one port for all destinations over IPv6; the box needs IPv6 too",
        ),
        (
            "IPv6 alone, not compared",
            with(json!({"udp_v4": false}), json!("needs_ipv4")),
            "ports not compared: the comparison needs IPv4",
        ),
    ];
    for (name, p2p, ports) in rows {
        let text = doctor_in(OutputMode::Agent, &json!({"running": false, "p2p": p2p}));
        let head = if name.starts_with("IPv6 alone") {
            head.replace("IPv4 and IPv6", "IPv6")
        } else {
            head.to_owned()
        };
        let line = format!("{head}{ports}");
        assert!(text.contains(&format!("  {line}\n")), "{name}: {text}");
        assert!(line.len() <= 160, "{name}: {} characters", line.len());
    }
    // The router's three answers: yes, no, and none (a probe that failed or
    // timed out, or port mapping off), which says nothing about the router.
    for (port_mapping, said) in [
        (json!(true), Some("the router offered a port mapping")),
        (json!(false), Some("the router offered no port mapping")),
        (Value::Null, None),
    ] {
        let p2p = report("likely", Value::Null, json!({"port_mapping": port_mapping}));
        let text = doctor_in(OutputMode::Agent, &json!({"running": false, "p2p": p2p}));
        match said {
            Some(said) => assert!(text.contains(said), "{port_mapping}: {text}"),
            None => assert!(
                text.contains("last check: connected to relay1.devlanes.run")
                    && !text.contains("router offered"),
                "{port_mapping}: {text}"
            ),
        }
    }
}

#[test]
/// A check's detail is its own line between the text and the fix, indented like
/// the fix in every mode; checks without a detail print no extra line.
fn doctor_prints_the_detail_line_before_the_fix() {
    let data = json!({
        "running": false,
        "service": {
            "manager": "launchd agent", "path": "/u/Library/LaunchAgents/run.devlanes.daemon.plist",
            "installed": true, "stop_window_s": 60, "window_source": "installed",
            "recommended_window_s": 60,
        },
        "stop_timeouts": [{"project": "acme", "unit": "db", "timeout_ms": 90_000}],
    });
    let fix = "fix: lower services.<name>.stop.timeout to 55s or less";

    let agent = doctor_in(OutputMode::Agent, &data);
    assert!(
        agent.contains(&format!(
            "warn service: 1 unit can take too long to stop for the 60s the launchd agent gives the daemon\n  unit: acme:db (90s)\n  {fix}\n"
        )),
        "{agent}"
    );

    for mode in [OutputMode::Human, OutputMode::Plain] {
        let text = doctor_in(mode, &data);
        let lines: Vec<&str> = text.lines().collect();
        let at = lines
            .iter()
            .position(|line| {
                line.ends_with(
                    "1 unit can take too long to stop for the 60s the launchd agent gives the daemon",
                )
            })
            .unwrap_or_else(|| panic!("{text}"));
        assert_eq!(lines[at + 1], "    unit: acme:db (90s)", "{text}");
        assert_eq!(lines[at + 2], format!("    {fix}"), "{text}");
    }

    for text in [
        agent,
        doctor_in(OutputMode::Human, &data),
        doctor_in(OutputMode::Plain, &data),
    ] {
        let lines: Vec<&str> = text.lines().collect();
        // A fix without a detail follows its check directly.
        let daemon = lines
            .iter()
            .position(|line| line.contains("not running"))
            .unwrap_or_else(|| panic!("{text}"));
        assert_eq!(
            lines[daemon + 1].trim(),
            "fix: devlanes daemon start",
            "{text}"
        );
        // A check with neither is followed by the next check or group.
        let ok = lines
            .iter()
            .position(|line| line.ends_with("the daemon gets 60s to stop"))
            .unwrap_or_else(|| panic!("{text}"));
        let next = lines[ok + 1].trim_start();
        assert!(
            !next.starts_with("unit:") && !next.starts_with("fix:"),
            "{text}"
        );
        assert_eq!(text.matches("unit: ").count(), 1, "{text}");
    }
}

#[test]
/// The Windows logon start has no stop window: it is an ok line while on, a
/// warning with the install fix when Task Manager turned it off or it runs
/// another binary, and nothing when not installed. Stop timeouts are not
/// compared with any window.
fn doctor_words_the_logon_start() {
    let path = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run\devlanes";
    let command = r#""C:\tools\devlanes.exe" daemon run"#;
    let mut data = json!({
        "running": false,
        "service": {"manager": "logon Run entry", "path": path, "installed": true,
                    "enabled": true, "command": command, "current": true},
        "stop_timeouts": [{"project": "acme", "unit": "db", "timeout_ms": 90_000}],
    });
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(
        text.contains(&format!(
            "logon Run entry at {path}; the daemon starts at logon"
        )),
        "{text}"
    );
    assert!(!text.contains("acme:db"), "{text}");

    data["service"]["enabled"] = json!(false);
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(
        text.contains("is turned off in Task Manager's Startup apps"),
        "{text}"
    );
    assert!(text.contains("fix: devlanes daemon install"), "{text}");

    data["service"]["enabled"] = json!(true);
    data["service"]["current"] = json!(false);
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains(&format!("runs another devlanes: {command}")),
        "{text}"
    );

    data["service"] = json!({"manager": "logon Run entry", "path": path, "installed": false,
                             "enabled": true, "command": null, "current": false});
    let text = render_text(Method::Doctor, &data);
    assert!(!text.contains("logon Run entry"), "{text}");
}

#[test]
/// Doctor names the browsers the extension host is registered for, warns
/// about a registration that runs a program that is gone or another devlanes,
/// and says nothing when no browser was found. None of it fails doctor.
fn doctor_words_the_browser_host() {
    let mut data = json!({
        "running": false,
        "browser": {
            "registered": ["Chrome", "Brave"],
            "found": ["Chrome", "Brave", "Edge", "Chromium"],
            "stale": [
                {"browser": "Edge", "place": "/x", "runs": "/gone/devlanes", "gone": true, "error": null},
                {"browser": "Chromium", "place": "/y", "runs": "/opt/devlanes", "gone": false, "error": null},
            ],
        },
    });
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("--- plain (exit 0)"), "{text}");
    assert!(
        text.contains("extension host registered for Chrome and Brave"),
        "{text}"
    );
    assert!(
        text.contains("Edge's extension host runs /gone/devlanes, which is gone"),
        "{text}"
    );
    assert!(
        text.contains("Chromium's extension host runs /opt/devlanes, another devlanes install"),
        "{text}"
    );
    assert!(text.contains("fix: devlanes setup"), "{text}");
    assert!(!text.contains("--remove"), "{text}");

    // This install's own manifest, only out of date, is never another install.
    data["browser"]["stale"] = json!([{"browser": "Chromium", "place": "/y", "runs": "/usr/local/bin/devlanes",
        "gone": false, "error": null, "kept": false, "ours": true}]);
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains("Chromium's extension host is out of date"),
        "{text}"
    );
    assert!(!text.contains("another devlanes install"), "{text}");
    assert!(text.contains("fix: devlanes setup"), "{text}");

    // A build leaves another install's registration alone, so the fix names
    // that install, not a setup from here.
    data["browser"]["stale"] = json!([{"browser": "Chrome", "place": "/x", "runs": "/opt/devlanes",
        "gone": false, "error": null, "kept": true}]);
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains(
            "fix: devlanes setup --remove from that install, then devlanes setup from this build"
        ),
        "{text}"
    );
    assert!(!text.contains("fix: devlanes setup\n"), "{text}");

    data["browser"] = json!({"registered": [], "found": ["Chrome"], "stale": []});
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains("extension host not registered (devlanes setup registers it)"),
        "{text}"
    );

    data["browser"] = json!({"registered": [], "found": [], "stale": []});
    let text = render_text(Method::Doctor, &data);
    assert!(!text.contains("extension host"), "{text}");
}

#[test]
/// A human terminal with colors gets a unit's colors back, each line ending in a
/// reset and nothing but SGR kept; every other output gets plain text.
fn logs_keep_colors_only_where_they_show() {
    let line = json!({"unit": "api", "seq": 7, "timestamp_ms": 1, "level": "info",
        "text": "INFO ready", "styled": "\u{1b}[32mINFO\u{1b}[0m \u{1b}[2Kready\u{1b}[0m"});
    let page = json!({"items": [line], "truncated": false, "next_cursor": null});
    let text = colored_runtime()
        .reporter()
        .result(&Report::new(Method::Logs, &page))
        .expect("render")
        .stdout;
    assert_eq!(text, "api#7 \u{1b}[32mINFO\u{1b}[0m ready\u{1b}[0m\n");
    for mode in [OutputMode::Human, OutputMode::Plain, OutputMode::Agent] {
        let text = runtime(mode)
            .reporter()
            .result(&Report::new(Method::Logs, &page))
            .expect("render")
            .stdout;
        assert!(!text.contains('\u{1b}'), "{mode:?}: {text:?}");
        assert!(text.contains("api#7 INFO ready"), "{mode:?}: {text:?}");
    }
}

/// A human runtime on a terminal, with colors.
fn colored_runtime() -> Runtime {
    let cli = Cli::parse_from(["devlanes"]);
    Runtime::resolve(
        &cli,
        Signals {
            env_output: Some("human".into()),
            stdout_tty: true,
            stdin_tty: true,
            ..Signals::default()
        },
    )
    .expect("runtime")
}

#[test]
/// Failure tails of `start` and `wait` show the unit's colors on a colored
/// terminal, and plain text everywhere else.
fn failure_tails_keep_colors_only_where_they_show() {
    let styled = "\u{1b}[31mError\u{1b}[0m: boom\u{1b}[0m";
    let start = json!({
        "lane": "acme@0", "ready": false, "started": ["api"],
        "failures": [{"lane": "acme@0", "unit": "api", "exit_code": 1,
            "log_tail": ["Error: boom"], "log_tail_styled": [styled]}],
    });
    let wait = json!({
        "lane": "acme@0", "unit": "api", "state": "failed", "ready": false, "failed": ["api"],
        "exit_code": 1, "log_tail": ["Error: boom"], "log_tail_styled": [styled],
    });
    for (method, data) in [(Method::Start, &start), (Method::Wait, &wait)] {
        let text = colored_runtime()
            .reporter()
            .result(&Report::new(method, data))
            .expect("render")
            .stdout;
        assert!(text.contains(styled), "{method:?}: {text:?}");
        for mode in [OutputMode::Human, OutputMode::Plain, OutputMode::Agent] {
            let text = runtime(mode)
                .reporter()
                .result(&Report::new(method, data))
                .expect("render")
                .stdout;
            assert!(!text.contains('\u{1b}'), "{method:?} {mode:?}: {text:?}");
            assert!(
                text.contains("Error: boom"),
                "{method:?} {mode:?}: {text:?}"
            );
        }
    }
}

/// Splits [`render_text`] output into its human, plain and agent parts.
fn modes(text: &str) -> Vec<&str> {
    text.split("--- ").filter(|part| !part.is_empty()).collect()
}

#[test]
/// People see the display name and `running` for a unit without a readiness
/// check; plain and agent output keep the key and the state word.
fn human_status_shows_display_names_and_running() {
    let mut api = unit("api", "ready");
    api["display_name"] = json!("Billing API");
    api["ready_check"] = json!("started");
    let mut web = unit("web", "ready");
    web["ready_check"] = json!("tcp");
    let data = json!({"items": [lane(Some(2), "feat/billing", "running", vec![api, web])],
                      "truncated": false, "next_cursor": null});
    let text = render_text(Method::Status, &data);
    let parts = modes(&text);
    let human = parts[0];
    assert!(
        human.contains("Billing API") && human.contains("running"),
        "{human}"
    );
    assert!(!human.contains(" api "), "{human}");
    for other in &parts[1..] {
        assert!(!other.contains("Billing API"), "{other}");
    }
}

#[test]
/// An idle lane's status says nothing runs and names the start command; agents
/// already read the `idle` word.
fn status_of_idle_lanes_says_nothing_runs() {
    let one = json!({"items": [lane(Some(1), "main", "idle", vec![unit("api", "idle")])]});
    let rendered = render_text(Method::Status, &one);
    let parts = modes(&rendered);
    for text in &parts[..2] {
        assert!(
            text.contains("not running; next: devlanes start --lane acme@1"),
            "{text}"
        );
    }
    assert!(!parts[2].contains("next:"), "{}", parts[2]);
    let two = json!({"items": [
        lane(Some(1), "main", "idle", vec![]),
        lane(Some(2), "feat/billing", "idle", vec![]),
    ]});
    assert!(render_text(Method::Status, &two).contains("nothing is running"));
    let mut shell = lane(Some(1), "main", "idle", vec![]);
    shell["needs_env"] = json!(true);
    let text = render_text(Method::Status, &json!({"items": [shell]}));
    assert!(!text.contains("not running"), "{text}");
    let running = json!({"items": [lane(Some(1), "main", "running", vec![unit("api", "ready")])]});
    assert!(!render_text(Method::Status, &running).contains("not running"));
}

#[test]
/// A start that found everything up says so instead of looking like a fresh
/// start, unless it ran a setup entry or task.
fn start_of_a_running_lane_says_already_running() {
    let mut data = json!({
        "lane": "acme@2", "branch": "feat/billing", "started": [],
        "already_running": ["acme@2:api"], "whole_lane": false, "ready": true, "timed_out": false,
        "failures": [], "skipped_tasks": [], "units": [unit("api", "ready")],
    });
    let text = render_text(Method::Start, &data);
    let parts = modes(&text);
    assert!(
        parts[0].contains("already running; nothing was started"),
        "{text}"
    );
    assert!(
        parts[2].contains("already running (nothing started)"),
        "{text}"
    );
    data["ran"] = json!(["acme@2:setup.cache"]);
    let text = render_text(Method::Start, &data);
    assert!(!text.contains("already running"), "{text}");
    // The first line of each part names its mode.
    let header = modes(&text)[2].lines().nth(1).unwrap_or_default();
    assert!(header.ends_with(", ran setup.cache"), "{text}");
}

#[test]
/// A lookup of a port's holder the daemon gave up (`holder_unknown`) is worded
/// as unknown in every text mode, never as no other process or no holder.
fn a_holder_lookup_given_up_is_worded_as_unknown() {
    let why = json!({"lane": "acme@2", "unit": "admin", "state": "idle", "reasons": [
        {"code": "port_in_use", "data": {"port": 20102, "pid": null, "holder_unknown": true}},
    ]});
    let errors = json!({"items": [
        {"lane": "acme@2", "unit": "admin", "state": "failed", "exit_code": 1, "crashes": 1,
         "reason": null, "error_lines": [],
         "port_conflicts": [{"port": 20102, "pid": null, "holder_unknown": true}]},
    ], "truncated": false, "next_cursor": null});
    let doctor = json!({"proxy": {"http": {
        "bound": true, "port": 80, "fallback_reason": null, "serving": true, "holder_unknown": true,
    }}});
    for (method, data, says) in [
        (
            Method::Why,
            why,
            "port 20102 is taken; could not find out in time which process holds it",
        ),
        (
            Method::Errors,
            errors,
            "port 20102 is held; could not find out in time which process holds it",
        ),
        (
            Method::Doctor,
            doctor,
            "http on port 80; could not find out in time whether another process listens there too",
        ),
    ] {
        let text = render_text(method, &data);
        for mode in modes(&text) {
            assert!(mode.contains(says), "{method:?}: {text}");
        }
    }
}

#[test]
/// A proxy line whose holder lookup was given up and the peer-to-peer group
/// stand side by side: the proxy group comes first, the skipped proxy line never
/// fails doctor, a box fault in the `p2p` group still does, and `--json`
/// keeps both.
fn a_given_up_holder_lookup_and_the_p2p_group_stay_apart() {
    let proxy = json!({"http": {
        "bound": true, "port": 80, "fallback_reason": null, "serving": true, "holder_unknown": true,
    }});
    let report = json!({
        "relays": 2, "checked": true, "relays_answered": 2, "udp_v4": true, "udp_v6": false,
        "varies_by_destination_v4": false, "varies_by_destination_v6": null,
        "port_mapping": false, "relay_connected": true, "relay": "relay1.devlanes.run",
        "relay_latency_ms": 20, "captive_portal": false,
    });
    let likely = json!({"checked_now": true, "outlook": "likely", "reason": null,
        "ports_unknown": null, "report": report, "clients": 0, "listening": false,
        "listen_error": null, "load_failed": false});
    let mut not_listening = likely.clone();
    not_listening["clients"] = json!(2);
    not_listening["listen_error"] = json!("peer-to-peer key: denied");
    let proxy_line =
        "http on port 80; could not find out in time whether another process listens there too";
    for (name, p2p, p2p_line, exit) in [
        (
            "likely",
            likely,
            "nothing on this machine's network blocks direct connections",
            0,
        ),
        (
            "not listening",
            not_listening,
            "this box is not listening: peer-to-peer key: denied",
            1,
        ),
    ] {
        let data = json!({"running": false, "proxy": proxy, "p2p": p2p});
        // Human output keeps the groups in order; agent output sorts by
        // severity, so a failing `p2p` line comes before the skipped proxy.
        for mode in [OutputMode::Human, OutputMode::Agent] {
            let text = doctor_in(mode, &data);
            let (Some(proxy_at), Some(p2p_at)) = (text.find(proxy_line), text.find(p2p_line))
            else {
                panic!("{name}: {text}");
            };
            let proxy_first = mode == OutputMode::Human || exit == 0;
            assert_eq!(proxy_at < p2p_at, proxy_first, "{name}: {text}");
        }
        let rendered = runtime(OutputMode::Json)
            .reporter()
            .result(&Report::new(Method::Doctor, &data))
            .expect("render");
        assert_eq!(rendered.exit_code, exit, "{name}");
        let json: Value = serde_json::from_str(&rendered.stdout).expect("json");
        assert_eq!(json["proxy"]["http"]["holder_unknown"], true, "{name}");
        assert_eq!(json["p2p"]["outlook"], "likely", "{name}");
    }
}

#[test]
fn doctor_says_how_to_recreate_an_unconstrained_ca() {
    let data = json!({
        "ca": {
            "present": true, "kind": "devlanes", "path": "/home/u/.devlanes/ca/ca.pem",
            "name_constrained": false,
            "hint": "the devlanes CA has no name constraints",
            "fix": "devlanes setup --remove && rm -r /home/u/.devlanes/ca && devlanes setup && devlanes daemon restart",
        },
    });
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains("the devlanes CA has no name constraints"),
        "{text}"
    );
    assert!(text.contains("rm -r /home/u/.devlanes/ca"), "{text}");
    let constrained = json!({"ca": {"present": true, "path": "/x/ca.pem", "name_constrained": true, "hint": null}});
    assert!(!render_text(Method::Doctor, &constrained).contains("name constraints"));
}

#[test]
fn doctor_reports_a_missing_java_trust_store() {
    let data = json!({
        "ca": {
            "present": true, "path": "/x/ca.pem", "name_constrained": true, "hint": null,
            "truststore_error": "trust store has no readable certificate",
        },
    });
    let text = render_text(Method::Doctor, &data);
    assert!(
        text.contains("JVMs do not trust the CA: trust store has no readable certificate"),
        "{text}"
    );
    assert!(text.contains("fix: devlanes daemon restart"), "{text}");
    let written = json!({"ca": {"present": true, "path": "/x/ca.pem", "truststore_error": null}});
    assert!(!render_text(Method::Doctor, &written).contains("JVMs"));
}

#[test]
fn doctor_shows_release_facts_and_the_upgrade_command() {
    let release = |update_available: bool, daemon: &str| {
        json!({"release": {
            "version": "0.2.1", "build": "v0.2.1", "daemon_version": daemon,
            "install_method": "Homebrew", "entry": "/opt/homebrew/opt/devlanes/bin/devlanes",
            "command": "brew upgrade devlanes-run/tap/devlanes",
            "check": "ok", "check_off_reason": null, "mode": "notify",
            "source": "homebrew", "latest": "0.3.0", "checked_at": null,
            "bump": update_available.then_some("minor"), "update_available": update_available,
        }})
    };
    let text = render_text(Method::Doctor, &release(true, "0.2.1"));
    assert!(
        text.contains("devlanes 0.2.1 (release build v0.2.1), installed with Homebrew"),
        "{text}"
    );
    assert!(
        text.contains("runs from /opt/homebrew/opt/devlanes/bin/devlanes"),
        "{text}"
    );
    assert!(
        text.contains(
            "devlanes 0.3.0 is available with breaking changes, read from homebrew, updates.mode: notify"
        ),
        "{text}"
    );
    assert!(
        text.contains("fix: brew upgrade devlanes-run/tap/devlanes"),
        "{text}"
    );
    assert!(!text.contains("the daemon runs"), "{text}");

    let text = render_text(Method::Doctor, &release(false, "0.2.0"));
    assert!(
        text.contains("latest release 0.3.0, read from homebrew"),
        "{text}"
    );
    assert!(
        text.contains("the daemon runs 0.2.0, this CLI is 0.2.1"),
        "{text}"
    );
    assert!(
        text.contains("devlanes daemon restart when convenient (it stops services)"),
        "{text}"
    );

    let off = json!({"release": {"version": "0.2.1", "build": "local", "install_method": "install.sh",
        "check": "off", "check_off_reason": "config"}});
    let text = render_text(Method::Doctor, &off);
    assert!(text.contains("(local build)"), "{text}");
    assert!(
        text.contains("release checks are off (updates.mode: disable)"),
        "{text}"
    );
    let local = json!({"release": {"version": "0.2.1", "build": "local", "install_method": "a project dependency, in /work/acme/package.json",
        "check": "off", "check_off_reason": "local", "mode": "notify"}});
    let text = render_text(Method::Doctor, &local);
    assert!(
        text.contains("release checks are off for a project dependency"),
        "{text}"
    );
}

/// Windows doctor deletes `devlanes.exe.old-*` copies and states what it did.
#[test]
fn doctor_reports_old_executables() {
    let copies = json!({
        "removed": ["C:/p/devlanes.exe.old-1", "C:/p/devlanes.exe.old-2"],
        "in_use": ["C:/p/devlanes.exe.old-3"],
    });
    let release = json!({"release": {"version": "0.2.1", "build": "local",
        "install_method": "install.ps1", "check": "off", "check_off_reason": "config",
        "old_copies": copies}});
    let text = render_text(Method::Doctor, &release);
    assert!(
        text.contains("deleted 2 old executables left by an upgrade"),
        "{text}"
    );
    assert!(
        text.contains("old executable C:/p/devlanes.exe.old-3 still runs; doctor deletes it after devlanes daemon restart"),
        "{text}"
    );
    assert!(!text.contains("fail release"), "{text}");
}

#[test]
fn leftover_processes_get_a_one_line_note() {
    let pg = json!([{"pid": 4242, "command": "pg_ctl"}]);
    let run = json!({
        "task": "boot", "lane": "acme@2", "unit": null, "interactive": false,
        "exit_code": 0, "state": "exited",
        "leftovers": [{"unit": "db", "left_running": pg}, {"unit": "boot", "escaped": [{"pid": 51, "command": "node"}]}],
    });
    let text = render_text(Method::Run, &run);
    assert!(
        text.contains("  db: left running: pg_ctl (pid 4242)"),
        "{text}"
    );
    assert!(text.contains("  escaped: node (pid 51)"), "{text}");

    let mut start = start_result();
    start["leftovers"] = json!([{"unit": "setup.db", "left_running": pg}]);
    let text = render_text(Method::Start, &start);
    assert_eq!(
        text.matches("setup.db: left running: pg_ctl (pid 4242)")
            .count(),
        3,
        "{text}"
    );

    let mut task = unit("db-start", "exited");
    task["kind"] = json!("task");
    task["left_running"] = pg.clone();
    let mut status = lane(
        Some(2),
        "feat/billing",
        "running",
        vec![unit("api", "ready"), task],
    );
    status["containers"] = json!([
        {"name": "postgres", "ports": {"default": 20150}, "cpu_percent": 1.5, "memory_bytes": 52_000_000},
        {"name": "redis", "ports": {}, "shared": true, "cpu_percent": 0.5, "memory_bytes": 8_000_000},
        {"name": "s3mock", "ports": {"default": 19090}, "shared": true, "cpu_percent": 0.1,
         "memory_bytes": 9_000_000, "urls": ["https://s3.acme2.localhost"]},
        {"name": "mail", "ports": {}},
    ]);
    let text = render_text(Method::Status, &json!({"items": [status]}));
    assert!(
        text.contains("db-start: left running: pg_ctl (pid 4242)"),
        "{text}"
    );
    let human = text.split("--- plain").next().unwrap_or_default();
    assert!(human.contains("postgres  container"), "{human}");
    assert!(human.contains("redis     shared container"), "{human}");
    // A container's `infra.hosts` URL fills the URL column like a service's.
    let s3 = human
        .lines()
        .find(|line| line.contains("s3mock"))
        .unwrap_or_default();
    assert!(s3.contains("https://s3.acme2.localhost"), "{human}");
    assert!(
        !human.contains("mail"),
        "unsampled containers stay out\n{human}"
    );

    let why = json!({
        "lane": "acme@2", "unit": "db-start", "state": "stopped", "reasons": [],
        "left_running": pg,
    });
    let text = render_text(Method::Why, &why);
    assert!(text.contains("  left running: pg_ctl (pid 4242)"), "{text}");
}

#[test]
fn agent_status_lines_start_with_a_stable_lowercase_word() {
    let words = [
        "ready",
        "failed",
        "stopped",
        "starting",
        "idle",
        "running",
        "unassigned",
        "queued",
        "exited",
        "started",
        "created",
        "cleaned",
        "warn",
        "next:",
    ];
    for (name, method, data) in fixtures() {
        if !matches!(
            method,
            Method::Start
                | Method::Stop
                | Method::Wait
                | Method::Errors
                | Method::Why
                | Method::Exec
        ) {
            continue;
        }
        let rendered = runtime(OutputMode::Agent)
            .reporter()
            .result(&Report::new(method, &data))
            .expect("render");
        // Indented detail lines and "no ..." notices are not status lines.
        for line in rendered
            .stdout
            .lines()
            .filter(|line| !line.starts_with(' ') && !line.starts_with("no "))
        {
            let first = line.split(' ').next().unwrap_or_default();
            assert!(
                words.contains(&first) || line.starts_with("acme@"),
                "{name}: {line:?} does not start with a stable word"
            );
        }
    }
}

#[test]
fn human_status_colors_unit_names_by_tag_and_failures_red() {
    let cli = Cli::parse_from(["devlanes"]);
    let colored = Runtime::resolve(
        &cli,
        Signals {
            env_output: Some("human".into()),
            stdout_tty: true,
            ..Signals::default()
        },
    )
    .expect("runtime");
    let mut api = unit("api", "ready");
    api["color"] = json!("blue");
    let mut admin = unit("admin", "failed");
    admin["color"] = json!("green");
    let data = json!({"items": [lane(Some(2), "feat/billing", "failed", vec![api, admin])],
        "truncated": false, "next_cursor": null});
    let human = colored
        .reporter()
        .result(&Report::new(Method::Status, &data))
        .expect("render")
        .stdout;
    assert!(human.contains("\x1b[34mapi\x1b[0m"), "{human:?}");
    assert!(human.contains("\x1b[31madmin\x1b[0m"), "{human:?}");
    let plain = runtime(OutputMode::Plain)
        .reporter()
        .result(&Report::new(Method::Status, &data))
        .expect("render")
        .stdout;
    assert!(!plain.contains('\x1b'));
}

/// Frozen and throttled are quiet states: dim, never the warning yellow.
#[test]
fn human_status_dims_idle_units_and_lanes() {
    let cli = Cli::parse_from(["devlanes"]);
    let colored = Runtime::resolve(
        &cli,
        Signals {
            env_output: Some("human".into()),
            stdout_tty: true,
            ..Signals::default()
        },
    )
    .expect("runtime");
    let mut api = unit("api", "ready");
    api["power"] = json!("frozen");
    let mut worker = unit("worker", "ready");
    worker["power"] = json!("throttled");
    let mut idle = lane(Some(2), "feat/billing", "running", vec![api, worker]);
    idle["power"] = json!({"level": "frozen", "since_ms": 0});
    let human = colored
        .reporter()
        .result(&Report::new(Method::Status, &json!({"items": [idle]})))
        .expect("render")
        .stdout;
    assert!(human.contains("\x1b[2mfrozen\x1b[0m"), "{human:?}");
    assert!(human.contains("\x1b[2mthrottled\x1b[0m"), "{human:?}");
    assert!(
        human.contains("\x1b[32mrunning\x1b[0m \x1b[2mfrozen "),
        "{human:?}"
    );
    assert!(!human.contains("\x1b[33m"), "{human:?}");
}

#[test]
fn agent_output_stays_within_the_budget() {
    let units: Vec<Value> = (0..600)
        .map(|i| unit(&format!("svc-{i}"), "ready"))
        .collect();
    let data = json!({"items": [lane(Some(2), "feat/billing", "running", units)], "truncated": false, "next_cursor": null});
    let rendered = runtime(OutputMode::Agent)
        .reporter()
        .result(&Report::new(Method::Status, &data))
        .expect("render");
    assert!(
        rendered.stdout.len() <= DEFAULT_BUDGET,
        "{}",
        rendered.stdout.len()
    );
    assert!(rendered.stdout.contains("truncated; more: devlanes status"));
}

#[test]
/// A config bigger than the budget ends with the command that prints all of it,
/// for the same lane when the caller passes it.
fn agent_debug_config_is_cut_with_a_continuation() {
    let services: serde_json::Map<String, Value> = (0..1000)
        .map(|i| {
            (
                format!("svc-{i}"),
                json!({"run": format!("serve --port {i}")}),
            )
        })
        .collect();
    let data = json!({"project": "acme", "lane": "acme@2", "files": [], "config": {"project": "acme", "services": services}});
    let reporter = runtime(OutputMode::Agent).reporter();
    let rendered = reporter
        .result(&Report::new(Method::ConfigShow, &data))
        .expect("render");
    assert!(
        rendered.stdout.len() <= DEFAULT_BUDGET,
        "{}",
        rendered.stdout.len()
    );
    assert!(
        rendered
            .stdout
            .ends_with("truncated; more: devlanes debug config --budget 1048576\n"),
        "{}",
        rendered.stdout
    );
    let more = Hint::command(["debug", "config", "--budget", "1048576", "--lane", "acme@2"]);
    let rendered = reporter
        .result(&Report::new(Method::ConfigShow, &data).with_more(more))
        .expect("render");
    assert!(
        rendered
            .stdout
            .ends_with("truncated; more: devlanes debug config --budget 1048576 --lane acme@2\n"),
        "{}",
        rendered.stdout
    );
}

#[test]
fn start_progress_prints_finished_steps_once() {
    let mut output = String::new();
    let reporter = runtime(OutputMode::Plain).reporter();
    for (event, data) in [
        (
            "lane.phase",
            json!({"lane": "acme@2", "phase": "infra", "state": "started"}),
        ),
        (
            "lane.phase",
            json!({"lane": "acme@2", "phase": "infra", "state": "done"}),
        ),
        (
            "lane.phase",
            json!({"lane": "acme@2", "phase": "setup", "state": "skipped", "reason": {"code": "no_setup", "data": {}}}),
        ),
        (
            "task",
            json!({"lane": "acme@2", "task": "migrate", "state": "exited", "exit_code": 0}),
        ),
        // The start's deadline passed before this after-services task ran.
        (
            "task",
            json!({"lane": "acme@2", "task": "seed", "state": "skipped", "reason": {"code": "timed_out"}}),
        ),
        ("unit.changed", json!({"unit": unit("api", "ready")})),
        (
            "lane.phase",
            json!({"lane": "acme@2", "phase": "services", "state": "failed", "reason": {"code": "unit_failed", "data": {"lane": "acme@2", "unit": "admin"}}}),
        ),
    ] {
        let event = Event {
            seq: 1,
            event: event.into(),
            data,
        };
        output.push_str(&reporter.event(Method::Start, &event).expect("event").stdout);
    }
    insta::assert_snapshot!("render_start_progress", output);
    assert!(
        runtime(OutputMode::Agent)
            .reporter()
            .event(
                Method::Start,
                &Event {
                    seq: 1,
                    event: "lane.phase".into(),
                    data: json!({"lane": "acme@2", "phase": "infra", "state": "done"})
                }
            )
            .expect("event")
            .stdout
            .is_empty()
    );
}

/// A current helper and a valid user config show as ok; a failed /etc/hosts write
/// that already blames the outdated helper is not repeated by the helper check.
#[test]
fn doctor_helper_and_user_config_checks() {
    let data = json!({
        "hosts": {"mode": "auto", "probe": "loopback", "state": "applied", "names": 2, "last_error": null,
                  "helper": {"state": "ok", "level": "ok", "installed": "0.2.0", "revision": 1, "required": 1}},
        "user_config": {"path": "/home/u/.devlanes/config.yaml", "valid": true, "error": null, "warnings": []},
    });
    let text = render_text(Method::Doctor, &data);
    assert!(text.contains("ok hosts: hosts helper 0.2.0"), "{text}");
    assert!(
        text.contains("ok config: user config /home/u/.devlanes/config.yaml"),
        "{text}"
    );
    let failed = json!({"hosts": {"mode": "auto", "state": "failed",
        "last_error": {"code": "helper_revision_outdated", "message": "The installed hosts helper is revision 1 and devlanes needs 2."},
        "helper": {"state": "outdated", "level": "warning", "installed": "0.1.0", "revision": 1, "required": 2}}});
    let text = render_text(Method::Doctor, &failed);
    assert!(!text.contains("helper is revision 1, devlanes"), "{text}");
    assert!(text.contains("fix: devlanes setup"), "{text}");
}

/// The resolver strategy's DNS server and the OS resolver file, from `dns`.
#[test]
fn doctor_checks_the_dns_server_and_the_resolver_file() {
    let dns = |file: Value, running: bool| {
        json!({"dns": {"tld": "test", "listen": "127.0.0.1:15353", "running": running,
            "error": if running { Value::Null } else { json!("address in use") },
            "resolver_file": file}})
    };
    let ok = dns(
        json!({"path": "/etc/resolver/test", "installed": true, "matches": true}),
        true,
    );
    let text = render_text(Method::Doctor, &ok);
    assert!(
        text.contains(
            "ok dns: DNS server for .test on 127.0.0.1:15353, resolver file /etc/resolver/test"
        ),
        "{text}"
    );
    let missing = dns(
        json!({"path": "/etc/resolver/test", "installed": false, "matches": false}),
        true,
    );
    let text = render_text(Method::Doctor, &missing);
    assert!(
        text.contains(
            "warn dns: .test lookups do not reach the devlanes DNS server: nothing at /etc/resolver/test"
        ),
        "{text}"
    );
    assert!(text.contains("fix: devlanes setup"), "{text}");
    let down = dns(Value::Null, false);
    let checks = doctor_checks_of(&down);
    let check = checks.iter().find(|c| c.group == "dns").expect("dns check");
    assert_eq!(check.state, DoctorState::Fail);
    assert_eq!(
        check.text,
        "DNS server for .test is not running on 127.0.0.1:15353: address in use"
    );
    // Without the resolver strategy there is nothing to say.
    assert!(
        !doctor_checks_of(&json!({}))
            .iter()
            .any(|c| c.group == "dns")
    );
    // Other clients get the same lines, minus this command's output mode.
    assert!(!checks.iter().any(|c| c.group == "output"));
}

/// Windows reports an NRPT rule (`kind: nrpt`) where Unix has a resolver
/// file, plus Group Policy rules and other rules covering the TLD.
#[test]
fn doctor_names_the_nrpt_rule_on_windows() {
    let key = r"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Services\Dnscache\Parameters\DnsPolicyConfig\devlanes-test";
    let dns = |file: Value| {
        json!({"dns": {"tld": "test", "listen": "127.53.0.1:53", "running": true,
            "error": null, "resolver_file": file}})
    };
    let rule = |state: &str, policy: bool, foreign: Value| {
        json!({"kind": "nrpt", "path": key, "state": state,
            "installed": state != "missing", "matches": state == "installed",
            "foreign": foreign, "group_policy": policy})
    };
    let lines = |file: Value| -> Vec<String> {
        doctor_checks_of(&dns(file))
            .into_iter()
            .filter(|check| check.group == "dns")
            .map(|check| check.text)
            .collect()
    };
    assert_eq!(
        lines(rule("missing", false, json!([]))),
        [format!(
            ".test lookups do not reach the devlanes DNS server: no NRPT rule at {key}"
        )]
    );
    assert_eq!(
        lines(rule("installed", false, json!([]))),
        [format!(
            "DNS server for .test on 127.53.0.1:53, NRPT rule {key}"
        )]
    );
    assert_eq!(
        lines(rule("outdated", false, json!([]))),
        [format!(
            "{key} sends .test lookups elsewhere, not to 127.53.0.1:53"
        )]
    );
    let blocked = lines(rule("installed", true, json!(["{guid}"])));
    assert_eq!(blocked.len(), 3, "{blocked:?}");
    assert_eq!(
        blocked[1],
        "Group Policy sets NRPT rules on this machine, so Windows ignores the devlanes rule; ask an administrator for a rule sending .test to 127.53.0.1"
    );
    assert_eq!(
        blocked[2],
        "another NRPT rule also covers .test ({guid}) and may take its lookups"
    );
    assert_eq!(
        lines(json!({"kind": "nrpt", "error": "cannot read the NRPT: access denied"})),
        ["cannot check the NRPT rule for .test: cannot read the NRPT: access denied"]
    );
}

/// Windows writes no hosts file: doctor shows the `*.localhost` probe instead
/// of the helper.
#[test]
fn doctor_shows_the_windows_localhost_probe() {
    let hosts = |mode: &str, probe: Value| {
        let data = json!({"hosts": {"mode": mode, "probe": probe, "state": "native",
            "names": null, "desired": 0, "skipped": 0, "last_error": null,
            "tld_error": null, "helper": null}});
        doctor_checks_of(&data)
            .into_iter()
            .filter(|check| check.group == "hosts")
            .collect::<Vec<_>>()
    };
    let ok = hosts("auto", json!("loopback"));
    assert_eq!(ok.len(), 1);
    assert_eq!(ok[0].state, DoctorState::Ok);
    assert_eq!(
        ok[0].text,
        "*.localhost resolves to loopback; no hosts file entries needed"
    );
    let never = hosts("never", Value::Null);
    assert_eq!(
        never[0].text,
        "hosts file fallback never; devlanes writes no hosts file entries on Windows"
    );
    let failed = hosts("always", json!("fails"));
    assert_eq!(failed[0].state, DoctorState::Warn);
    assert!(
        failed[0].text.contains("failed at daemon start"),
        "{}",
        failed[0].text
    );
}

/// `lane.warning` events are one line in every mode; outside a start they name the lane.
#[test]
fn lane_warning_events_are_one_line() {
    let event = Event {
        seq: 1,
        event: "lane.warning".into(),
        data: json!({"lane": "acme@2", "code": "host_outside_ca", "data": {
            "lane": "acme@2", "unit": "api", "host": "api.example.com",
            "permitted": ["localhost"], "suggestion": "api.acme.test",
        }}),
    };
    let mut output = String::new();
    for mode in [OutputMode::Human, OutputMode::Plain, OutputMode::Agent] {
        for method in [Method::Start, Method::Subscribe] {
            output.push_str(
                &runtime(mode)
                    .reporter()
                    .event(method, &event)
                    .expect("event")
                    .stdout,
            );
        }
    }
    insta::assert_snapshot!(output, @r"
    ! api.example.com is outside the CA's names; HTTPS will fail; try api.acme.test
    ! acme@2: api.example.com is outside the CA's names; HTTPS will fail; try api.acme.test
    warn api.example.com is outside the CA's names; HTTPS will fail; try api.acme.test
    warn acme@2: api.example.com is outside the CA's names; HTTPS will fail; try api.acme.test
    warn acme@2: api.example.com is outside the CA's names; HTTPS will fail; try api.acme.test
    ");
    // Agents see a start's warnings once, in its result.
}

#[test]
fn daemon_errors_are_worded_with_hints() {
    let errors = [
        RpcError::new(
            "not_found",
            json!({"reference": "acme@9", "candidates": ["acme@0", "acme@2"]}),
            3,
        ),
        RpcError::new(
            "ambiguous",
            json!({"reference": "feat", "candidates": ["acme@feat", "shop@feat"]}),
            3,
        ),
        RpcError::new(
            "confirmation_required",
            json!({"lane": "acme@2", "flag": "--yes"}),
            2,
        ),
        RpcError::new(
            "confirmation_required",
            json!({"task": "reset", "prompt": "Drop the database?", "flag": "--yes"}),
            2,
        ),
        RpcError::new("terminal_required", json!({"task": "console"}), 2),
        RpcError::new(
            "project_name_taken",
            json!({"project": "acme", "other": "/work/other-acme", "message": "project `acme` is already used by /work/other-acme; give this one another `project:`"}),
            1,
        ),
        RpcError::new(
            "config_names_other_project",
            json!({"project": "acme-next", "message": "the project file here now names project `acme-next`; this lane keeps its ports and data until `devlanes lane gc --yes` collects it"}),
            1,
        ),
        RpcError::new(
            "config_names_other_project",
            json!({"project": "acme-next", "lane": "acme@2", "message": "the project file now names `acme-next`"}),
            1,
        ),
        RpcError::new(
            "duplicate_project_name",
            json!({"project": "acme", "file": "devlanes.prod.yaml", "other": "devlanes.yaml", "message": "both files name `acme`"}),
            1,
        ),
        // An unknown `-p`: the daemon only marks it with `hint`; its prose stays out.
        RpcError::new(
            "not_found",
            json!({"reference": "acme-prod", "candidates": [], "hint": "name the file with --file first"}),
            3,
        ),
        RpcError::new(
            "port_in_use_by_lane",
            json!({"port": 5173, "lane": "shop@1", "unit": "web"}),
            1,
        ),
        RpcError::new(
            "docker_unavailable",
            json!({"message": "no Docker engine is reachable"}),
            1,
        ),
        RpcError::new(
            "infra_unknown",
            json!({"lane": "acme@2", "keys": [{"key": "DATABASE_URL", "infra": "postgres"}]}),
            1,
        ),
        RpcError::new("timeout", json!({"lane": "acme@2", "unit": "api"}), 124),
        RpcError::new(
            "timeout",
            json!({"lane": "acme@2", "unit": "job", "state": "running", "timeout_ms": 5000}),
            124,
        ),
        RpcError::new(
            "ready_log_failed",
            json!({"lane": "acme@2", "unit": "worker", "check": "log", "message": "the log writer stopped"}),
            1,
        ),
        RpcError::new("not_supported_yet", json!({"feature": "remote unlock"}), 1),
        RpcError::new(
            "config_error",
            json!({"message": "unknown field `serivces`", "file": "devlanes.yaml", "line": 2, "column": 1}),
            1,
        ),
        RpcError::new("needs_env", json!({"lane": "acme@2"}), 1),
        RpcError::new(
            "unresolved_value",
            json!({"lane": "acme@2", "path": "global_env.API_TOKEN", "message": "undefined value (devlanes.yaml:4:14)"}),
            1,
        ),
        RpcError::new(
            "protocol_mismatch",
            json!({"protocol": 7, "client_protocol": 8, "version": "0.2.0", "build_id": "a1b2c3", "managed_processes": 6}),
            4,
        ),
        RpcError::new(
            "protocol_mismatch",
            json!({"protocol": 7, "client_protocol": 8, "version": "0.2.0", "build_id": "a1b2c3", "managed_processes": 0}),
            4,
        ),
        RpcError::new("start_cancelled", json!({"lane": "acme@2"}), 1),
        RpcError::new(
            "no_config",
            json!({"path": "/work/acme/src", "searched_to": "/work/acme"}),
            3,
        ),
        RpcError::new(
            "unknown_profile",
            json!({"profile": "e2r", "candidates": ["dev", "e2e", "full"]}),
            2,
        ),
        RpcError::new(
            "unknown_profile",
            json!({"profile": "staging", "candidates": ["dev", "e2e"]}),
            2,
        ),
        RpcError::new("port_error", json!({"unit": "api", "port": "metrics"}), 1),
        RpcError::new(
            "unit_running",
            json!({"lane": "acme@2", "unit": "probe"}),
            1,
        ),
        RpcError::new("worktree_missing", json!({"path": "/work/gone"}), 3),
        // Units without a lane went to the request's lane, found none, or (from an
        // older daemon) are not described.
        RpcError::new(
            "mixed_lanes",
            json!({"units": ["2:api", "web"], "lanes": ["acme@2", "acme@1"], "bare_lane": "acme@1"}),
            2,
        ),
        RpcError::new(
            "mixed_lanes",
            json!({"units": ["2:api", "web"], "lanes": ["acme@2"], "bare_lane": null}),
            2,
        ),
        RpcError::new("mixed_lanes", json!({"units": ["1:api", "2:web"]}), 2),
        RpcError::new(
            "phase_failed",
            json!({"lane": "acme@2", "phase": "setup", "error": {"code": "task_failed", "data": {"task": "migrate", "exit_code": 2}}}),
            1,
        ),
        RpcError::new(
            "start_failed",
            json!({"lane": "acme@2", "units": ["acme@2:api"]}),
            1,
        ),
        RpcError::new(
            "unsafe_home",
            json!({"path": "/home/u/.devlanes", "problem": "mode", "mode": "755"}),
            4,
        ),
        RpcError::new(
            "spawn_failed",
            json!({"program": "missing-cmd", "message": "No such file or directory (os error 2)"}),
            127,
        ),
        RpcError::new(
            "lane_running",
            json!({"lane": "acme@2", "units": ["api", "worker"]}),
            1,
        ),
        RpcError::new(
            "daemon_stopping",
            json!({"message": "the daemon is shutting down; retry once it is gone"}),
            4,
        ),
        RpcError::new(
            "daemon_start_stalled",
            json!({"step": "proxy", "log": "/home/u/.devlanes/logs/daemon.log", "waited_s": 30}),
            4,
        ),
        RpcError::new(
            "daemon_start_stalled",
            json!({"log": "/home/u/.devlanes/logs/daemon.log", "waited_s": 30}),
            4,
        ),
        RpcError::new(
            "name_taken",
            json!({"name": "api", "kind": "service", "lane": "acme@2"}),
            2,
        ),
        RpcError::new(
            "name_taken",
            json!({"name": "seed", "kind": "task", "lane": "acme@2"}),
            2,
        ),
        RpcError::new(
            "name_taken",
            json!({"name": "pgadmin", "kind": "external", "lane": "acme@2"}),
            2,
        ),
        RpcError::new(
            "name_taken",
            json!({"name": "review", "project": "acme", "kind": "lane", "lane": "acme@2"}),
            1,
        ),
        RpcError::new(
            "invalid_reference",
            json!({"reference": "main", "message": "a lane name uses letters, digits, `-`, `_` and `.`, is not a number, and is not main or lane<N>"}),
            2,
        ),
        // A unit selector that is a lane's number: `stop 1`.
        RpcError::new(
            "not_found",
            json!({"reference": "1", "candidates": ["acme@0:web"], "names_lane": "acme@1"}),
            3,
        ),
        RpcError::new(
            "external_unit",
            json!({"unit": "pgadmin", "lane": "acme@2"}),
            2,
        ),
        RpcError::new(
            "response_too_large",
            json!({"limit_bytes": 16_777_216, "message": "a message exceeded the 16 MiB frame limit"}),
            1,
        ),
        RpcError::new("client_disconnected", Value::Null, 4),
        RpcError::new("lane_not_running", json!({"lane": "acme@2"}), 1),
        RpcError::new("lane_busy", json!({"lane": "acme@2"}), 1),
        RpcError::new(
            "lane_runs_task",
            json!({"lane": "acme@2", "units": ["docsrv"]}),
            1,
        ),
        RpcError::new(
            "lane_keep_awake",
            json!({"lane": "acme@2", "units": ["worker.1", "worker.2", "queue"], "services": ["worker", "queue"]}),
            1,
        ),
        RpcError::new(
            "lane_has_orphans",
            json!({"lane": "acme@2", "units": ["bg"]}),
            1,
        ),
        RpcError::new(
            "idle_failed",
            json!({"lane": "acme@2", "level": "frozen", "message": "api: operation not permitted"}),
            1,
        ),
        RpcError::new("throttle_unsupported", json!({"lane": "acme@2"}), 1),
        RpcError::new(
            "thaw_failed",
            json!({"lane": "acme@2", "level": "normal", "message": "api: no such process"}),
            1,
        ),
        RpcError::new(
            "helper_revision_outdated",
            json!({"message": "The installed hosts helper is revision 1 and devlanes needs 2. Run `devlanes setup` to reinstall it.",
                   "fix": "devlanes setup",
                   "helper": {"state": "outdated", "level": "warning", "installed": "0.1.0", "revision": 1, "required": 2}}),
            1,
        ),
    ];
    let reporter = runtime(OutputMode::Agent).reporter();
    let mut output = String::new();
    for error in &errors {
        let rendered = reporter.error(error, None);
        assert_eq!(rendered.exit_code, error.exit_code);
        assert!(rendered.stdout.is_empty());
        output.push_str(&rendered.stderr);
    }
    insta::assert_snapshot!("render_daemon_errors", output);
}

/// An http readiness timeout names the request and the last status the probe got
/// (only the status from daemons that send no `http_path`); a non-2xx answer without
/// a configured `status` gets the fix instead of the logs hint.
#[test]
fn http_ready_timeouts_name_the_last_answer() {
    let unit = json!({"lane": "acme@2", "unit": "web", "check": "http", "timeout_ms": 60000,
        "expected_port": 20100, "listening": [20100]});
    let with = |extra: Value| {
        let mut data = unit.clone();
        data.as_object_mut()
            .expect("object")
            .extend(extra.as_object().expect("object").clone());
        data
    };
    let errors = [
        RpcError::new(
            "ready_timeout",
            with(
                json!({"http_path": "/-/health", "http_host": "127.0.0.1:20100",
                "last_status": 404, "expected_status": null}),
            ),
            1,
        ),
        RpcError::new(
            "ready_timeout",
            with(json!({"last_status": 302, "expected_status": null})),
            1,
        ),
        RpcError::new(
            "ready_timeout",
            with(json!({"last_status": 404, "expected_status": 200})),
            1,
        ),
        RpcError::new("ready_timeout", with(json!({"expected_status": null})), 1),
        RpcError::new(
            "container_not_ready",
            json!({"container": "db", "check": "http", "timeout_ms": 30000,
                "http_path": "/", "http_host": "db.example.invalid",
                "last_status": 401, "expected_status": null}),
            1,
        ),
    ];
    let reporter = runtime(OutputMode::Agent).reporter();
    let mut output = String::new();
    for error in &errors {
        output.push_str(&reporter.error(error, None).stderr);
    }
    let why = json!({
        "lane": "acme@2", "unit": "web", "state": "failed",
        "reasons": [{"code": "ready_timeout", "data": with(json!({"last_status": 302, "expected_status": null}))}],
    });
    output.push_str(
        &runtime(OutputMode::Agent)
            .reporter()
            .result(&Report::new(Method::Why, &why))
            .expect("render")
            .stdout,
    );
    insta::assert_snapshot!(output, @r"
    error: acme@2:web wasn't ready in time; GET /-/health (Host: 127.0.0.1:20100) answered 404
    hint: use a `ready.http.path` that answers 2xx, set `ready.http.host` if the app routes by hostname, or set `ready.http.status: 404`
    error: acme@2:web wasn't ready in time; last answer 302
    hint: use a `ready.http.path` that answers 2xx, set `ready.http.host` if the app routes by hostname, or set `ready.http.status: 302`
    error: acme@2:web wasn't ready in time; last answer 404, expected 200
    hint: devlanes logs acme@2:web --tail 200
    error: acme@2:web wasn't ready in time
    hint: devlanes logs acme@2:web --tail 200
    error: container db did not pass its http check within 30s; GET / (Host: db.example.invalid) answered 401
    hint: use a `ready.http.path` that answers 2xx, set `ready.http.host` if the app routes by hostname, or set `ready.http.status: 401`
    failed acme@2:web
      did not become ready before the timeout; last answer 302 (use a `ready.http.path` that answers 2xx, set `ready.http.host` if the app routes by hostname, or set `ready.http.status: 302`)
    ");
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .expect("clock")
}

/// A `host.list` item as the daemon sends it: box `host` reached over
/// `transport`, connected for 14 minutes, mirroring `ports` bound ports and
/// `hostnames` routes of `acme@0`.
fn connected_box(host: &str, transport: &str, ports: u16, hostnames: u16) -> Value {
    let port = |index: u16| {
        json!({"port": 20100 + index, "lane": "acme@0", "unit": format!("svc{index}"),
               "kind": "service", "state": "bound", "addresses": ["127.0.0.1"],
               "conflicts": [], "relay": null, "last_error": null})
    };
    let route = |index: u16| {
        json!({"host": format!("svc{index}.acme.localhost"), "port": 20100 + index,
               "lane": "acme@0", "unit": format!("svc{index}"),
               "url": format!("https://svc{index}.acme.localhost"), "state": "ready"})
    };
    json!({
        "host": host, "transport": transport, "state": "connected", "server": "devlanes 0.17.2",
        "connected_since_ms": now_ms() - 14 * 60_000, "https_port": 443, "lanes": 1,
        "ports": (0..ports).map(port).collect::<Vec<_>>(),
        "routes": (0..hostnames).map(route).collect::<Vec<_>>(),
        "skipped_lanes": [], "skipped_hosts": [], "syncs": [], "warnings": [],
        "chosen_lanes": [], "daemon_version": "devlanes 0.17.2",
        "registry": {"lanes": [], "units": []},
        "box": {"version": "0.17.2", "label": "devlanes 0.17.2", "https_port": 443,
                "ports_range": "20000-29999"},
        "proxy": {"https_port": 443, "box_port": null, "open": false},
        "suffixes": ["localhost"],
    })
}

/// `host.list` answering `items`.
fn hosts(items: Vec<Value>) -> Value {
    json!({"items": items, "yielded_local_lanes": [], "truncated": false, "next_cursor": null})
}

/// The daemon's text for a box running a release other than this machine's.
const VERSION_WARNING: &str =
    "the box runs devlanes 0.17.2 and this machine 0.18.0. Install the same release on both.";

/// Box port `port` of `acme@0:db` that `holder` uses here, as the daemon
/// lists it, and the warning the daemon also sends for it.
fn used_port(port: u16, holder: &str) -> (Value, String) {
    let message = format!("port {port} is not mirrored because {holder} uses it here");
    let entry = json!({
        "port": port, "lane": "acme@0", "unit": "db", "kind": "service",
        "state": "in_use", "addresses": [], "relay": null, "last_error": null,
        "conflicts": [{"address": "127.0.0.1", "pid": 4242, "box": null,
                       "holder": holder, "message": message}],
    });
    (entry, message)
}

/// Adds box port `entry` and its `warning` to `item`.
fn add_port(item: &mut Value, (entry, warning): (Value, String)) {
    item["ports"].as_array_mut().expect("ports").push(entry);
    item["warnings"]
        .as_array_mut()
        .expect("warnings")
        .push(json!(warning));
}

/// `studio` connected peer to peer with ports 5432 and 6379 used by
/// programs here.
fn box_with_used_ports() -> Value {
    let mut item = connected_box("studio", "p2p", 71, 56);
    add_port(&mut item, used_port(6379, "redis-server (pid 77)"));
    add_port(&mut item, used_port(5432, "postgres (pid 4242)"));
    item
}

/// `connected_box` whose link is down in `state` with `error`. Its ports stay
/// bound here and its routes stay, as the daemon keeps them.
fn away_box(host: &str, transport: &str, state: &str, error: &str) -> Value {
    let mut item = connected_box(host, transport, 3, 2);
    item["state"] = json!(state);
    item["error"] = json!(error);
    item["connected_since_ms"] = Value::Null;
    item
}

/// Boxes in every state `remote ls` tells apart: connected peer to peer with
/// two ports used here, a throwaway box that does not answer, an SSH box
/// that needs a sign-in and a box reached through a command that failed.
fn mixed_boxes() -> Value {
    let mut hetzner = away_box(
        "hetzner",
        "ssh",
        "needs_auth",
        "ssh to hetzner failed (255): Permission denied (publickey).",
    );
    hetzner["fix"] = json!("devlanes remote connect hetzner");
    let mut preview = away_box(
        "preview",
        "p2p",
        "reconnecting",
        "the box is not reachable (timed out). Check that its devlanes daemon is running",
    );
    preview["ephemeral"] = json!(true);
    preview["retry_in_ms"] = json!(30_000);
    hosts(vec![
        json!({"host": "ci-runner", "transport": "command", "state": "failed",
               "error": "the command for ci-runner exited with code 127: bash: line 1: devlanes: command not found. Check that devlanes is installed on ci-runner",
               "address": null, "daemon_version": "devlanes 0.17.1",
               "last_connected_ms": null, "chosen_lanes": []}),
        hetzner,
        preview,
        box_with_used_ports(),
    ])
}

/// The cells of the human line of `text` that starts with `first`.
fn row<'a>(text: &'a str, first: &str) -> Vec<&'a str> {
    let line = text
        .lines()
        .find(|line| line.starts_with(&format!("{first} ")))
        .unwrap_or_else(|| panic!("no row {first}: {text}"));
    line.split("  ")
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .collect()
}

/// `remote ls` with one box prints one row, as the owner asked for it: the
/// box, how it is reached, its state with its age and what it mirrors here.
/// What the TUI and `--json` read (registry, handshake, proxy, suffixes)
/// stays out.
#[test]
fn remote_ls_prints_one_line_per_box() {
    let data = hosts(vec![connected_box("studio", "p2p", 73, 56)]);
    assert_eq!(
        render_text(Method::HostList, &data),
        "--- human (exit 0)\n\
         BOX     VIA  STATE              LANES  PORTS  HOSTNAMES\n\
         studio  p2p  connected for 14m  1      73/73  56\n\
         --- plain (exit 0)\n\
         BOX     VIA  STATE              LANES  PORTS  HOSTNAMES\n\
         studio  p2p  connected for 14m  1      73/73  56\n\
         --- agent (exit 0)\n\
         box studio transport=p2p state=connected since=14m lanes=1 ports=73/73 hostnames=56 version=0.17.2\n"
    );
    let json = runtime(OutputMode::Json)
        .reporter()
        .result(&Report::new(Method::HostList, &data))
        .expect("json")
        .stdout;
    assert_eq!(serde_json::from_str::<Value>(&json).expect("json"), data);
}

/// Under the table come only the problems. A link's error names the box
/// once and ends with the command that fixes it, unless the error gives it.
/// Ports a program here uses are counted in one line, and the daemon's
/// warning per port is not repeated, while a warning about a port that is
/// still mirrored stays. A port that cannot listen points at `remote ls
/// BOX`. A box whose link is away, connecting again included, keeps its
/// ports bound, and the row says they are kept.
#[test]
fn remote_ls_lists_only_what_needs_attention() {
    let mut data = mixed_boxes();
    let mut again = away_box("vps", "p2p", "connecting", "");
    again["attempt"] = json!(3);
    data["items"].as_array_mut().expect("items").push(again);
    let studio = &mut data["items"][3];
    add_port(studio, used_port(11211, "memcached (pid 90)"));
    let refused = "port 80 is not mirrored because binding it on 127.0.0.1 failed: access denied";
    add_port(
        studio,
        (
            json!({"port": 80, "lane": "acme@0", "unit": "web", "kind": "service",
                   "state": "failed", "addresses": [], "relay": null, "last_error": null,
                   "conflicts": [{"address": "127.0.0.1", "pid": null, "box": null,
                                  "holder": null, "message": refused}]}),
            refused.to_owned(),
        ),
    );
    // Bound on 127.0.0.1, refused on ::1: mirrored, with its warning.
    let half =
        "port 20100 is not mirrored because binding it on ::1 failed: address family not supported";
    studio["ports"][0]["conflicts"] = json!([{"address": "::1", "pid": null, "box": null,
                                               "holder": null, "message": half}]);
    studio["warnings"]
        .as_array_mut()
        .expect("warnings")
        .push(json!(half));
    let text = render_text(Method::HostList, &data);
    assert_eq!(
        row(&text, "hetzner"),
        ["hetzner", "ssh", "needs sign-in", "1", "3 kept", "2"]
    );
    assert_eq!(
        row(&text, "vps"),
        ["vps", "p2p", "connecting (attempt 3)", "1", "3 kept", "2"]
    );
    assert_eq!(
        row(&text, "ci-runner"),
        ["ci-runner", "command", "failed", "–", "–", "–"]
    );
    for line in [
        "! the command for ci-runner exited with code 127: bash: line 1: devlanes: command not found. Check that devlanes is installed on ci-runner.\n",
        "! ssh to hetzner failed (255): Permission denied (publickey). Run devlanes remote connect hetzner.\n",
        "! preview is not reachable (timed out). Check that its devlanes daemon is running.\n",
        "! studio: 3 ports are not mirrored because they are used here by programs (5432, 6379, +1).\n",
        "! studio: port 80 is not mirrored because this machine cannot listen on it. Run devlanes remote ls studio to see why.\n",
        &format!("! studio: {half}.\n"),
        "box hetzner transport=ssh state=needs_auth lanes=1 ports_kept=3 hostnames=2 version=0.17.2",
        "box ci-runner transport=command state=failed version=0.17.1",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert!(!text.contains("redis-server"), "{text}");
}

/// A daemon that measures how a connection runs sends `path` or `ping_ms`,
/// and the table gets a last `PATH` column; a box without either shows `–`
/// there. The address stays out of every view.
#[test]
fn remote_ls_shows_the_path_when_the_daemon_sends_it() {
    let mut direct = connected_box("studio", "p2p", 73, 56);
    direct["path"] = json!({"kind": "direct", "address": "203.0.113.9:41641",
                            "scope": "public", "relay": null, "rtt_ms": 0});
    let mut relayed = connected_box("vps", "p2p", 2, 1);
    relayed["path"] = json!({"kind": "relay", "address": null, "scope": null,
                             "relay": "relay1.example.invalid", "rtt_ms": null});
    let mut ssh = connected_box("hetzner", "ssh", 1, 1);
    ssh["ping_ms"] = json!(12);
    let command = connected_box("runner", "command", 1, 1);
    let text = render_text(
        Method::HostList,
        &hosts(vec![ssh, command, direct, relayed]),
    );
    assert_eq!(
        row(&text, "BOX"),
        ["BOX", "VIA", "STATE", "LANES", "PORTS", "HOSTNAMES", "PATH"]
    );
    for (name, path) in [
        ("hetzner", "ping 12 ms"),
        ("runner", "–"),
        ("studio", "direct · internet · <1 ms"),
        ("vps", "relay · finding a direct path"),
    ] {
        assert_eq!(row(&text, name).last(), Some(&path), "{text}");
    }
    assert!(
        text.contains("box hetzner transport=ssh state=connected since=14m ping_ms=12 lanes=1"),
        "{text}"
    );
    assert!(!text.contains("203.0.113.9"), "{text}");
    let plain = render_text(
        Method::HostList,
        &hosts(vec![connected_box("hetzner", "ssh", 1, 1)]),
    );
    assert!(!plain.contains("PATH"), "{plain}");
}

/// `remote ls BOX` gets the box's item from the client. Its ports come in
/// port order with what keeps each one from being mirrored, its URLs and
/// syncs follow as tables, and its problems come after a blank line. A name
/// that differs in case finds the box only when no other box matches it.
#[test]
fn remote_ls_box_shows_its_ports_urls_and_syncs() {
    let mut item = box_with_used_ports();
    item["ports"].as_array_mut().expect("ports").drain(2..71);
    item["ports"][0]["last_error"] = json!({"reason": "not_running",
        "at_ms": now_ms() - 5 * 60_000, "message": "the unit is not running on the box"});
    let refused = "port 80 is not mirrored because binding it on 127.0.0.1 failed: access denied";
    add_port(
        &mut item,
        (
            json!({"port": 80, "lane": "acme@0", "unit": "web", "kind": "service",
                   "state": "failed", "addresses": [], "relay": null, "last_error": null,
                   "conflicts": [{"address": "127.0.0.1", "pid": null, "box": null,
                                  "holder": null, "message": refused}]}),
            refused.to_owned(),
        ),
    );
    item["routes"].as_array_mut().expect("routes").truncate(1);
    item["skipped_lanes"] = json!([
        {"lane": "acme@1", "hosts": ["web.acme1.localhost"], "box": "fork-b",
         "reason": "fork-b's acme@1 is in use", "cause": "box_chosen",
         "winner": "fork-b", "winner_lane": "acme@1", "can_use": true}]);
    item["warnings"]
        .as_array_mut()
        .expect("warnings")
        .push(json!(VERSION_WARNING));
    let data = devlanes_cli::box_of(&hosts(vec![item]), "Studio").expect("found");
    let text = render_text(Method::HostList, &data);
    let human = text.split("--- plain").next().expect("human");
    let ports: Vec<&str> = human
        .lines()
        .skip_while(|line| !line.starts_with("PORT"))
        .skip(1)
        .take_while(|line| !line.is_empty())
        .collect();
    assert_eq!(
        ports,
        [
            "80     acme@0  web   cannot listen here: access denied",
            "5432   acme@0  db    used here by postgres (pid 4242)",
            "6379   acme@0  db    used here by redis-server (pid 77)",
            "20100  acme@0  svc0  mirrored",
            "20101  acme@0  svc1  mirrored",
        ]
    );
    assert!(
        human.contains(
            "\n\n! studio: the box runs devlanes 0.17.2 and this machine 0.18.0. Install the same release on both.\n\
             ! studio: lane acme@1 is not mirrored because fork-b's acme@1 is in use. Run devlanes remote use studio acme@1 to switch.\n\
             ! studio: a connection to port 20100 failed 5m ago because the unit is not running on the box.\n"
        ),
        "{human}"
    );
    assert!(!human.contains("access denied."), "{human}");
    assert!(
        text.contains(
            "\nport 5432 lane=acme@0 unit=db state=in_use holder=\"postgres (pid 4242)\"\n"
        ),
        "{text}"
    );

    let twins = hosts(vec![
        json!({"host": "Prod", "transport": "ssh", "state": "disconnected"}),
        json!({"host": "prod", "transport": "ssh", "state": "disconnected"}),
    ]);
    assert_eq!(
        devlanes_cli::box_of(&twins, "prod").expect("exact")["host"],
        "prod"
    );
    for name in ["PROD", "nowhere"] {
        let unknown = devlanes_cli::box_of(&twins, name).expect_err(name);
        let rendered = runtime(OutputMode::Agent).reporter().error(&unknown, None);
        assert_eq!(
            (rendered.stderr, rendered.exit_code),
            (
                format!(
                    "error: this machine knows no box called {name}\nhint: devlanes remote ls\n"
                ),
                3
            )
        );
    }
}

/// The `open_failed` warning names the port and unit.
#[test]
fn failed_opens_are_one_line() {
    let event = Event {
        seq: 1,
        event: "remote.warning".into(),
        data: json!({"host": "hetzner", "code": "open_failed", "port": 20101, "lane": "acme@0",
            "unit": "web", "reason": "not_running",
            "message": "the unit is not running on the box"}),
    };
    let line = runtime(OutputMode::Agent)
        .reporter()
        .event(Method::Subscribe, &event)
        .expect("event")
        .stdout;
    assert_eq!(
        line,
        "warn hetzner: a connection to port 20101 of acme@0:web failed because the unit is not running on the box\n"
    );
}

/// `connect` failing for a box that needs a sign-in names the command that
/// resumes it.
#[test]
fn boxes_that_need_a_sign_in_name_the_command() {
    let error = RpcError::new(
        "remote_needs_auth",
        json!({"host": "hetzner", "message": "Permission denied (publickey).",
               "fix": "devlanes remote connect hetzner"}),
        4,
    );
    let rendered = runtime(OutputMode::Agent).reporter().error(&error, None);
    assert!(
        rendered
            .stderr
            .contains("box hetzner needs you to sign in again: Permission denied (publickey)."),
        "{}",
        rendered.stderr
    );
    assert!(
        rendered.stderr.contains("devlanes remote connect hetzner"),
        "{}",
        rendered.stderr
    );
}

/// A box waiting for pairing shows its state and the box's reason in
/// `remote ls`. The reason names the first step, so only the daemon's
/// second step is added. After wrong codes, the wait comes from the time
/// the box takes codes again, and is left out once that passed.
#[test]
fn boxes_that_need_pairing_name_each_step_once() {
    let host = |retry_at: u64| {
        hosts(vec![json!({
            "host": "hetzner", "state": "needs_pairing", "transport": "ssh",
            "error": "the box no longer accepts this machine's pairing and needs a new short pairing code from `devlanes daemon pair --short` on the box",
            "fix": "devlanes daemon pair --short on hetzner, then devlanes remote connect hetzner --code <code>",
            "pairing_retry_at_ms": retry_at, "ports": [],
        })])
    };
    let text = render_text(Method::HostList, &host(now_ms() + 3 * 60_000 - 5));
    assert_eq!(
        row(&text, "hetzner"),
        ["hetzner", "ssh", "needs pairing", "–", "–", "–"]
    );
    assert!(
        text.contains(
            "! hetzner no longer accepts this machine's pairing and needs a new short pairing code from devlanes daemon pair --short on the box. Then run devlanes remote connect hetzner --code <code>.\n\
             ! hetzner takes pairing codes again in 3 minutes.\n"
        ),
        "{text}"
    );
    let later = render_text(Method::HostList, &host(now_ms() - 1));
    assert!(!later.contains("takes pairing codes"), "{later}");
    let revoked = hosts(vec![json!({
        "host": "hetzner", "state": "needs_pairing", "transport": "ssh", "revoked": true,
        "error": "the box revoked this machine's pairing. Run `devlanes daemon pair --short` on the box for a new short pairing code",
        "fix": "devlanes daemon pair --short on hetzner, then devlanes remote connect hetzner --code <code>",
        "ports": [],
    })]);
    let text = render_text(Method::HostList, &revoked);
    assert_eq!(
        row(&text, "hetzner"),
        ["hetzner", "ssh", "revoked", "–", "–", "–"]
    );
    assert!(
        text.contains("! hetzner revoked this machine's pairing. Run devlanes daemon pair --short on the box for a new short pairing code. Then run devlanes remote connect hetzner --code <code>.\n"),
        "{text}"
    );
}

/// A link's error names its box once under the table, whatever the name
/// holds, and the daemon's fix is added unless the error gives its command
/// whole.
#[test]
fn link_errors_name_their_box_once() {
    for (name, error, fix, line) in [
        (
            "build.example.invalid",
            "ssh to build.example.invalid failed (255): Connection refused",
            "",
            "! ssh to build.example.invalid failed (255): Connection refused.",
        ),
        (
            "you@box:2222",
            "ssh to you@box:2222 failed (255): Permission denied (publickey).",
            "devlanes remote connect you@box:2222",
            "! ssh to you@box:2222 failed (255): Permission denied (publickey). Run devlanes remote connect you@box:2222.",
        ),
        (
            "ci/runner",
            "the command for ci/runner exited with code 1",
            "",
            "! the command for ci/runner exited with code 1.",
        ),
        // A box on an older release words the same errors the old way.
        (
            "ci/runner",
            "the command for ci/runner exited with exit status: 1",
            "",
            "! the command for ci/runner exited with exit status: 1.",
        ),
        (
            "devlanes",
            "the box is not reachable (timed out). Check that its devlanes daemon is running",
            "",
            "! devlanes is not reachable (timed out). Check that its devlanes daemon is running.",
        ),
        (
            "devlanes",
            "the box is not reachable (timed out); check that its devlanes daemon is running",
            "",
            "! devlanes is not reachable (timed out); check that its devlanes daemon is running.",
        ),
        (
            "hetzner",
            "the box no longer accepts this machine's pairing and needs a new short pairing code from `devlanes daemon pair --short` on the box",
            "devlanes daemon pair --short on hetzner, then devlanes remote connect hetzner --code <code>",
            "! hetzner no longer accepts this machine's pairing and needs a new short pairing code from devlanes daemon pair --short on the box. Then run devlanes remote connect hetzner --code <code>.",
        ),
        (
            "hetzner",
            "the box no longer accepts this machine's pairing and needs a new short code from `devlanes daemon pair --short` on the box",
            "devlanes daemon pair --short on hetzner, then devlanes remote connect hetzner --code <code>",
            "! hetzner no longer accepts this machine's pairing and needs a new short code from devlanes daemon pair --short on the box. Then run devlanes remote connect hetzner --code <code>.",
        ),
        (
            "hetzner",
            "the box revoked this machine's pairing. Run `devlanes daemon pair --short` on the box for a new short pairing code",
            "devlanes daemon pair --short on hetzner, then devlanes remote connect hetzner --code <code>",
            "! hetzner revoked this machine's pairing. Run devlanes daemon pair --short on the box for a new short pairing code. Then run devlanes remote connect hetzner --code <code>.",
        ),
        // The same, as daemons built before the text was split word it.
        (
            "hetzner",
            "the box revoked this machine's pairing and needs a new short code from `devlanes daemon pair --short` on the box",
            "devlanes daemon pair --short on hetzner, then devlanes remote connect hetzner --code <code>",
            "! hetzner revoked this machine's pairing and needs a new short code from devlanes daemon pair --short on the box. Then run devlanes remote connect hetzner --code <code>.",
        ),
        (
            "hetzner",
            "the box needs a short pairing code from `devlanes daemon pair --short` on the box",
            "devlanes daemon pair --short on hetzner, then devlanes remote connect hetzner --code <code>",
            "! hetzner needs a short pairing code from devlanes daemon pair --short on the box. Then run devlanes remote connect hetzner --code <code>.",
        ),
        (
            "studio",
            "box studio closed the connection",
            "",
            "! studio closed the connection.",
        ),
        (
            "web",
            "the connection to web-app was refused",
            "",
            "! web: the connection to web-app was refused.",
        ),
        (
            "hetz",
            "unlike devlanes remote connect hetzner, this box needs a sign-in",
            "devlanes remote connect hetz",
            "! hetz: unlike devlanes remote connect hetzner, this box needs a sign-in. Run devlanes remote connect hetz.",
        ),
    ] {
        let data = hosts(vec![json!({"host": name, "transport": "ssh",
                                     "state": "needs_auth", "error": error, "fix": fix})]);
        let text = render_text(Method::HostList, &data);
        assert!(text.contains(&format!("{line}\n")), "{line}: {text}");
    }
}

/// `daemon pair` in each mode prints one code. A person gets the pairing
/// code on a line of its own, what to run on the other machine and where
/// the short pairing code is. An agent gets one line. Plain output is the
/// code alone, and `--json` the daemon's data. `--short` prints the short
/// pairing code the same ways. A box that pairs nobody or does not start at
/// login says so. The errors of a box that cannot make a pairing code name
/// `--short`, and one paused by wrong codes refuses with the wait.
#[test]
fn daemon_pair_prints_one_code_in_every_mode() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .expect("clock");
    // Made up: right prefix and letters, nothing a box would accept.
    let p2p_code = format!("dlp1{}", "example".repeat(20));
    let data = json!({"p2p_code": p2p_code, "expires_at_ms": now + 10 * 60_000});
    let render = |mode: OutputMode, data: &Value| {
        runtime(mode)
            .reporter()
            .result(&Report::new(Method::RemotePair, data))
            .expect("render")
            .stdout
    };
    let human = render(OutputMode::Human, &data);
    assert_eq!(
        human,
        format!(
            "pairing code, valid once for 10 minutes:\n\
             \n\
             {p2p_code}\n\
             \n\
             on your other machine, run: devlanes remote connect <pairing-code>\n\
             for a machine that reaches this one over SSH or through a command: devlanes \
             daemon pair --short\n"
        )
    );
    let agent = render(OutputMode::Agent, &data);
    assert_eq!(
        agent,
        format!(
            "pairing code={p2p_code} valid_for=10m single_use: `devlanes remote connect \
             <pairing-code>` on the user's other machine pairs it with this one. If the user \
             asked you to connect that machine, run it there yourself. Otherwise give the user \
             the pairing code whole, on a line of its own. Never post it where others could use \
             it first. For a machine that reaches this one over SSH or through a command, run \
             `devlanes daemon pair --short` instead.\n"
        )
    );
    let json: Value = serde_json::from_str(&render(OutputMode::Json, &data)).expect("json output");
    assert_eq!(json["p2p_code"], json!(p2p_code));
    assert_eq!(render(OutputMode::Plain, &data), format!("{p2p_code}\n"));

    let short = json!({"code": "K7QM-3XWD", "expires_at_ms": now + 10 * 60_000});
    assert_eq!(render(OutputMode::Plain, &short), "K7QM-3XWD\n");
    assert_eq!(
        render(OutputMode::Human, &short),
        "short pairing code: K7QM-3XWD\n\
         it works once and expires in 10 minutes\n\
         on your other machine, run: devlanes remote connect <box> --code K7QM-3XWD\n"
    );
    assert_eq!(
        render(OutputMode::Agent, &short),
        "short pairing code K7QM-3XWD valid_for=10m single_use: ask the user to run \
         `devlanes remote connect <box> --code K7QM-3XWD` on their machine. <box> is this \
         machine's SSH host or remote.boxes name.\n"
    );
    let error = |code: &str, data: Value| {
        runtime(OutputMode::Plain)
            .reporter()
            .error(&RpcError::new(code, data, 1), None)
            .stderr
    };
    let old = error("p2p_code_unsupported", json!({}));
    assert!(
        old.contains("older than this devlanes and cannot make a pairing code")
            && old.contains("expires in 10 minutes")
            && old.contains("devlanes daemon pair --short"),
        "the unseen short code is named: {old}"
    );

    // A box that cannot make a pairing code says why and names the short one.
    let failed = error(
        "p2p_unavailable",
        json!({"message": "this machine has no network address to put in a pairing code; check that it is connected to a network"}),
    );
    assert!(
        failed.contains("error: no pairing code: this machine has no network address")
            && failed.contains("devlanes daemon pair --short"),
        "{failed}"
    );
    let unsupported = error(
        "not_supported_yet",
        json!({"feature": "peer-to-peer pairing"}),
    );
    assert!(
        unsupported.contains("peer-to-peer pairing is not supported yet")
            && unsupported.contains("devlanes daemon pair --short on the box"),
        "{unsupported}"
    );
    // The connect path names the boxes.
    let unsupported = error(
        "not_supported_yet",
        json!({"feature": "peer-to-peer boxes"}),
    );
    assert!(
        unsupported.contains("peer-to-peer boxes are not supported yet")
            && unsupported.contains("devlanes daemon pair --short on the box"),
        "{unsupported}"
    );
    let away = json!({"p2p_code": p2p_code, "expires_at_ms": now + 10 * 60_000,
                      "starts_at_login": false});
    for mode in [OutputMode::Human, OutputMode::Agent] {
        let text = render(mode, &away);
        assert!(text.contains("devlanes daemon install"), "{text}");
    }
    assert!(!render(OutputMode::Human, &data).contains("daemon install"));

    let open = json!({"code": "K7QM-3XWD", "expires_at_ms": now + 10 * 60_000,
                      "require_pairing": false});
    let human = render(OutputMode::Human, &open);
    assert!(
        human.contains("remote.require_pairing is false here, so clients connect without a code"),
        "{human}"
    );
    assert!(
        render(OutputMode::Agent, &open).contains("remote.require_pairing is false here"),
        "the agent hears it too"
    );

    let paused = runtime(OutputMode::Agent)
        .reporter()
        .error(
            &RpcError::new(
                "pairing_paused",
                json!({"message": "the box paused pairing after 5 wrong codes in 10 minutes",
                       "retry_after_ms": 4 * 60_000 - 5}),
                4,
            ),
            None,
        )
        .stderr;
    assert!(
        paused.contains("pairing is paused for 4 minutes after 5 wrong codes"),
        "{paused}"
    );
}

/// A box that takes no connections names itself in the client's error, and
/// `daemon pair` on such a box says why it gives no code and how to allow
/// connections.
#[test]
fn connections_off_reads_plainly_on_both_ends() {
    let error = |code: &str, data: serde_json::Value| {
        runtime(OutputMode::Human)
            .reporter()
            .error(&RpcError::new(code, data, 4), None)
            .stderr
    };
    let client = error(
        "remote_failed",
        json!({"host": "hetzner",
               "message": "the box does not accept connections. Set remote.allow_connections to true there"}),
    );
    assert!(
        client.contains(
            "box hetzner does not accept connections. Set remote.allow_connections to true there"
        ),
        "{client}"
    );
    assert!(!client.contains("remote ls"), "no extra hint: {client}");
    let other = error(
        "remote_failed",
        json!({"host": "hetzner", "message": "connecting to the box timed out"}),
    );
    assert!(
        other.contains("remote hetzner: connecting to the box timed out"),
        "{other}"
    );
    let pair = error(
        "connections_off",
        json!({"message": "this machine does not accept connections because remote.allow_connections is false",
               "invalid": false}),
    );
    assert!(
        pair.contains(
            "this machine does not accept connections because remote.allow_connections is false"
        ),
        "{pair}"
    );
    assert!(
        pair.contains("devlanes config set remote.allow_connections true"),
        "{pair}"
    );
    let invalid = error(
        "connections_off",
        json!({"message": "this machine does not accept connections because the remote settings in its user config are invalid",
               "invalid": true}),
    );
    assert!(invalid.contains("devlanes doctor"), "{invalid}");
}

/// `daemon clients` lists each client with a short id that `revoke` takes,
/// whether it is paired, its connection or when it was last seen, its
/// devlanes release and what it mirrors; `revoke` says whom it revoked.
#[test]
fn daemon_clients_and_revoke_name_each_client() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .expect("clock");
    let id = format!("dl_cid_{}", "ab12".repeat(16));
    let clients = json!({"items": [
        {"id": id, "name": "laptop", "paired": true, "pairings": 1,
         "paired_at_ms": now - 86_400_000,
         "last_seen_ms": now, "connections": [{"transport": "ssh", "address": "203.0.113.4",
         "since_ms": now - 5 * 60_000, "version": "0.9.0",
         "mirror": {"ports": 4, "bound": 3, "skipped_lanes": 0}}]},
        {"id": format!("dl_cid_{}", "cd34".repeat(16)), "name": "desk", "paired": true,
         "pairings": 2, "paired_at_ms": now - 86_400_000, "last_seen_ms": now - 3 * 3_600_000,
         "connections": []},
        {"id": format!("dl_cid_{}", "ef56".repeat(16)), "name": "tablet", "paired": true,
         "pairings": 2, "transport": "p2p", "key": "1a2b3c4d", "paired_at_ms": now,
         "last_seen_ms": null, "connections": []},
    ]});
    let text = render_text(Method::RemoteClients, &clients);
    // The state column is as wide as the peer-to-peer client's.
    assert!(
        text.contains(&format!(
            "laptop  dl_cid_ab12ab12  {:<38}  connected over SSH for 5m from 203.0.113.4  devlanes \
             0.9.0  mirrors 3 of 4 ports",
            "paired"
        )),
        "{text}"
    );
    // An older daemon does not say how the client connects.
    let mut older = clients.clone();
    older["items"][0]["connections"][0]
        .as_object_mut()
        .map(|connection| connection.remove("transport"));
    let older = render_text(Method::RemoteClients, &older);
    assert!(
        older.contains("connected for 5m from 203.0.113.4  devlanes 0.9.0"),
        "{older}"
    );
    // Agents get the kind as a key of its own, apart from the pairing's.
    assert!(
        text.contains("version=0.9.0 via=ssh connected over SSH for 5m"),
        "{text}"
    );
    assert!(!older.contains("via="), "{older}");
    assert!(
        text.contains(&format!(
            "desk    dl_cid_cd34cd34  {:<38}  last seen 3h ago",
            "2 pairings"
        )),
        "{text}"
    );
    assert!(
        text.contains(
            "tablet  dl_cid_ef56ef56  2 pairings, peer to peer, key 1a2b3c4d  not seen yet"
        ),
        "{text}"
    );
    assert!(text.contains("transport=p2p key=1a2b3c4d"), "{text}");
    let unseen = json!({"items": [{"id": id, "name": "laptop", "paired": true, "pairings": 1,
        "paired_at_ms": now, "last_seen_ms": null, "connections": []}]});
    assert!(
        render_text(Method::RemoteClients, &unseen).contains("not seen yet"),
        "a pairing that never connected"
    );
    assert!(
        text.contains(&format!(
            "client laptop id={id} paired=true connections=1 version=0.9.0"
        )),
        "{text}"
    );
    let empty = render_text(Method::RemoteClients, &json!({"items": []}));
    assert!(
        empty.contains("no paired or connected clients\nto pair one, run: devlanes daemon pair\n"),
        "{empty}"
    );

    let revoked = json!({"revoked": [{"id": id, "name": "laptop"}], "ended": 1});
    let text = render_text(Method::RemoteRevoke, &revoked);
    assert!(
        text.contains("revoked laptop (dl_cid_ab12ab12) and ended 1 connection"),
        "{text}"
    );
    assert!(
        text.contains(&format!("revoked laptop id={id} ended=1")),
        "{text}"
    );
}

/// A box that needs pairing says what to run on the box and gives the
/// client command as the only hint, with the wait after wrong codes from a
/// time; an ambiguous client lists the matching ids, and one that is
/// connected without pairing is named as such.
#[test]
fn pairing_errors_say_what_to_run() {
    let error = |code: &str, data: Value| {
        runtime(OutputMode::Agent)
            .reporter()
            .error(&RpcError::new(code, data, 4), None)
            .stderr
    };
    let message =
        "the box needs a short pairing code from `devlanes daemon pair --short` on the box";
    let needs = error(
        "remote_needs_pairing",
        json!({"host": "hetzner", "message": message,
               "fix": "devlanes daemon pair --short on hetzner, then devlanes remote connect hetzner --code <code>"}),
    );
    assert!(
        needs.contains(
            "box hetzner needs a short pairing code from `devlanes daemon pair --short` on the box"
        ),
        "{needs}"
    );
    assert!(
        needs.contains("devlanes remote connect hetzner --code <code>"),
        "{needs}"
    );
    assert_eq!(
        needs.matches("devlanes daemon pair").count(),
        1,
        "the message names the box command once: {needs}"
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .expect("clock");
    let paused = error(
        "remote_needs_pairing",
        json!({"host": "hetzner", "message": "the box paused pairing after 5 wrong codes in 10 minutes",
               "retry_at_ms": now + 7 * 60_000 - 5}),
    );
    assert!(
        paused.contains(
            "box hetzner paused pairing after 5 wrong codes in 10 minutes. The box takes codes again in 7 minutes"
        ),
        "{paused}"
    );
    let unpaired = error(
        "client_not_found",
        json!({"client": "laptop", "unpaired": true, "candidates": []}),
    );
    assert!(
        unpaired.contains(
            "laptop has no pairing to revoke because remote.require_pairing is false here"
        ),
        "{unpaired}"
    );
    let missing = error(
        "client_not_found",
        json!({"client": "tablet", "candidates": [{"id": "dl_cid_ab", "name": "laptop"}]}),
    );
    assert!(
        missing.contains("no paired client is called tablet"),
        "{missing}"
    );
    assert!(missing.contains("devlanes daemon clients"), "{missing}");
    let ambiguous = error(
        "client_ambiguous",
        json!({"client": "laptop", "candidates": [{"id": "dl_cid_ab", "name": "laptop"},
                                                  {"id": "dl_cid_cd", "name": "laptop"}]}),
    );
    assert!(
        ambiguous.contains(
            "laptop matches several paired clients, so give one of their ids: dl_cid_ab, dl_cid_cd"
        ),
        "{ambiguous}"
    );
}

/// Connecting peer to peer: a box's or the daemon's text is shown as it
/// is, with no second name before a text that names the box, no `remote ls`
/// hint for a box that has no name here yet, and no hint for a new pairing
/// code or a short code. Some refusals leave the pairing code usable, and a
/// box paired peer to peer pairs again with a pairing code. The name a
/// pairing kept is printed.
#[test]
fn p2p_connects_show_the_daemons_text_as_it_is() {
    let error = |code: &str, data: Value| {
        runtime(OutputMode::Human)
            .reporter()
            .error(&RpcError::new(code, data, 4), None)
            .stderr
    };
    let refused = error(
        "pairing_refused",
        json!({"message": "the box took too long to answer. Try again with the same pairing code.",
               "retry_after_ms": null}),
    );
    assert_eq!(
        refused,
        "error: the box took too long to answer. Try again with the same pairing code.\n"
    );
    let unnamed = error(
        "remote_failed",
        json!({"host": "p2p:1a2b3c4d",
               "message": "the box is not reachable (timed out). Check that its devlanes daemon is running"}),
    );
    assert_eq!(
        unnamed,
        "error: the box is not reachable (timed out). Check that its devlanes daemon is running\n"
    );
    let direct = error(
        "remote_failed",
        json!({"host": "p2p:1a2b3c4d",
               "message": "no direct connection to the box formed within 15 seconds, and devlanes does not keep a connection going through a relay; connect over SSH or Tailscale instead"}),
    );
    assert!(direct.contains("connect over SSH or Tailscale"), "{direct}");
    assert!(!direct.contains("remote ls"), "{direct}");
    let gave_up = error(
        "remote_failed",
        json!({"host": "acme",
               "message": "box acme has not been reachable for 24 hours, so devlanes stopped trying. Run `devlanes remote connect acme` once it is back."}),
    );
    assert!(
        gave_up.starts_with("error: box acme has not been"),
        "{gave_up}"
    );
    assert!(!gave_up.contains("remote ls"), "{gave_up}");
    let fix = "devlanes daemon pair on acme, then devlanes remote connect <pairing-code>";
    let needs = error(
        "remote_needs_pairing",
        json!({"host": "acme", "transport": "p2p", "fix": fix,
               "message": "box acme no longer accepts this machine's pairing. Run `devlanes daemon pair` on the box, then `devlanes remote connect <pairing-code>` here."}),
    );
    assert!(
        needs.starts_with("error: box acme no longer accepts"),
        "{needs}"
    );
    assert!(needs.contains(&format!("hint: {fix}")), "{needs}");
    assert!(!needs.contains("--code"), "{needs}");
    let taken = error(
        "box_name_taken",
        json!({"name": "acme", "taken_by": "user_config",
               "message": "the box name acme is taken by an entry of remote.boxes in the user config. Choose another with `--name`."}),
    );
    assert!(!taken.contains("hint:"), "{taken}");
    // Held by an earlier pairing, the daemon names `--forget` itself. Its
    // text is shown whole, with nothing added.
    let held = "the box name acme is taken by another box paired peer to peer. If that was this box before its key changed, run `devlanes remote disconnect acme --forget` and pair again with this pairing code. Otherwise choose another name with `--name`.";
    let taken = error(
        "box_name_taken",
        json!({"name": "acme", "taken_by": "p2p", "message": held}),
    );
    assert_eq!(taken, format!("error: {held}\n"));
    // A throwaway pairing refused a name whose synced folder exists: the
    // folder's path comes whole.
    let folder = "folders synced from an earlier box named acme are in /home/you/.devlanes/sync/acme. Move them, or choose another name with `--name`.";
    let taken = error(
        "box_name_taken",
        json!({"name": "acme", "taken_by": "synced_folder", "message": folder}),
    );
    assert_eq!(taken, format!("error: {folder}\n"));

    // A pairing that failed for a box with a name here is shown as it is:
    // `remote ls` may not list it.
    let named = error(
        "remote_failed",
        json!({"host": "acme", "pairing": true,
               "message": "no direct connection to the box formed within 15 seconds, and devlanes does not keep a connection going through a relay; connect over SSH or Tailscale instead"}),
    );
    assert!(
        named.starts_with("error: no direct connection to the box formed"),
        "{named}"
    );
    assert!(
        !named.contains("remote ls") && !named.contains("remote acme"),
        "{named}"
    );
    let bad_name = error(
        "bad_request",
        json!({"name": "a.b", "message": "a name has 1 to 63 letters, digits, `-` and `_`, and does not start with `-` or `dlp1`"}),
    );
    assert!(
        bad_name.starts_with("error: a.b cannot be a box name: a name has"),
        "{bad_name}"
    );

    let paired = |kept: bool, ignored: bool, mode: OutputMode| {
        let data = json!({"host": "acme", "state": "connected",
                          "paired": {"name": "acme", "kept": kept, "name_ignored": ignored}});
        runtime(mode)
            .reporter()
            .result(&Report::new(Method::Connect, &data))
            .expect("render")
            .stdout
    };
    let new = paired(false, false, OutputMode::Human);
    assert!(
        new.starts_with(
            "paired; this machine keeps the box as acme\nto connect to it again: devlanes remote connect acme\n"
        ),
        "{new}"
    );
    assert!(!new.contains("earlier pairing"), "{new}");
    // The name the box would have had is held by an earlier peer-to-peer
    // pairing, so this one got a suffix; `null` is an answer without one.
    let suffixed = |held: Value, mode: OutputMode| {
        let data = json!({"host": "acme-2", "state": "connected",
                          "paired": {"name": "acme-2", "kept": false, "name_ignored": false,
                                     "held_by_pairing": held}});
        runtime(mode)
            .reporter()
            .result(&Report::new(Method::Connect, &data))
            .expect("render")
            .stdout
    };
    assert!(
        suffixed(json!("acme"), OutputMode::Human).starts_with(
            "paired; this machine keeps the box as acme-2\nacme is kept by an earlier pairing; if that was this box before its key changed, forget it with devlanes remote disconnect acme --forget. This box stays acme-2; to have it as acme, forget acme-2 too and pair again with a new pairing code.\nto connect to it again: devlanes remote connect acme-2\n"
        ),
        "{}",
        suffixed(json!("acme"), OutputMode::Human)
    );
    assert!(
        suffixed(json!("acme"), OutputMode::Agent).starts_with(
            "paired box=acme-2 kept=false: `devlanes remote connect acme-2` connects to it again without a pairing code\nacme is kept by an earlier pairing; if that was this box before its key changed, forget it with `devlanes remote disconnect acme --forget`. This box stays acme-2; to have it as acme, forget acme-2 too and pair again with a new pairing code.\n"
        ),
        "{}",
        suffixed(json!("acme"), OutputMode::Agent)
    );
    let json: Value =
        serde_json::from_str(&suffixed(json!("acme"), OutputMode::Json)).expect("json");
    assert_eq!(json["paired"]["held_by_pairing"], "acme", "{json}");
    assert!(!suffixed(Value::Null, OutputMode::Human).contains("earlier pairing"));
    // The holder keeps its stored spelling; the name to get back is the one
    // this pairing was given before its suffix.
    let spelled = suffixed(json!("Acme"), OutputMode::Agent);
    assert!(
        spelled.contains(
            "\nAcme is kept by an earlier pairing; if that was this box before its key changed, forget it with `devlanes remote disconnect Acme --forget`. This box stays acme-2; to have it as acme, forget acme-2 too and pair again with a new pairing code.\n"
        ),
        "{spelled}"
    );
    assert!(
        paired(true, true, OutputMode::Human)
            .contains("already paired with the box and keeps its name acme; --name was ignored")
    );
    assert!(!paired(true, false, OutputMode::Human).contains("--name"));
    assert!(paired(true, false, OutputMode::Agent).contains("paired box=acme kept=true"));
    // Attached, the name comes with the first state, before the state line.
    let attached = runtime(OutputMode::Human)
        .reporter()
        .event(
            Method::Connect,
            &Event {
                seq: 0,
                event: devlanes_proto::remote::STATE_EVENT.into(),
                data: json!({"host": "acme", "state": "connecting",
                             "paired": {"name": "acme", "kept": false, "name_ignored": false}}),
            },
        )
        .expect("event")
        .stdout;
    assert_eq!(
        attached,
        "paired; this machine keeps the box as acme\nto connect to it again: devlanes remote connect acme\nconnecting to acme\n"
    );
}

/// What `remote connect` prints, run through the steps the binary takes:
/// each state event rendered and recorded, the notice after it
/// (`sponsor::after_event`), then the result with the notice's field
/// (`sponsor::annotate_result`) unless the connect failed. `on` is
/// `remote.sponsor_notice` with the relays devlanes runs.
fn connect_output(
    method: Method,
    mode: OutputMode,
    on: bool,
    states: &[&str],
    data: Option<Value>,
) -> String {
    let runtime = runtime(mode);
    let reporter = runtime.reporter();
    let mut out = String::new();
    let mut streamed = Streamed::default();
    for (index, state) in states.iter().enumerate() {
        let mut data = json!({"host": "acme", "state": state});
        if index == 0 {
            data["paired"] = json!({"name": "acme", "kept": false, "name_ignored": false});
        }
        let event = Event {
            seq: 0,
            event: devlanes_proto::remote::STATE_EVENT.into(),
            data,
        };
        let rendered = reporter.event(method, &event).expect("event");
        streamed.record(&event, &rendered);
        out.push_str(&rendered.stdout);
        out.extend(devlanes_cli::sponsor::after_event(
            method,
            &event,
            &mut streamed,
            on,
            &runtime,
        ));
    }
    if let Some(mut data) = data {
        devlanes_cli::sponsor::annotate_result(method, &mut data, on);
        let report = Report::new(method, &data).with_streamed(streamed);
        out.push_str(&reporter.result(&report).expect("result").stdout);
    }
    out
}

/// A pairing peer to peer that connects carries the sponsor notice once. An
/// attached connect prints it after its first `connected` line, between
/// blank lines; without printed events (`--background`, agent) the result
/// ends with it. JSON has the field on the result alone. Switched off, for
/// another method, for a connect by name or for a connect that never
/// connects, there is none.
#[test]
fn the_sponsor_notice_follows_a_pairing_once() {
    use devlanes_cli::sponsor::{AGENT, FIELD, HUMAN_LINES, SPONSOR_URL};
    let paired = json!({"host": "acme", "state": "connected",
                        "paired": {"name": "acme", "kept": false, "name_ignored": false}});
    let attached: &[&str] = &["connecting", "connected", "connected"];
    for (mode, notice) in [
        (OutputMode::Human, HUMAN_LINES[0]),
        (OutputMode::Plain, HUMAN_LINES[0]),
        (OutputMode::Agent, AGENT),
        (OutputMode::Json, FIELD),
    ] {
        for (states, result) in [
            (attached, Some(paired.clone())),
            (&[][..], Some(paired.clone())),
        ] {
            for (method, on) in [
                (Method::Connect, true),
                (Method::Connect, false),
                (Method::HostList, true),
            ] {
                let out = connect_output(method, mode, on, states, result.clone());
                let once = usize::from(on && method == Method::Connect);
                assert_eq!(
                    out.matches(notice).count(),
                    once,
                    "{mode:?} {method:?} on={on} {states:?}: {out}"
                );
            }
        }
        // A connect by name, one whose result is not connected, and one
        // that fails before it connects.
        let by_name = json!({"host": "acme", "state": "connected"});
        let out = connect_output(Method::Connect, mode, true, &[], Some(by_name));
        assert!(!out.contains(notice), "{mode:?}: {out}");
        let retrying = json!({"host": "acme", "state": "retrying",
                              "paired": {"name": "acme", "kept": false, "name_ignored": false}});
        let out = connect_output(Method::Connect, mode, true, &[], Some(retrying));
        assert!(!out.contains(notice), "{mode:?}: {out}");
        let out = connect_output(Method::Connect, mode, true, &["connecting", "failed"], None);
        assert!(!out.contains(notice), "{mode:?}: {out}");
    }
    // Attached JSON output stays one document per line, with no human text.
    let out = connect_output(
        Method::Connect,
        OutputMode::Json,
        true,
        attached,
        Some(paired.clone()),
    );
    for line in out.lines() {
        assert!(
            serde_json::from_str::<Value>(line).is_ok(),
            "{line:?} in {out}"
        );
    }
    let notice = format!(
        "\n{}\n{}\nSponsor devlanes, or give it a star: {SPONSOR_URL}\n",
        HUMAN_LINES[0], HUMAN_LINES[1]
    );
    // Attached, after the first `connected` line, between blank lines.
    let out = connect_output(
        Method::Connect,
        OutputMode::Plain,
        true,
        attached,
        Some(paired.clone()),
    );
    let after = out.find(&notice).expect("the notice");
    assert!(out[..after].contains("state=connected"), "{out}");
    assert!(out[after..].starts_with(&format!("{notice}\n")), "{out}");
    // Without events, last, after the box's line and what needs attention.
    let out = connect_output(
        Method::Connect,
        OutputMode::Human,
        true,
        &[],
        Some(paired.clone()),
    );
    assert!(out.ends_with(&notice), "{out}");
    let out = connect_output(Method::Connect, OutputMode::Agent, true, &[], Some(paired));
    assert!(out.ends_with(&format!("{AGENT}\n")), "{out}");
}

/// `remote sync` lists each synced folder in one row, this machine's first
/// and then those received from boxes. A sync that stopped says why, and
/// the problems a sync ran into are counted.
#[test]
fn remote_sync_is_one_row_per_folder() {
    let data = json!({
        "items": [{"lane": "acme@0", "project": "acme", "unit": "web", "index": 0,
                   "from": "/src/acme/public", "leaf": "public", "ignore": [], "kind": "local",
                   "local": {"to": "/tmp/acme-public", "status": {
                       "source": "/src/acme/public", "state": "watching", "last_sync": null,
                       "files": 12, "bytes": 4096, "written": 12, "removed": 0, "passes": 1,
                       "errors": [{"path": "big.bin", "message": "big.bin is larger than the limit",
                                   "at": {"secs_since_epoch": 0, "nanos_since_epoch": 0}}],
                       "error_count": 3}}}],
        "remote": [{"lane": "acme@1", "unit": "api", "index": 0, "from": "/srv/acme/uploads",
                    "to": "/home/you/.devlanes/sync/studio/acme@1/api/uploads",
                    "state": "failed", "written": 0, "removed": 0, "pruned": 0, "compared": 0,
                    "errors": [], "error": "sending the manifest: the session closed", "updated_ms": 0,
                    "kind": "remote"}],
        "truncated": false, "next_cursor": null,
    });
    let mut data = data;
    // A box keeps the last 16 problems of a sync, so a full list counts as
    // 16 or more.
    data["remote"].as_array_mut().expect("remote").push(json!({
        "lane": "acme@1", "unit": "worker", "index": 0,
        "from": "/srv/acme/cache", "to": "/home/you/.devlanes/sync/studio/acme@1/worker/cache",
        "state": "watching", "written": 0, "removed": 0, "pruned": 0, "compared": 0,
        "errors": (0..16).map(|n| format!("cache/{n}: name differs only in case")).collect::<Vec<_>>(),
        "error": null, "updated_ms": 0, "kind": "remote"}));
    let text = render_text(Method::SyncStatus, &data);
    assert_eq!(
        row(&text, "acme@1 (from a box)"),
        [
            "acme@1 (from a box)",
            "api",
            "failed",
            "/srv/acme/uploads -> /home/you/.devlanes/sync/studio/acme@1/api/uploads"
        ]
    );
    for line in [
        "! acme@0:web: syncing /src/acme/public ran into 3 problems. The last was \"big.bin is larger than the limit\".",
        "! acme@1:api: syncing /srv/acme/uploads failed: sending the manifest: the session closed.",
        "! acme@1:worker: syncing /srv/acme/cache ran into 16 or more problems. The last was \"cache/15: name differs only in case\".",
        "sync acme@0:web /src/acme/public -> /tmp/acme-public state=watching\n",
        "sync acme@1:api /srv/acme/uploads -> /home/you/.devlanes/sync/studio/acme@1/api/uploads state=failed box=true\n",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert_eq!(
        render_text(Method::SyncStatus, &json!({"items": [], "remote": []})),
        "--- human (exit 0)\nno synced folders\n--- plain (exit 0)\nno synced folders\n--- agent (exit 0)\nno synced folders\n"
    );
}

/// `remote connect` ends with the box in one line and its problems, in
/// place of everything the box mirrors. A box whose link is away says its
/// ports are kept. An attached connect says each state first and the
/// daemon's error as a sentence of its own.
#[test]
fn remote_connect_ends_with_the_box_in_one_line() {
    let render = |mode: OutputMode, data: &Value| {
        runtime(mode)
            .reporter()
            .result(&Report::new(Method::Connect, data))
            .expect("render")
            .stdout
    };
    let mut data = box_with_used_ports();
    data["paired"] = json!({"name": "studio", "kept": false, "name_ignored": false,
                            "held_by_pairing": null});
    assert!(
        render(OutputMode::Human, &data).ends_with(
            "to connect to it again: devlanes remote connect studio\n\
             connected to studio: 1 lane · 71 of 73 ports · 56 hostnames\n\
             ! studio: 2 ports are not mirrored because they are used here by programs (5432, 6379).\n"
        ),
        "{}",
        render(OutputMode::Human, &data)
    );
    let away = away_box(
        "vps",
        "p2p",
        "reconnecting",
        "the box is not reachable (timed out)",
    );
    assert!(
        render(OutputMode::Human, &away)
            .starts_with("reconnecting to vps. 1 lane · 3 ports kept · 2 hostnames.\n"),
        "{}",
        render(OutputMode::Human, &away)
    );
    let event_in = |mode: OutputMode, data: Value| {
        let event = Event {
            seq: 1,
            event: devlanes_proto::remote::STATE_EVENT.into(),
            data,
        };
        let rendered = runtime(mode)
            .reporter()
            .event(Method::Connect, &event)
            .expect("event");
        (event, rendered)
    };
    let event = |data: Value| event_in(OutputMode::Human, data).1.stdout;
    assert_eq!(
        event(
            json!({"host": "vps", "state": "reconnecting", "retry_in_ms": 5000,
                     "error": "the box is not reachable (timed out)"})
        ),
        "reconnecting to vps in 5s. The box is not reachable (timed out).\n"
    );
    // The current texts and an older box's, each with the command printed
    // as the fix the line adds prints it.
    for (state, error, fix, line) in [
        (
            "reconnecting",
            "the box is not reachable (timed out). Check that its devlanes daemon is running",
            "",
            "reconnecting to vps. The box is not reachable (timed out). Check that its devlanes daemon is running.\n",
        ),
        (
            "reconnecting",
            "the box is not reachable (timed out); check that its devlanes daemon is running",
            "",
            "reconnecting to vps. The box is not reachable (timed out); check that its devlanes daemon is running.\n",
        ),
        (
            "needs_pairing",
            "the box no longer accepts this machine's pairing and needs a new short pairing code from `devlanes daemon pair --short` on the box",
            "devlanes daemon pair --short on vps, then devlanes remote connect vps --code <code>",
            "vps needs pairing. The box no longer accepts this machine's pairing and needs a new short pairing code from devlanes daemon pair --short on the box. Then run devlanes remote connect vps --code <code>.\n",
        ),
        (
            "needs_pairing",
            "the box no longer accepts this machine's pairing and needs a new short code from `devlanes daemon pair --short` on the box",
            "devlanes daemon pair --short on vps, then devlanes remote connect vps --code <code>",
            "vps needs pairing. The box no longer accepts this machine's pairing and needs a new short code from devlanes daemon pair --short on the box. Then run devlanes remote connect vps --code <code>.\n",
        ),
        (
            "failed",
            "the command for vps exited with code 127: sh: devlanes: not found. Check that devlanes is installed on vps",
            "",
            "connecting to vps failed. The command for vps exited with code 127: sh: devlanes: not found. Check that devlanes is installed on vps.\n",
        ),
        (
            "failed",
            "the command for vps exited with exit status: 127: sh: devlanes: not found. Check that devlanes is installed on vps",
            "",
            "connecting to vps failed. The command for vps exited with exit status: 127: sh: devlanes: not found. Check that devlanes is installed on vps.\n",
        ),
    ] {
        assert_eq!(
            event(json!({"host": "vps", "state": state, "error": error, "fix": fix})),
            line
        );
    }
    // A box that revoked this machine is named so first, and the error's
    // sentence that says it again is left out. An older box's one sentence
    // stays whole.
    let fix = "devlanes daemon pair --short on vps, then devlanes remote connect vps --code <code>";
    for (error, line) in [
        (
            "the box revoked this machine's pairing. Run `devlanes daemon pair --short` on the box for a new short pairing code",
            "vps revoked this machine. Run devlanes daemon pair --short on the box for a new short pairing code. Then run devlanes remote connect vps --code <code>.\n",
        ),
        (
            "the box revoked this machine's pairing and needs a new short code from `devlanes daemon pair --short` on the box",
            "vps revoked this machine. The box revoked this machine's pairing and needs a new short code from devlanes daemon pair --short on the box. Then run devlanes remote connect vps --code <code>.\n",
        ),
        // A wrong code after the revoke keeps the box revoked, with the box's
        // refusal as the error.
        (
            "the short pairing code is wrong, expired or already used. Get a new one with `devlanes daemon pair --short` on the box",
            "vps revoked this machine. The short pairing code is wrong, expired or already used. Get a new one with devlanes daemon pair --short on the box. Then run devlanes remote connect vps --code <code>.\n",
        ),
    ] {
        assert_eq!(
            event(
                json!({"host": "vps", "state": "needs_pairing", "revoked": true,
                         "error": error, "fix": fix})
            ),
            line
        );
    }
    assert_eq!(
        event(json!({"host": "vps", "state": "connecting", "attempt": 2})),
        "connecting to vps (attempt 2)\n"
    );

    // An attached connect prints the pairing with its first state. Its
    // result, which carries `paired` too, says it once: in agent output the
    // event printed nothing, so the result keeps it.
    let first = json!({"host": "studio", "state": "connecting", "paired": data["paired"]});
    for (mode, again) in [(OutputMode::Human, false), (OutputMode::Agent, true)] {
        let (event, printed) = event_in(mode, first.clone());
        let mut streamed = Streamed::default();
        streamed.record(&event, &printed);
        let result = runtime(mode)
            .reporter()
            .result(&Report::new(Method::Connect, &data).with_streamed(streamed))
            .expect("render")
            .stdout;
        assert_eq!(
            result.contains("this machine keeps the box as studio")
                || result.contains("paired box=studio"),
            again,
            "{mode:?}: {result}"
        );
    }
    // `remote disconnect` ends an attached connect with no `stopped` event,
    // so the result says it; after a printed `stopped` it does not again.
    // The answer still lists the ports of the mirror as it last was, which
    // are released by then.
    let mut stopped = box_with_used_ports();
    stopped["state"] = json!("stopped");
    stopped["connected_since_ms"] = Value::Null;
    assert_eq!(
        render(OutputMode::Human, &stopped),
        "disconnected from studio\n"
    );
    assert_eq!(
        render(OutputMode::Agent, &stopped),
        "box studio transport=p2p state=stopped version=0.17.2\n"
    );
    let (event, printed) = event_in(
        OutputMode::Human,
        json!({"host": "studio", "state": "stopped"}),
    );
    let mut streamed = Streamed::default();
    streamed.record(&event, &printed);
    assert_eq!(
        runtime(OutputMode::Human)
            .reporter()
            .result(&Report::new(Method::Connect, &stopped).with_streamed(streamed))
            .expect("render")
            .stdout,
        ""
    );
}

/// Warnings about another box name it; the proxy port and range overlap
/// warnings say what to do.
#[test]
fn box_collision_warnings_name_the_other_box() {
    let line = |data: serde_json::Value| {
        let event = Event {
            seq: 1,
            event: "remote.warning".into(),
            data,
        };
        runtime(OutputMode::Agent)
            .reporter()
            .event(Method::Subscribe, &event)
            .expect("event")
            .stdout
    };
    assert_eq!(
        line(
            json!({"host": "beta", "code": "lane_skipped", "lane": "acme@0",
            "hosts": ["web.acme.localhost"], "box": "alpha"})
        ),
        "warn beta: lane acme@0 is not mirrored because box alpha already serves web.acme.localhost. Run devlanes lane clean for that lane on alpha, or disconnect alpha\n"
    );
    assert_eq!(
        line(
            json!({"host": "beta", "code": "lane_skipped", "lane": "acme@0",
            "hosts": ["web.acme.localhost"], "box": null, "local_lanes": ["acme@0"]})
        ),
        "warn beta: lane acme@0 is not mirrored because lane acme@0 on this machine already serves web.acme.localhost. Stopped lanes keep their hostnames, so run devlanes lane clean acme@0 to free them\n"
    );
    assert_eq!(
        line(
            json!({"host": "beta", "code": "port_in_use", "port": 20004, "box": "alpha",
            "held_by": "acme@0:db", "message": "…"})
        ),
        "warn beta: port 20004 is not mirrored because box alpha already mirrors it for acme@0:db\n"
    );
    assert_eq!(
        line(
            json!({"host": "hetzner", "code": "proxy_port_in_use", "port": 8443,
            "own_port": 443, "holder": "in use by nginx, pid 812", "message": "…"})
        ),
        "warn hetzner: this machine cannot use the box's HTTPS port 8443 (in use by nginx, pid 812). Open its hostnames on port 443.\n"
    );
    assert_eq!(
        line(
            json!({"host": "beta", "code": "ports_range_overlap", "range": "20000-32767",
            "overlaps": ["box alpha (20000-29999)", "box gamma (30000-32767)"],
            "message": "…"})
        ),
        "warn beta: the box's ports.range 20000-32767 overlaps box alpha (20000-29999) and box gamma (30000-32767). Lanes that only one of them runs can get the same ports, and then only one is mirrored here. Give each box its own ports.range before such lanes get their ports.\n"
    );
}

/// A skipped lane's warning names the lane in use and the command that
/// switches, or what to stop first. `choice_cleared` says which local lane
/// took the hostnames back.
#[test]
fn lane_choice_warnings_say_how_to_switch() {
    let line = |data: serde_json::Value| {
        let event = Event {
            seq: 1,
            event: "remote.warning".into(),
            data,
        };
        runtime(OutputMode::Agent)
            .reporter()
            .event(Method::Subscribe, &event)
            .expect("event")
            .stdout
    };
    let skipped = |cause: &str, winner: Value| {
        json!({"host": "fork-b", "code": "lane_skipped", "lane": "acme@0",
               "hosts": ["web.acme.localhost"], "box": winner, "local_lanes": [],
               "cause": cause, "winner_lane": "acme@0"})
    };
    assert_eq!(
        line(skipped("box_earlier", json!("fork-a"))),
        "warn fork-b: lane acme@0 is not mirrored because fork-a's acme@0 is in use. devlanes remote use fork-b acme@0 switches\n"
    );
    assert_eq!(
        line(skipped("local_stopped", Value::Null)),
        "warn fork-b: lane acme@0 is not mirrored because this machine's acme@0 is in use. devlanes remote use fork-b acme@0 switches\n"
    );
    assert_eq!(
        line(skipped("local_running", Value::Null)),
        "warn fork-b: lane acme@0 is not mirrored because acme@0 runs on this machine. Stop it with devlanes stop --lane acme@0. Then run devlanes remote use fork-b acme@0.\n"
    );
    // `devlanes stop` leaves containers up, so the commands stop exactly the
    // lane's own ones.
    let mut held = skipped("local_running", Value::Null);
    held["holds"] = json!("containers");
    held["compose_project"] = json!("acme-lane0");
    held["containers"] = json!(["devlanes-acme-lane0-cerbos"]);
    assert_eq!(
        line(held),
        "warn fork-b: lane acme@0 is not mirrored because acme@0's containers run on this machine. Stop them with docker compose -p acme-lane0 stop and docker stop devlanes-acme-lane0-cerbos. Then run devlanes remote use fork-b acme@0.\n"
    );
    // A switch someone asked for is a plain line, not a warning.
    assert_eq!(
        line(
            json!({"host": "fork-b", "code": "lane_switched", "lane": "acme@0",
                    "to": "fork-b", "from": "fork-a", "message": "…"})
        ),
        "acme@0 now comes from fork-b\n"
    );
    assert_eq!(
        line(
            json!({"host": "fork-b", "code": "lane_switched", "lane": "acme@0",
                    "to": null, "from": "fork-b", "message": "…"})
        ),
        "acme@0 now comes from this machine\n"
    );
    assert_eq!(
        line(
            json!({"host": "fork-b", "code": "choice_cleared", "lane": "acme@0",
                    "local_lane": "acme@0", "message": "…"})
        ),
        "warn fork-b: acme@0 started on this machine, so fork-b's acme@0 is no longer mirrored or chosen.\n"
    );
    assert_eq!(
        line(
            json!({"host": "fork-b", "code": "choice_cleared", "lane": "shop@0",
                    "local_lane": "acme@1", "message": "…"})
        ),
        "warn fork-b: acme@1 started on this machine, so fork-b's shop@0 is no longer mirrored or chosen.\n"
    );
    // Containers that came back by themselves are no start.
    assert_eq!(
        line(
            json!({"host": "fork-b", "code": "choice_cleared", "lane": "acme@0",
                    "local_lane": "acme@0", "holds": "containers", "message": "…"})
        ),
        "warn fork-b: acme@0's containers run on this machine, so fork-b's acme@0 is no longer mirrored or chosen. Stop them, then run devlanes remote use fork-b acme@0 to switch back.\n"
    );
}

/// `remote use` says where the lane comes from now and which lane stopped
/// serving it. Agents get one line, and `--json` the daemon's reply.
#[test]
fn remote_use_says_where_the_lane_comes_from() {
    let human = |data: Value| {
        runtime(OutputMode::Human)
            .reporter()
            .result(&Report::new(Method::RemoteUse, &data))
            .expect("render")
            .stdout
    };
    let reply = |host: Value, previous: Value, mirrored: bool| json!({"lane": "acme@0", "host": host, "previous": previous, "mirrored": mirrored});
    assert_eq!(
        human(reply(json!("fork-b"), json!("fork-a"), true)),
        "acme@0 now comes from fork-b. fork-a's lane is no longer mirrored.\n"
    );
    assert_eq!(
        human(reply(json!("fork-b"), Value::Null, true)),
        "acme@0 now comes from fork-b. This machine's lane gets the hostnames back when it starts.\n"
    );
    assert_eq!(
        human(reply(Value::Null, json!("fork-b"), true)),
        "acme@0 now comes from this machine. fork-b's lane is no longer mirrored.\n"
    );
    assert_eq!(
        human(reply(json!("fork-b"), json!("fork-b"), true)),
        "acme@0 already comes from fork-b.\n"
    );
    assert_eq!(
        human(reply(json!("fork-b"), json!("fork-a"), false)),
        "fork-b's acme@0 is chosen but not mirrored yet. devlanes remote ls shows why.\n"
    );
    let mut replacing = reply(Value::Null, json!("fork-a"), true);
    replacing["replaced"] = json!([{"lane": "shop@0", "host": "fork-a"}]);
    assert_eq!(
        human(replacing),
        "acme@0 now comes from this machine. fork-a's lane is no longer mirrored.\nThe choice of fork-a's shop@0 is deleted, since it clashes.\n"
    );
    // A daemon from before `waits_for` sends none: only a box that is not
    // connected made a choice pending then.
    let mut offline = reply(json!("fork-b"), json!("fork-a"), false);
    offline["pending"] = json!(true);
    assert_eq!(
        human(offline),
        "acme@0 will come from fork-b once it connects.\n"
    );
    let mut tasks = reply(json!("fork-b"), json!("fork-a"), false);
    tasks["nothing_to_mirror"] = json!(true);
    assert_eq!(
        human(tasks),
        "fork-b's acme@0 is chosen, but it has nothing this machine mirrors: no service, container or external port.\n"
    );
    // Connected, but the box's lane is not mirrored here yet.
    let mut unmirrored = reply(json!("fork-b"), json!("fork-a"), false);
    unmirrored["pending"] = json!(true);
    unmirrored["waits_for"] = json!("mirror");
    assert_eq!(
        human(unmirrored.clone()),
        "acme@0 will come from fork-b once this machine mirrors it.\n"
    );
    let agent = runtime(OutputMode::Agent)
        .reporter()
        .result(&Report::new(Method::RemoteUse, &unmirrored))
        .expect("render")
        .stdout;
    assert_eq!(
        agent,
        "remote use lane=acme@0 from=fork-b previous=fork-a mirrored=false pending=true waits_for=mirror\n"
    );
    let data = reply(json!("fork-b"), json!("fork-a"), true);
    let agent = runtime(OutputMode::Agent)
        .reporter()
        .result(&Report::new(Method::RemoteUse, &data))
        .expect("render")
        .stdout;
    assert_eq!(
        agent,
        "remote use lane=acme@0 from=fork-b previous=fork-a mirrored=true pending=false\n"
    );
    let json = runtime(OutputMode::Json)
        .reporter()
        .result(&Report::new(Method::RemoteUse, &data))
        .expect("json")
        .stdout;
    assert_eq!(serde_json::from_str::<Value>(&json).expect("json"), data);
}

/// A forgotten box, after `--forget` or a disconnect of a throwaway box,
/// says what happened to its synced folders and that it needs a new
/// pairing code. Its name is a host name again, which often resolves on a
/// LAN, so the output says that typing it now tries SSH or a `remote.boxes`
/// entry. Plain output keeps the fields a script reads.
#[test]
fn remote_disconnect_says_what_forgetting_did() {
    let render = |mode: OutputMode, data: &Value| {
        runtime(mode)
            .reporter()
            .result(&Report::new(Method::Disconnect, data))
            .expect("render")
            .stdout
    };
    let forgot = json!({"disconnected": ["hzk"], "forgotten": ["hzk"]});
    assert_eq!(
        render(OutputMode::Human, &forgot),
        "forgot hzk. To use it again, get a new pairing code from the box. devlanes remote connect hzk would now take hzk as an SSH host or a remote.boxes entry.\n"
    );
    assert_eq!(
        render(OutputMode::Agent, &forgot),
        "forgot hzk. To use it again, get a new pairing code from the box. `devlanes remote connect hzk` would now take hzk as an SSH host or a remote.boxes entry.\n"
    );
    let removed = json!({"disconnected": ["preview", "my-vps"], "forgotten": ["preview"],
                         "removed_synced": ["preview"]});
    assert_eq!(
        render(OutputMode::Human, &removed),
        "disconnected: my-vps\nforgot preview and deleted the folders synced from it. To use it again, get a new pairing code from the box. devlanes remote connect preview would now take preview as an SSH host or a remote.boxes entry.\n"
    );
    let kept = json!({"disconnected": ["preview"], "forgotten": ["preview"],
                      "kept_synced": [{"host": "preview", "reason": "name_held"}]});
    assert!(
        render(OutputMode::Human, &kept)
            .contains("The folders synced from it stay, because another box has the same name."),
        "{}",
        render(OutputMode::Human, &kept)
    );
    let failed = json!({"disconnected": ["preview"], "forgotten": ["preview"],
                        "kept_synced": [{"host": "preview", "reason": "removal_failed"}]});
    assert!(
        render(OutputMode::Human, &failed)
            .contains("Deleting the folders synced from it failed. devlanes daemon logs says why."),
        "{}",
        render(OutputMode::Human, &failed)
    );
    // A reason this devlanes does not know: the folders stay.
    let unknown = json!({"disconnected": ["preview"], "forgotten": ["preview"],
                         "kept_synced": [{"host": "preview", "reason": "something_new"}]});
    let unknown = render(OutputMode::Human, &unknown);
    assert!(
        unknown.contains(" The folders synced from it stay. ") && !unknown.contains("failed"),
        "{unknown}"
    );
    // The last state of a box forgotten while `remote connect` is attached,
    // or in `events -f`, says the same; plain output keeps the fields.
    // Agent output shows a connect's result only, so its row is `events -f`.
    let event = |mode: OutputMode, data: Value| {
        let method = match mode {
            OutputMode::Agent => Method::Subscribe,
            _ => Method::Connect,
        };
        runtime(mode)
            .reporter()
            .event(
                method,
                &Event {
                    seq: 0,
                    event: devlanes_proto::remote::STATE_EVENT.into(),
                    data,
                },
            )
            .expect("event")
            .stdout
    };
    let gone = json!({"host": "preview", "state": "stopped", "forgotten": true,
                      "removed_synced": true});
    assert_eq!(
        event(OutputMode::Human, gone.clone()),
        "forgot preview and deleted the folders synced from it. To use it again, get a new pairing code from the box. devlanes remote connect preview would now take preview as an SSH host or a remote.boxes entry.\n"
    );
    assert!(
        event(OutputMode::Plain, gone).contains("forgotten=true"),
        "plain keeps the fields"
    );
    // A box whose forget failed, or that is not throwaway, ends with a plain
    // `stopped`, which says nothing of forgetting.
    let stopped = event(
        OutputMode::Human,
        json!({"host": "preview", "state": "stopped"}),
    );
    assert!(!stopped.contains("forgot"), "{stopped}");
    let held = event(
        OutputMode::Agent,
        json!({"host": "preview", "state": "stopped", "forgotten": true,
               "removed_synced": false, "kept_synced": "removal_failed"}),
    );
    assert!(
        held.starts_with("forgot preview. To use it again")
            && held.contains("`devlanes daemon logs` says why."),
        "{held}"
    );
    assert_eq!(
        render(OutputMode::Plain, &forgot),
        "disconnected: hzk\nforgotten: hzk\n"
    );
    assert_eq!(
        render(OutputMode::Human, &json!({"disconnected": ["hzk"]})),
        "disconnected: hzk\n"
    );
}

/// `remote ls` gives each skipped lane a line with the lane in use and the
/// command that switches, and names this machine's lanes a box lane is in
/// use instead of. `--json` keeps every field.
#[test]
fn remote_ls_names_the_lane_in_use() {
    let hosts = json!({"items": [
        {"host": "fork-a", "state": "connected", "transport": "ssh", "ports": [],
         "chosen_lanes": [],
         "skipped_lanes": [
            {"lane": "acme@0", "hosts": ["web.acme.localhost"], "box": "fork-b",
             "reason": "fork-b's acme@0 is in use", "cause": "box_chosen",
             "winner": "fork-b", "winner_lane": "acme@0", "can_use": true},
            {"lane": "shop@0", "hosts": ["shop.localhost"], "box": null,
             "reason": "shop@0 runs on this machine", "cause": "local_running",
             "winner": null, "winner_lane": "shop@0", "can_use": false,
             "holds": "processes"},
            {"lane": "blog@0", "hosts": ["blog.localhost"], "box": null,
             "reason": "blog@0's containers run on this machine", "cause": "local_running",
             "winner": null, "winner_lane": "blog@0", "can_use": false,
             "holds": "containers", "compose_project": "blog-lane0", "containers": []}]},
        {"host": "fork-b", "state": "connected", "transport": "ssh", "ports": [],
         "chosen_lanes": ["acme@0"], "skipped_lanes": []},
    ], "yielded_local_lanes": [{"lane": "acme@0", "winner": "fork-b"}],
       "truncated": false, "next_cursor": null});
    let text = render_text(Method::HostList, &hosts);
    for expected in [
        "! fork-a: lane acme@0 is not mirrored because fork-b's acme@0 is in use. Run devlanes remote use fork-a acme@0 to switch.",
        "! fork-a: lane shop@0 is not mirrored because shop@0 runs on this machine. Stop it with devlanes stop --lane shop@0. Then run devlanes remote use fork-a shop@0 to switch.",
        "! fork-a: lane blog@0 is not mirrored because blog@0's containers run on this machine. Stop them with docker compose -p blog-lane0 stop. Then run devlanes remote use fork-a blog@0 to switch.",
        "! fork-b's lane acme@0 is in use instead of this machine's. Run devlanes remote use --local acme@0 to switch back.",
        "warn fork-a: lane acme@0 is not mirrored because",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    let json = runtime(OutputMode::Json)
        .reporter()
        .result(&Report::new(Method::HostList, &hosts))
        .expect("json")
        .stdout;
    assert_eq!(serde_json::from_str::<Value>(&json).expect("json"), hosts);
}

/// Each `remote use` refusal says what is wrong and what to run.
#[test]
fn remote_use_refusals_say_what_to_do() {
    let stderr = |code: &str, data: Value| {
        runtime(OutputMode::Agent)
            .reporter()
            .error(&RpcError::new(code, data, 1), None)
            .stderr
    };
    for (code, data, says, fix) in [
        (
            "box_unknown",
            json!({"host": "fork-c", "message": "…"}),
            "this machine knows no box called fork-c",
            "devlanes remote ls",
        ),
        (
            "lane_not_on_box",
            json!({"host": "fork-b", "lane": "acme@9", "message": "…"}),
            "box fork-b has no lane acme@9",
            "devlanes remote ls",
        ),
        (
            "local_lane_running",
            json!({"host": "fork-b", "lane": "acme@0", "local_lane": "acme@0", "message": "…"}),
            "acme@0 runs on this machine. Stop it with devlanes stop --lane acme@0. Then run devlanes remote use fork-b acme@0.",
            "devlanes stop --lane acme@0",
        ),
        (
            "local_lane_running",
            json!({"host": "fork-b", "lane": "acme@0", "local_lane": "acme@0",
                   "holds": "containers", "compose_project": "acme-lane0",
                   "containers": ["devlanes-acme-lane0-cerbos"], "message": "…"}),
            "acme@0's containers run on this machine. Stop them with docker compose -p acme-lane0 stop and docker stop devlanes-acme-lane0-cerbos. Then run devlanes remote use fork-b acme@0.",
            "docker compose -p acme-lane0 stop",
        ),
        (
            "local_lane_running",
            json!({"host": "fork-b", "lane": "acme@0", "local_lane": "acme@0",
                   "holds": "processes", "compose_project": "acme-lane0",
                   "containers": ["devlanes-acme-lane0-cerbos"], "message": "…"}),
            "acme@0 runs on this machine. Stop it with devlanes stop --lane acme@0. Stop its containers with docker compose -p acme-lane0 stop and docker stop devlanes-acme-lane0-cerbos. Then run devlanes remote use fork-b acme@0.",
            "docker compose -p acme-lane0 stop",
        ),
        (
            "local_lane_unknown",
            json!({"lane": "acme@4", "message": "…"}),
            "this machine has no lane acme@4",
            "devlanes remote use <box> acme@4",
        ),
    ] {
        let text = stderr(code, data);
        assert!(text.contains(says), "{code}: {text}");
        assert!(text.contains(fix), "{code}: {text}");
    }
}
