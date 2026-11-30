//! Wording for daemon error codes and `why` reason codes. The daemon only sends
//! codes with data; every sentence and hint lives here.

use devlanes_core::paths::names_a_path;
use devlanes_proto::{LaneSummary, RpcError, UnitDrift};
use serde_json::{Value, json};

use super::{clean, compact_fields, display_value, list, text};
use crate::Hint;

/// A field as text, `unknown` when absent.
fn field(data: &Value, key: &str) -> String {
    data.get(key)
        .filter(|value| !value.is_null())
        .map(display_value)
        .unwrap_or_else(|| "unknown".into())
}

/// `data.lane:data.unit`, or whichever part exists.
fn target(data: &Value) -> String {
    match (text(data, "lane"), text(data, "unit")) {
        (lane, unit) if !lane.is_empty() && !unit.is_empty() => format!("{lane}:{unit}"),
        (lane, unit) if unit.is_empty() => lane,
        (_, unit) => unit,
    }
}

/// `devlanes logs LANE:UNIT --tail 200` when the data names a unit.
fn logs_hint(data: &Value) -> Option<Hint> {
    let unit = text(data, "unit");
    if unit.is_empty() {
        return None;
    }
    let lane = text(data, "lane");
    Some(if lane.is_empty() {
        Hint::command(["logs", unit.as_str(), "--tail", "200"])
    } else {
        Hint::logs(&lane, &unit, 200)
    })
}

/// Why a unit's process did not start, from `spawn_failed` data `{program,
/// reason?, path_searched?, cwd?, errno?, message}`. Daemons before `reason`
/// existed send only `message`.
pub(crate) fn spawn_cause(data: &Value) -> String {
    let program = text(data, "program");
    match text(data, "reason").as_str() {
        "not_found" if names_a_path(&program) => format!("{program}: no such file"),
        "not_found" => format!("{program}: command not found on PATH"),
        "not_executable" => format!("{program} is not executable"),
        "cwd_missing" => format!("working directory {} does not exist", text(data, "cwd")),
        _ => {
            let mut cause = text(data, "message");
            if !program.is_empty() {
                cause = format!("{program}: {cause}");
            }
            if let Some(errno) = data.get("errno").and_then(Value::as_str) {
                cause.push_str(&format!(" ({errno})"));
            }
            cause
        }
    }
}

/// The fix for a spawn the program, not the unit, broke: the lane's PATH for a
/// program not found there, `chmod +x` for one that cannot run.
pub(crate) fn spawn_hint(data: &Value) -> Option<Hint> {
    let unit = text(data, "unit");
    let lane = text(data, "lane");
    match text(data, "reason").as_str() {
        "not_found" if !names_a_path(&text(data, "program")) && !unit.is_empty() => {
            let mut args = vec!["env", "show", unit.as_str()];
            if !lane.is_empty() {
                args.extend(["--lane", lane.as_str()]);
            }
            Some(Hint(format!(
                "check the lane's PATH: {}",
                Hint::command(args).0
            )))
        }
        "not_executable" => data
            .get("resolved")
            .and_then(Value::as_str)
            .map(|path| Hint(format!("chmod +x {}", crate::shell_quote(path)))),
        _ => None,
    }
}

/// `; GET /healthz (Host: 127.0.0.1:3000) answered 302` (`, expected 200` when a
/// status was set) from an http check's timeout data `{http_path?, http_host?,
/// last_status?, expected_status?}`; `; last answer 302` from daemons that send no
/// `http_path`; empty when nothing answered.
fn last_answer(data: &Value) -> String {
    let Some(code) = int(data, "last_status") else {
        return String::new();
    };
    let path = text(data, "http_path");
    let answer = if path.is_empty() {
        format!("; last answer {code}")
    } else {
        let host = text(data, "http_host");
        format!("; GET {path} (Host: {host}) answered {code}")
    };
    match int(data, "expected_status") {
        Some(expected) => format!("{answer}, expected {expected}"),
        None => answer,
    }
}

/// `log cannot be read or written (the log writer stopped)` from a
/// `ready_log_failed` reason's `{message}`, which names a stopped writer or
/// the read error.
fn log_failure(data: &Value) -> String {
    match text(data, "message") {
        message if message.is_empty() => "log cannot be read or written".into(),
        message => format!("log cannot be read or written ({message})"),
    }
}

/// `stopped by its timeout of 1m`: a task that ran past its own `timeout:`
/// (`task_timeout`), for the CLI and the TUI.
pub fn task_timeout(data: &Value) -> String {
    match data.get("timeout_ms").and_then(Value::as_u64) {
        Some(ms) => format!("stopped by its timeout of {}", super::duration(ms)),
        None => "stopped by its timeout".into(),
    }
}

/// The fix for an http check that timed out on a non-2xx answer without a
/// configured `status`: probe a route that answers 2xx, sending the app's own
/// hostname when it routes by host, or accept that code.
pub fn status_hint(data: &Value) -> Option<Hint> {
    let code = int(data, "last_status").filter(|code| !(200..300).contains(code))?;
    int(data, "expected_status").is_none().then(|| {
        Hint(format!(
            "use a `ready.http.path` that answers 2xx, set `ready.http.host` if the app routes by hostname, or set `ready.http.status: {code}`"
        ))
    })
}

/// Candidate list for `not_found` and `ambiguous`.
fn candidates(data: &Value) -> String {
    let names: Vec<String> = list(data, "candidates").iter().map(display_value).collect();
    if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    }
}

/// What a daemon of a release without GUI services means by refusing `gui`.
pub(crate) const DAEMON_WITHOUT_GUI: &str =
    "the running daemon is from a release without GUI services; restart it to run this release";

/// A `config_error` and its hint. A daemon released before GUI services
/// refuses a project with `gui: true` ([`devlanes_proto::GUI_UNSUPPORTED`])
/// although this CLI's `config check` passes it, so that one says to restart
/// the daemon.
fn config_error(data: &Value) -> (String, Option<Hint>) {
    if text(data, "message").contains(devlanes_proto::GUI_UNSUPPORTED) {
        return (
            DAEMON_WITHOUT_GUI.into(),
            Some(Hint::command(["daemon", "restart"])),
        );
    }
    (
        config_invalid(data),
        Some(Hint::command(["config", "check"])),
    )
}

/// `devlanes.yaml is invalid at line 2, column 1: unknown field`, the TUI's
/// wording of `config_error` (`devlanes-tui` `words.rs`). Line 0 means the
/// file could not be read, so it is left out.
fn config_invalid(data: &Value) -> String {
    let message = text(data, "message");
    let file = text(data, "file");
    let path = text(data, "path");
    let file = match (file.is_empty(), path.is_empty()) {
        (false, _) => file,
        (true, false) => format!("devlanes.yaml in {path}"),
        (true, true) => "devlanes.yaml".into(),
    };
    let number = |key| int(data, key).filter(|n| *n > 0);
    match (number("line"), number("column")) {
        (Some(line), Some(column)) => {
            format!("{file} is invalid at line {line}, column {column}: {message}")
        }
        (Some(line), None) => format!("{file} is invalid at line {line}: {message}"),
        _ => format!("{file} is invalid: {message}"),
    }
}

/// `global_env.API_KEY has no value in lane acme@2: ...`: a value of a file that
/// loads did not evaluate, such as `${{ env.X }}` the shell does not set. The
/// file is valid, so there is no `config check` hint.
fn unresolved_value(data: &Value) -> String {
    format!(
        "{} has no value in {}: {}",
        field(data, "path"),
        or_this_lane(&text(data, "lane")),
        text(data, "message")
    )
}

/// What woke or last kept a lane awake (`LanePower.last_activity`,
/// `lane.thawed.activity`) as words: `a request`, `a stop`.
pub(crate) fn activity(word: &str) -> String {
    match word {
        "proxy" => "a request".into(),
        "connection" => "a connection".into(),
        "cpu" => "CPU use".into(),
        "command" => "a command".into(),
        // Input from a viewer or tool of a GUI service's window.
        "gui" => "input in a GUI window".into(),
        "start" => "a start".into(),
        // A stop, restart or clean thaws the lane before it stops anything.
        "stop" => "a stop".into(),
        "" => "activity".into(),
        other => other.into(),
    }
}

/// `lane acme@2`, or `this lane` when the error names none.
fn or_this_lane(lane: &str) -> String {
    if lane.is_empty() {
        "this lane".into()
    } else {
        format!("lane {lane}")
    }
}

/// `devlanes ARGS --lane LANE`, without `--lane` when `lane` is empty.
fn lane_command<S: AsRef<str>>(args: impl IntoIterator<Item = S>, lane: &str) -> Hint {
    let mut args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_owned())
        .collect();
    if !lane.is_empty() {
        args.extend(["--lane".to_owned(), lane.to_owned()]);
    }
    Hint::command(args)
}

/// Integer field.
fn int(data: &Value, key: &str) -> Option<i64> {
    data.get(key).and_then(Value::as_i64)
}

/// `queued: 6 of 40 starting, CPU 93%` from the start gate's `queued` reason data
/// `{position, queued, in_flight, window, hold, cpu_percent?, memory_pressure?}`,
/// or `queued: waiting for migrate-db` while the unit's start waits for its lane
/// (`{waiting_for}`: `containers`, `setup`, a task name, or `lane`).
fn queued(data: &Value) -> String {
    if let Some(step) = data.get("waiting_for").and_then(Value::as_str) {
        return match step {
            "lane" => "queued: waiting for the lane".into(),
            step => format!("queued: waiting for {step}"),
        };
    }
    let mut text = match (int(data, "position"), int(data, "queued")) {
        (Some(position), Some(total)) => format!("queued: {position} of {total} starting"),
        (Some(position), None) => format!("queued: {position} in line to start"),
        _ => "queued for a start slot".into(),
    };
    if let Some(cpu) = data.get("cpu_percent").and_then(Value::as_f64) {
        text.push_str(&format!(", CPU {cpu:.0}%"));
    }
    if let Some(pressure) = data.get("memory_pressure").filter(|value| !value.is_null()) {
        text.push_str(&format!(", memory pressure {}", display_value(pressure)));
    }
    if data.get("hold").and_then(Value::as_str) == Some("memory_critical") {
        text.push_str("; held until memory pressure drops");
    }
    text
}

/// A one-line message and an optional hint for a daemon error.
pub(crate) fn error_message(error: &RpcError) -> (String, Option<Hint>) {
    let data = &error.data;
    let reference = || {
        let value = text(data, "reference");
        if value.is_empty() {
            target(data)
        } else {
            value
        }
    };
    match error.code.as_str() {
        // The caller replaces the hint with one that lists what this command accepts.
        "not_found" => {
            let options = list(data, "candidates");
            let name = reference();
            // A box lane a `gui` command looked for, with boxes that are away.
            let away: Vec<String> = list(data, "boxes_not_connected")
                .iter()
                .map(display_value)
                .collect();
            // A typo of a listed name is the likeliest meaning.
            let mut message = if away.is_empty() {
                format!("{name} not found")
            } else {
                format!(
                    "{name} is not a lane of this machine or of a connected box (not connected: {})",
                    away.join(", ")
                )
            };
            if let Some(guess) = did_you_mean(name.rsplit(':').next().unwrap_or(&name), options) {
                message.push_str(&format!("; did you mean {}?", super::clean(guess)));
            }
            match options.len() {
                0 => {}
                1..=12 => message.push_str(&format!("; options: {}", candidates(data))),
                n => message.push_str(&format!("; {n} options")),
            }
            // An unknown `--project`: its file may never have been named yet. The
            // daemon's `hint` only marks that case; the wording stays here.
            if data.get("hint").is_some_and(|hint| !hint.is_null()) {
                message.push_str(
                    "; a project from a file other than devlanes.yaml is known once `start` or `status` names it with --file",
                );
            }
            // A unit selector that is a lane's number or name (`stop 1`).
            let lane = text(data, "names_lane");
            if !lane.is_empty() {
                message.push_str(&format!("; {name} is lane {lane}"));
            }
            if !away.is_empty() {
                return (message, Some(Hint::command(["remote", "ls"])));
            }
            (message, Some(Hint::command(["lane", "ls"])))
        }
        "ambiguous" => (
            format!(
                "{} matches more than one lane: {}",
                reference(),
                candidates(data)
            ),
            list(data, "candidates")
                .first()
                .and_then(Value::as_str)
                .map(|first| Hint::command(["status", first])),
        ),
        // `-p` from outside the project, for a command that never guesses its lane.
        "lane_required" => {
            let project = text(data, "project");
            let mut message = format!("{project} has no lane at this directory; name one with --lane");
            if !list(data, "candidates").is_empty() {
                message.push_str(&format!(" ({})", candidates(data)));
            }
            (
                message,
                Some(Hint::command(["lane", "ls", "-p", project.as_str()])),
            )
        }
        // No rerun with `-p <first>`: following it would repeat the arbitrary pick.
        "project_ambiguous" => (
            format!(
                "{} holds several projects registered here ({}); run the command in a project's folder or name one with -p",
                field(data, "path"),
                candidates(data)
            ),
            Some(Hint::command(["lane", "ls"])),
        ),
        "invalid_reference" => {
            let mut message = format!("invalid reference {}", reference());
            // Why it is refused, such as a `lane new --name` of main or lane<N>.
            let why = text(data, "message");
            if !why.is_empty() {
                message.push_str(&format!(": {why}"));
            }
            (message, Some(Hint::command(["lane", "ls"])))
        }
        "confirmation_required" => {
            let flag = data
                .get("flag")
                .and_then(Value::as_str)
                .unwrap_or("--yes")
                .to_owned();
            let what = if let Some(prompt) = data.get("prompt").and_then(Value::as_str) {
                format!("task {} asks: {}", text(data, "task"), super::clean(prompt))
            } else if let Some(running) = data.get("lanes_running").and_then(Value::as_array) {
                let names: Vec<String> = running.iter().map(display_value).collect();
                format!("shared infra serves running lanes {}", names.join(", "))
            } else if let Some(lanes) = data
                .get("lanes")
                .and_then(Value::as_array)
                .filter(|lanes| !lanes.is_empty())
            {
                // `lane gc`: the lanes whose worktree is gone.
                let names: Vec<String> = lanes.iter().map(display_value).collect();
                format!("this removes lanes {} and their data", names.join(", "))
            } else if let Some(processes) = int(data, "processes") {
                match processes {
                    1 => "this stops 1 running process".into(),
                    n => format!("this stops {n} running processes"),
                }
            } else if !text(data, "lane").is_empty() {
                format!("this removes lane {} and its data", text(data, "lane"))
            } else {
                "this needs confirmation".into()
            };
            (format!("{what}; rerun with {flag}"), None)
        }
        "terminal_required" => {
            let what = if data.get("task").is_some() {
                format!("task {} is interactive", text(data, "task"))
            } else if data.get("reason").is_some() {
                text(data, "reason")
            } else {
                "this command needs an interactive terminal".into()
            };
            let command = text(data, "command");
            (
                format!("{what}; run it from a terminal"),
                (!command.is_empty()).then_some(Hint(command)),
            )
        }
        "daemon_outdated" => (
            format!(
                "the running daemon ({}) predates {}",
                field(data, "version"),
                field(data, "needs")
            ),
            Some(Hint::command(["daemon", "restart"])),
        ),
        "project_name_taken" => (
            format!(
                "project {} is already used by {}; set another project: in this file",
                field(data, "project"),
                field(data, "other")
            ),
            None,
        ),
        "duplicate_project_name" => (
            format!(
                "{} and {} both name project {}; change project: in one of them",
                field(data, "file"),
                field(data, "other"),
                field(data, "project")
            ),
            None,
        ),
        // The lane's worktree checked out a file that declares another project.
        "config_names_other_project" => (
            match text(data, "lane") {
                lane if lane.is_empty() => format!(
                    "the project file now names project {}",
                    field(data, "project")
                ),
                lane => format!(
                    "{lane}'s project file now names project {}",
                    field(data, "project")
                ),
            },
            Some(Hint::command(["lane", "gc", "--yes"])),
        ),
        "port_in_use" => (
            format!(
                "port {} is taken by pid {}",
                field(data, "port"),
                field(data, "pid")
            ),
            None,
        ),
        "port_in_use_by_lane" => (
            format!(
                "port {} is taken by {}:{}",
                field(data, "port"),
                field(data, "lane"),
                field(data, "unit")
            ),
            Some(Hint::command(["stop", &target(data)])),
        ),
        "needs_env" => (
            "the daemon restarted and lost this lane's shell environment".into(),
            Some(match data.get("lane").and_then(Value::as_str) {
                Some(lane) => Hint::command(["start", "--lane", lane]),
                None => Hint::command(["lane", "resume"]),
            }),
        ),
        "docker_unavailable" => (
            "Docker isn't running or can't be reached".into(),
            Some(Hint::command(["doctor"])),
        ),
        // `exec` or the lane's `env` with a value that reads a container whose
        // state Docker did not give in time.
        "infra_unknown" => (
            format!(
                "{}, and Docker did not answer in time",
                list(data, "keys")
                    .iter()
                    .map(|key| format!("{} needs infra {}", text(key, "key"), text(key, "infra")))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Some(Hint::command(["doctor"])),
        ),
        // `daemon install` inside WSL, before it writes a systemd unit.
        "wsl_systemd_off" => (
            "systemd is not running in this WSL distro, so it cannot start the daemon".into(),
            Some(Hint(format!(
                "set systemd=true under [boot] in /etc/wsl.conf, {WSL_RESTART}"
            ))),
        ),
        // A task or exec command still running at the deadline: no readiness problem.
        "timeout" if text(data, "state") == "running" && !text(data, "unit").is_empty() => (
            format!(
                "{} is still running after {}",
                target(data),
                super::duration(data.get("timeout_ms").and_then(Value::as_u64).unwrap_or(0))
            ),
            logs_hint(data),
        ),
        "timeout" => (
            match target(data) {
                found if !found.is_empty() => format!("timed out waiting for {found}"),
                _ if data.get("task").is_some() => {
                    format!("task {} timed out", text(data, "task"))
                }
                _ => "timed out".into(),
            },
            Some(match target(data) {
                found if !found.is_empty() => Hint::command(["debug", "why", &found]),
                _ => Hint::command(["status"]),
            }),
        ),
        "not_supported_yet" => {
            let feature = data
                .get("feature")
                .or_else(|| data.get("milestone"))
                .map(display_value)
                .unwrap_or_else(|| "this".into());
            (format!("{feature} is not supported yet"), None)
        }
        code if is_gui_command_error(code) => gui_command_error(code, data),
        "config_error" => config_error(data),
        // 0.12.0 daemons send `lane_env_unresolved` for the lane env.
        "unresolved_value" | "lane_env_unresolved" => (unresolved_value(data), None),
        // `config get|set|unset` with a key the user config does not have.
        "unknown_setting" => (
            text(data, "message"),
            Some(Hint::command(["config", "get"])),
        ),
        // `config set|unset` refused the edit; the file is unchanged.
        "invalid_setting" => (
            match text(data, "file") {
                file if file.is_empty() => text(data, "message"),
                file => format!("{file} was not changed: {}", text(data, "message")),
            },
            None,
        ),
        "no_config" => no_config(data),
        // A read in a project nobody started (or one `lane clean` forgot).
        "project_not_started" => (
            match text(data, "project") {
                project if project.is_empty() => "this project has not been started here".into(),
                project => format!("{project} has not been started here"),
            },
            Some(Hint::command(["start"])),
        ),
        "units_required" => (
            "name at least one unit".into(),
            Some(match data.get("lane").and_then(Value::as_str) {
                Some(lane) => Hint::command(["status", lane]),
                None => Hint::command(["status"]),
            }),
        ),
        // `with -- COMMAND` could not start the command (127, like a shell).
        "spawn_failed" if data.get("program").is_some() && data.get("unit").is_none() => (
            format!(
                "cannot run {}: {}",
                field(data, "program"),
                text(data, "message")
            ),
            None,
        ),
        // The unit alone: start summaries list it under its lane already.
        "spawn_failed" => (
            format!(
                "{} couldn't start: {}",
                text(data, "unit"),
                spawn_cause(data)
            ),
            spawn_hint(data).or_else(|| logs_hint(data)),
        ),
        // The unit alone, as for `spawn_failed`.
        "gui_host_missing" | "gui_unavailable" | "gui_host_failed" => {
            let (cause, hint) = gui_cause(&error.code, data);
            (
                format!("{} couldn't start: {cause}", text(data, "unit")),
                hint,
            )
        }
        "unit_failed" => (format!("{} failed", target(data)), logs_hint(data)),
        "ready_timeout" => (
            match target(data) {
                // Without a target it sits on the unit's own row.
                found if found.is_empty() => format!("wasn't ready in time{}", last_answer(data)),
                found => format!("{found} wasn't ready in time{}", last_answer(data)),
            },
            status_hint(data).or_else(|| logs_hint(data)),
        ),
        "ready_log_failed" => (
            match target(data) {
                found if found.is_empty() => {
                    format!("its {}, so ready.log cannot match", log_failure(data))
                }
                found => format!(
                    "{found}'s {}, so its ready.log check cannot match",
                    log_failure(data)
                ),
            },
            Some(Hint::command(["daemon", "logs"])),
        ),
        "queued" => (
            queued(data),
            Some(Hint::command(["start", "--all-at-once"])),
        ),
        "exited" => (
            match int(data, "code") {
                Some(code) => format!("exited with code {code}"),
                None => match int(data, "signal") {
                    Some(signal) => format!("killed by signal {signal}"),
                    None => "exited".into(),
                },
            },
            logs_hint(data),
        ),
        "task_timeout" => (task_timeout(data), logs_hint(data)),
        "git_failed" => (format!("git failed: {}", text(data, "message")), None),
        "unsupported" | "unsupported_method" => (
            format!(
                "the daemon is too old for {}; upgrade and restart it",
                field(data, "method")
            ),
            None,
        ),
        "start_cancelled" => (
            format!(
                "the start of {} was cancelled by a stop, clean or reset of the lane",
                field(data, "lane")
            ),
            data.get("lane")
                .and_then(Value::as_str)
                .map(|lane| Hint::command(["status", lane])),
        ),
        // `{lane, units}` from `lane clean`; a start phase skipped for this reason
        // carries no data.
        "lane_running" => {
            let units: Vec<String> = list(data, "units").iter().map(display_value).collect();
            match data.get("lane").and_then(Value::as_str) {
                Some(lane) if !units.is_empty() => (
                    format!(
                        "{} still runs {}; stop the lane, then retry",
                        super::clean(lane),
                        units.join(", ")
                    ),
                    Some(Hint::command(["stop", "--lane", lane])),
                ),
                _ => ("the lane is already running".into(), None),
            }
        }
        // `with --profile` on a running lane whose profiles give units other settings.
        "profile_not_applied" => {
            let lane = text(data, "lane");
            let names = |key: &str| {
                let names: Vec<String> = list(data, key)
                    .iter()
                    .filter_map(Value::as_str)
                    .map(super::clean)
                    .collect();
                match names.as_slice() {
                    [] => "no profile".to_owned(),
                    [one] => format!("profile {one}"),
                    many => format!("profiles {}", many.join(", ")),
                }
            };
            let fields: Vec<String> = list(data, "fields")
                .iter()
                .filter_map(Value::as_str)
                .map(super::clean)
                .collect();
            (
                format!(
                    "{} runs {}, whose settings differ from {} ({}); stop the lane first, run \
                     devlanes with in another worktree, or name the services",
                    super::clean(&lane),
                    names("lane_profiles"),
                    names("profiles"),
                    fields.join(", "),
                ),
                (!lane.is_empty()).then(|| Hint::command(["stop", "--lane", lane.as_str()])),
            )
        }
        // `debug freeze` refusals, each `{lane}`; keep_awake, running tasks and
        // orphans add `units`.
        "lane_not_running" => {
            let lane = text(data, "lane");
            (
                format!("{} has no running service to freeze", or_this_lane(&lane)),
                Some(lane_command(["status"], &lane)),
            )
        }
        "lane_busy" => (
            format!(
                "{} is starting, stopping or running a task; retry when it is done",
                or_this_lane(&text(data, "lane"))
            ),
            Some(lane_command(["status"], &text(data, "lane"))),
        ),
        "lane_runs_task" => {
            let lane = text(data, "lane");
            let units: Vec<String> = list(data, "units").iter().map(display_value).collect();
            (
                format!(
                    "{} runs {}; a running task or exec unit keeps a lane awake",
                    or_this_lane(&lane),
                    if units.is_empty() {
                        "a task".to_owned()
                    } else {
                        units.join(", ")
                    }
                ),
                Some(lane_command(["status"], &lane)),
            )
        }
        "lane_keep_awake" => {
            let units: Vec<String> = list(data, "units").iter().map(display_value).collect();
            // `services` names the config entries behind replicas; older
            // daemons send only `units`.
            let services: Vec<String> = list(data, "services").iter().map(display_value).collect();
            let keys: Vec<String> = if services.is_empty() { &units } else { &services }
                .iter()
                .map(|name| format!("services.{name}.keep_awake"))
                .collect();
            let lane = or_this_lane(&text(data, "lane"));
            (
                if units.is_empty() {
                    format!("{lane} runs a service with keep_awake, so it stays awake")
                } else {
                    format!(
                        "{lane} runs keep_awake services ({}), so it stays awake",
                        units.join(", ")
                    )
                },
                // The key can come from devlanes.local.yaml, a template or an
                // expression, so the hint names the setting, not a file.
                Some(Hint(if keys.is_empty() {
                    "set services.<name>.keep_awake to false in the project config to let it freeze".into()
                } else {
                    format!(
                        "set {} to false in the project config to let it freeze",
                        keys.join(" and ")
                    )
                })),
            )
        }
        "lane_has_orphans" => {
            let lane = text(data, "lane");
            let units: Vec<String> = list(data, "units").iter().map(display_value).collect();
            (
                format!(
                    "{} has units left running by a previous daemon{}; they are not supervised, so the lane is not frozen",
                    or_this_lane(&lane),
                    if units.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", units.join(", "))
                    }
                ),
                Some(if units.is_empty() {
                    lane_command(["status"], &lane)
                } else {
                    let mut args = vec!["stop".to_owned()];
                    args.extend(units);
                    lane_command(args, &lane)
                }),
            )
        }
        // A runner refused to change a process. Going idle is undone, so the
        // lane runs normally; a failed thaw (`normal`) leaves it idle and retries.
        "idle_failed" | "thaw_failed" => {
            let message = match text(data, "message") {
                message if message.is_empty() => String::new(),
                message => format!(": {message}"),
            };
            let lane = or_this_lane(&text(data, "lane"));
            let level = text(data, "level");
            if error.code == "thaw_failed" || level == "normal" {
                (
                    format!("{lane} could not be thawed{message}; it stays idle and devlanes retries"),
                    None,
                )
            } else {
                let level = if level.is_empty() { "frozen".into() } else { level };
                (
                    format!("{lane} could not be {level}{message}; it runs normally"),
                    None,
                )
            }
        }
        "throttle_unsupported" => (
            "this system cannot throttle processes; idle lanes are frozen after lanes.freeze_after instead".into(),
            None,
        ),
        "daemon_stopping" => (
            "the daemon is shutting down; retry once it has stopped, or start a new one now".into(),
            Some(Hint::command(["daemon", "restart"])),
        ),
        "external_unit" => {
            let (name, lane) = (text(data, "unit"), text(data, "lane"));
            (
                format!("{lane}:{name} is an infra.external port that devlanes does not run"),
                Some(Hint::command(["url", "print", &format!("{lane}:{name}")])),
            )
        }
        "name_taken" if text(data, "kind") == "lane" => (
            format!(
                "{} already names {}; give lane new another --name",
                text(data, "name"),
                text(data, "lane")
            ),
            Some(Hint::command(["lane", "ls"])),
        ),
        "name_taken" if text(data, "kind") == devlanes_proto::EXTERNAL_KIND => (
            format!(
                "{} is already an infra.external port of {}, so give exec another --name",
                text(data, "name"),
                text(data, "lane")
            ),
            None,
        ),
        "name_taken" => {
            let (name, lane) = (text(data, "name"), text(data, "lane"));
            let kind = match text(data, "kind").as_str() {
                "task" => "task",
                _ => "service",
            };
            (
                format!(
                    "{name} is a configured {kind} of {lane}; give exec another --name, or run the configured {kind}"
                ),
                Some(if kind == "task" {
                    Hint::command(["run", name.as_str(), "--lane", lane.as_str()])
                } else {
                    Hint::command(["start", &format!("{lane}:{name}")])
                }),
            )
        }
        "response_too_large" => (
            format!(
                "the answer is larger than the {} MiB message limit; ask for less: a smaller --tail or --budget, or one unit at a time",
                int(data, "limit_bytes").map_or(16, |bytes| bytes / (1024 * 1024))
            ),
            None,
        ),
        "client_disconnected" => (
            "the connection to the daemon closed before the answer arrived".into(),
            None,
        ),
        "unknown_method" => (
            "the running daemon is older and does not know this command".into(),
            Some(Hint::command(["daemon", "restart"])),
        ),
        "incompatible" | "protocol_mismatch" => (
            protocol_mismatch(data),
            Some(Hint::command(["daemon", "restart"])),
        ),
        // The daemon's own message names the unit and pid; the hint stops it.
        "unit_orphaned" => {
            let (lane, unit) = (text(data, "lane"), text(data, "unit"));
            (
                match data.get("message").and_then(Value::as_str) {
                    Some(message) => super::clean(message),
                    None => match int(data, "pid") {
                        Some(pid) => format!(
                            "{} is still running from a previous daemon (pid {pid}); start does not take it over",
                            target(data)
                        ),
                        None => format!(
                            "{} is still running from a previous daemon; start does not take it over",
                            target(data)
                        ),
                    },
                },
                // The daemon's `command` is the exact stop for this orphan.
                match data.get("command").and_then(Value::as_str) {
                    Some(command) => Some(Hint(super::clean(command))),
                    None => (!unit.is_empty() && !lane.is_empty())
                        .then(|| Hint::command(["stop", unit.as_str(), "--lane", lane.as_str()])),
                },
            )
        }
        "interrupted" => (
            format!(
                "interrupted by {}; stopping what this run started",
                field(data, "signal")
            ),
            None,
        ),
        "daemon_sandboxed" => (
            // The agent skill tells agents to look for this phrase.
            format!(
                "auto-spawn refused in sandbox ({}); run devlanes daemon install outside the sandbox, then retry",
                super::clean(&text(data, "message"))
            ),
            // Installed as a service, the daemon runs outside the sandbox.
            Some(Hint::command(["daemon", "install"])),
        ),
        "daemon_still_running" => (
            format!(
                "the old daemon (pid {}) was still running after {}s",
                field(data, "pid"),
                field(data, "waited_s")
            ),
            Some(Hint::command(["daemon", "status"])),
        ),
        "daemon_unreachable" => (
            match data.get("message").and_then(Value::as_str) {
                Some(message) => format!("daemon is unreachable: {}", super::clean(message)),
                None => "daemon is unreachable".into(),
            },
            Some(Hint::command(["daemon", "install"])),
        ),
        // `{step?, log, waited_s}`: a spawned daemon stopped reporting startup
        // steps; no step means it reported none since it was launched.
        "daemon_start_stalled" => {
            let waited = int(data, "waited_s").unwrap_or(30);
            (
                match data.get("step").and_then(Value::as_str) {
                    Some(step) => format!(
                        "the daemon has not finished starting: step \"{}\" made no progress for {waited}s",
                        super::clean(step)
                    ),
                    None => {
                        format!("the daemon reported nothing for {waited}s after it was launched")
                    }
                },
                Some(Hint::command(["daemon", "logs"])),
            )
        }
        // The daemon's message already names the command; the hint carries it instead.
        "helper_revision_outdated" => (
            helper_outdated(data.get("helper").unwrap_or(data)),
            Some(Hint::command(["setup"])),
        ),
        "helper_missing"
        | "sudo_denied"
        | "helper_outdated"
        | "helper_source_missing"
        | "helper_source_rejected"
        | "sudo_rule_inactive"
        | "hosts_unsafe_directory" => (
            data.get("message")
                .and_then(Value::as_str)
                .map(super::clean)
                .unwrap_or_else(|| error.code.replace('_', " ")),
            Some(Hint::command(["setup"])),
        ),
        code => more_errors(code, data).unwrap_or_else(|| {
            (
                match data.get("message").and_then(Value::as_str) {
                    Some(message) => {
                        format!("{}: {}", super::clean(code), super::clean(message))
                    }
                    None if data.is_null() || *data == json!({}) => super::clean(code),
                    None => format!("{}: {}", super::clean(code), compact_fields(data)),
                },
                None,
            )
        }),
    }
}

/// Where to find a minimal `devlanes.yaml` to start from.
pub(crate) const EXAMPLE_CONFIG: &str = devlanes_version::MINIMAL_CONFIG_URL;

/// `no_config` (`{path, searched_to}`; older daemons send `{lane}`): where the
/// search looked, and an example to create the file from. Never `config check`,
/// which fails the same way. `primary: true`: neither the primary worktree nor
/// this lane has the file; point to a worktree that has it.
fn no_config(data: &Value) -> (String, Option<Hint>) {
    let path = text(data, "path");
    if data.get("primary").and_then(Value::as_bool) == Some(true) {
        return (
            format!("the primary worktree ({path}) has no devlanes.yaml for this project"),
            Some(Hint(format!(
                "run {} in a worktree whose project file loads",
                Hint::command(["infra", "down"]).0
            ))),
        );
    }
    let root = text(data, "searched_to");
    let message = match (path.is_empty(), root.is_empty()) {
        (false, false) => {
            format!("no devlanes.yaml in {path} or its parents (searched up to {root})")
        }
        (false, true) => format!("no devlanes.yaml in {path} or its parents"),
        _ if !text(data, "lane").is_empty() => {
            format!("lane {} has no devlanes.yaml", text(data, "lane"))
        }
        _ => "no devlanes.yaml in this directory or its parents".into(),
    };
    let place = if root.is_empty() {
        "the repository root".to_owned()
    } else {
        root
    };
    (
        message,
        Some(Hint(format!(
            "create devlanes.yaml in {place} (a minimal one: {EXAMPLE_CONFIG}), or name another project file with --file"
        ))),
    )
}

/// The closest of `candidates` to `name` by edit distance, when it is close enough
/// to be a typo (at most a third of the name's length, and at least 1).
fn did_you_mean<'a>(name: &str, candidates: &'a [Value]) -> Option<&'a str> {
    let limit = (name.chars().count() / 3).max(1);
    candidates
        .iter()
        .filter_map(Value::as_str)
        .map(|candidate| (edit_distance(name, candidate), candidate))
        .filter(|(distance, _)| *distance <= limit)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate)
}

/// Levenshtein distance over characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, left) in a.chars().enumerate() {
        let mut current = vec![i + 1];
        for (j, right) in b.iter().enumerate() {
            let cost = usize::from(left != *right);
            current.push(
                (previous[j] + cost)
                    .min(previous[j + 1] + 1)
                    .min(current[j] + 1),
            );
        }
        previous = current;
    }
    previous[b.len()]
}

/// Lane and unit codes beyond the common ones in [`error_message`]; `None` for a
/// code without wording. Every code the daemon sends has an arm here or there
/// (`tests/it/codes.rs` checks the daemon's sources).
fn more_errors(code: &str, data: &Value) -> Option<(String, Option<Hint>)> {
    let lane = text(data, "lane");
    let message = data
        .get("message")
        .and_then(Value::as_str)
        .map(super::clean);
    let with_message = |text: String| match &message {
        Some(message) => format!("{text}: {message}"),
        None => text,
    };
    let names = |key: &str| -> String {
        list(data, key)
            .iter()
            .map(display_value)
            .collect::<Vec<_>>()
            .join(", ")
    };
    Some(match code {
        "port_error" => {
            let unit = target(data);
            let line = match data.get("port").filter(|port| !port.is_null()) {
                Some(port) => format!(
                    "{unit} needs port {}, which this lane's port block lacks since the config changed",
                    display_value(port)
                ),
                None => with_message(format!("ports for {unit} could not be assigned")),
            };
            // The holder named by the data is what to stop.
            let hint = match (int(data, "pid"), text(data, "holder_lane")) {
                (Some(pid), _) => Some(Hint(format!("stop process {pid}, then retry"))),
                (None, holder) if !holder.is_empty() => {
                    Some(Hint::command(["stop", "--lane", holder.as_str()]))
                }
                _ if !lane.is_empty() => Some(Hint::command(["stop", "--lane", lane.as_str()])),
                _ => Some(Hint::command(["debug", "errors"])),
            };
            (line, hint)
        }
        "unit_running" => {
            let unit = target(data);
            (
                format!("{unit} is already running; stop it first, or restart it"),
                Some(Hint::command(["restart", unit.as_str()])),
            )
        }
        "unknown_profile" => {
            let profile = text(data, "profile");
            let options = list(data, "candidates");
            match did_you_mean(&profile, options) {
                Some(guess) => (
                    format!(
                        "no profile {profile}; did you mean {}?",
                        super::clean(guess)
                    ),
                    Some(Hint::command(["start", "--profile", guess])),
                ),
                None => (
                    format!("no profile {profile}; profiles: {}", candidates(data)),
                    None,
                ),
            }
        }
        "worktree_missing" => (
            format!("the worktree {} no longer exists", field(data, "path")),
            Some(Hint::command(["lane", "gc"])),
        ),
        "task_failed" => {
            let task = text(data, "task");
            (
                match int(data, "exit_code") {
                    Some(code) => format!("task {task} failed with exit code {code}"),
                    None => format!("task {task} failed"),
                },
                (!task.is_empty()).then(|| {
                    if lane.is_empty() {
                        Hint::command(["logs", task.as_str(), "--tail", "200"])
                    } else {
                        Hint::logs(&lane, &task, 200)
                    }
                }),
            )
        }
        "setup_failed" => (
            format!("infra setup failed: {}", names("entries")),
            Some(Hint::command(["debug", "errors"])),
        ),
        "service_failed" => {
            let units = names("units");
            let first = list(data, "units")
                .first()
                .map(display_value)
                .unwrap_or_default();
            (
                if units.is_empty() {
                    "a service failed".into()
                } else {
                    format!("{units} failed")
                },
                (!first.is_empty()).then(|| {
                    if lane.is_empty() {
                        Hint::command(["logs", first.as_str(), "--tail", "200"])
                    } else {
                        Hint::logs(&lane, &first, 200)
                    }
                }),
            )
        }
        "phase_failed" => {
            let inner = data
                .get("error")
                .and_then(|inner| {
                    // The inner error's hints need the lane the phase ran in.
                    let mut inner_data = inner.get("data").cloned().unwrap_or(json!({}));
                    if let Some(map) = inner_data.as_object_mut()
                        && !lane.is_empty()
                    {
                        map.entry("lane").or_insert_with(|| json!(lane));
                    }
                    Some(RpcError::new(inner.get("code")?.as_str()?, inner_data, 1))
                })
                .map(|inner| error_message(&inner));
            let phase = field(data, "phase");
            match inner {
                Some((why, hint)) => (format!("the {phase} phase failed: {why}"), hint),
                None => (format!("the {phase} phase failed"), None),
            }
        }
        "start_failed" => {
            let units = names("units");
            (
                if units.is_empty() {
                    format!("{} did not become ready", field(data, "lane"))
                } else {
                    format!("{} did not become ready: {units}", field(data, "lane"))
                },
                (!lane.is_empty()).then(|| Hint::command(["status", lane.as_str()])),
            )
        }
        "pool_exhausted" => (
            format!(
                "the port pool has no free block of {} ports for another lane",
                field(data, "block_size")
            ),
            Some(Hint::command(["lane", "gc"])),
        ),
        "block_too_small" => (
            format!(
                "the lane's port block of {} ports cannot hold every port the config asks for; raise lanes.block_size in devlanes.yaml",
                field(data, "block_size")
            ),
            None,
        ),
        "port_block_conflict" => (
            "another lane took the same port block at the same moment; retry".into(),
            None,
        ),
        "port_allocation_failed" => (
            with_message("ports could not be allocated".into()),
            Some(Hint::command(["doctor"])),
        ),
        "mixed_lanes" => {
            let units = names("units");
            let lanes = names("lanes");
            // `bare_lane` is there when some units name no lane: the lane they went
            // to, or null for none. Older daemons send neither field.
            let line = match data.get("bare_lane") {
                Some(Value::String(bare)) => format!(
                    "{units} belong to different lanes ({lanes}): units without a lane prefix are in {}; prefix each unit with its lane or use --lane",
                    super::clean(bare)
                ),
                Some(_) if lanes.is_empty() => format!(
                    "{units} belong to different lanes: units without a lane prefix have no lane here; prefix each unit with its lane or use --lane"
                ),
                Some(_) => format!(
                    "{units} belong to different lanes ({lanes}): units without a lane prefix have no lane here; prefix each unit with its lane or use --lane"
                ),
                None if lanes.is_empty() => {
                    format!("{units} belong to different lanes; name units of one lane per command")
                }
                None => format!(
                    "{units} belong to different lanes ({lanes}); name units of one lane per command"
                ),
            };
            (line, None)
        }
        "not_running" => {
            let unit = target(data);
            (
                format!("{unit} is not running"),
                Some(Hint::command(["start", unit.as_str()])),
            )
        }
        "stop_timeout" => (
            format!(
                "{} did not report its exit after the stop; its process may still run",
                target(data)
            ),
            Some(Hint::command(["status"])),
        ),
        "host_not_connected" => {
            let host = text(data, "host");
            (
                format!("not connected to {host}"),
                Some(Hint::command(["remote", "connect", host.as_str()])),
            )
        }
        // `remote use` refusals.
        "box_unknown" => (
            format!("this machine knows no box called {}", field(data, "host")),
            Some(Hint::command(["remote", "ls"])),
        ),
        "lane_not_on_box" => (
            format!(
                "box {} has no lane {}",
                field(data, "host"),
                field(data, "lane")
            ),
            Some(Hint::command(["remote", "ls"])),
        ),
        // The commands in the order to run them.
        "local_lane_running" => {
            let (runs, stop) = local_hold(data, &text(data, "local_lane"));
            (
                format!(
                    "{runs}. {stop} Then run devlanes remote use {} {}.",
                    crate::shell_quote(&text(data, "host")),
                    crate::shell_quote(&text(data, "lane"))
                ),
                None,
            )
        }
        "local_lane_unknown" => {
            let lane = text(data, "lane");
            (
                format!("this machine has no lane {lane}"),
                Some(Hint(format!(
                    "devlanes remote use <box> {}",
                    crate::shell_quote(&lane)
                ))),
            )
        }
        // A box's own reason, such as connections being off there, starts
        // with "the box", which this names. It says what to do, so it gets
        // no hint.
        "remote_failed" => {
            let host = text(data, "host");
            let message = data
                .get("message")
                .and_then(Value::as_str)
                .map(super::clean)
                .and_then(|message| {
                    message
                        .strip_prefix("the box ")
                        .map(|rest| format!("box {host} {rest}"))
                });
            match message {
                Some(message) => (message, None),
                None => (
                    with_message(format!("remote {host}")),
                    Some(Hint::command(["remote", "ls"])),
                ),
            }
        }
        "connections_off" => {
            let invalid = data.get("invalid").and_then(Value::as_bool) == Some(true);
            (
                message.unwrap_or_else(|| "this machine does not accept connections".into()),
                Some(if invalid {
                    Hint::command(["doctor"])
                } else {
                    Hint::command(["config", "set", "remote.allow_connections", "true"])
                }),
            )
        }
        // A restored box whose command left the user config; the message
        // says what to do.
        "box_command_missing" => (text(data, "message"), Some(Hint::command(["remote", "ls"]))),
        "remote_needs_auth" => {
            let host = text(data, "host");
            (
                with_message(format!("box {host} needs you to sign in again")),
                Some(Hint::command(["remote", "connect", host.as_str()])),
            )
        }
        "remote_needs_pairing" => {
            let host = text(data, "host");
            // The box's reasons mostly start with "the box", which this names.
            let mut message = match data
                .get("message")
                .and_then(Value::as_str)
                .map(super::clean)
            {
                Some(message) => match message.strip_prefix("the box ") {
                    Some(rest) => format!("box {host} {rest}"),
                    None => format!("box {host}: {message}"),
                },
                None => format!("box {host} needs a new pairing code"),
            };
            // A time, so the wait is right when this is shown.
            if let Some(wait) = data.get("retry_at_ms").and_then(super::other::until) {
                message.push_str(&format!(". The box takes codes again in {wait}"));
            }
            (
                message,
                Some(Hint(format!(
                    "{} --code <code>",
                    Hint::command(["remote", "connect", host.as_str()]).0
                ))),
            )
        }
        "pairing_paused" => {
            let minutes = data
                .get("retry_after_ms")
                .and_then(Value::as_u64)
                .map_or(10, |ms| ms.div_ceil(60_000).max(1));
            (
                format!(
                    "pairing is paused for {} after 5 wrong codes",
                    super::plural(usize::try_from(minutes).unwrap_or(usize::MAX), "minute")
                ),
                None,
            )
        }
        // Tunnel-side answers of the box daemon, shown when someone calls
        // these methods by hand.
        "client_not_paired" => (
            "the client is not paired with this box".to_owned(),
            Some(Hint::command(["daemon", "clients"])),
        ),
        "client_revoked" => (
            "the client's pairing was revoked on this box".to_owned(),
            Some(Hint::command(["daemon", "clients"])),
        ),
        "pairing_refused" => (
            message.unwrap_or_else(|| "the box refused the pairing code".into()),
            Some(Hint::command(["daemon", "pair"])),
        ),
        "random_failed" => (
            with_message("this machine's random number source failed".into()),
            None,
        ),
        // `devlanes update` for an install it leaves to a person.
        "update_manual" => (
            format!(
                "devlanes cannot update this install ({}) itself",
                field(data, "method")
            ),
            Some(Hint(text(data, "command"))),
        ),
        // `{title, tail?, hint}`: a download, check or package manager failed.
        "update_failed" => {
            let mut message = text(data, "title");
            for line in text(data, "tail").lines() {
                message.push_str(&format!("\n  {}", super::clean(line)));
            }
            let hint = text(data, "hint");
            (message, (!hint.is_empty()).then_some(Hint(hint)))
        }
        "update_busy" => (
            "another devlanes update is running; retry once it is done".into(),
            None,
        ),
        code @ ("client_not_found" | "client_ambiguous") => {
            let client = text(data, "client");
            let ids: Vec<String> = list(data, "candidates")
                .iter()
                .map(|candidate| text(candidate, "id"))
                .collect();
            let unpaired = data.get("unpaired").and_then(Value::as_bool) == Some(true);
            let message = if code == "client_not_found" && unpaired {
                format!(
                    "{client} has no pairing to revoke because remote.require_pairing is false here"
                )
            } else if code == "client_not_found" {
                format!("no paired client is called {client}")
            } else {
                format!(
                    "{client} matches several paired clients, so give one of their ids: {}",
                    ids.join(", ")
                )
            };
            (message, Some(Hint::command(["daemon", "clients"])))
        }
        "client_identity" => {
            let path = text(data, "path");
            let file = if path.is_empty() {
                "client-id in the devlanes home".to_owned()
            } else {
                super::clean(&path)
            };
            (
                with_message(format!(
                    "cannot read or save this machine's client id in {file}"
                )),
                None,
            )
        }
        "script_error" => (
            match data.get("file").and_then(Value::as_str) {
                Some(file) => format!(
                    "{}: no script runner knows {}",
                    target(data),
                    super::clean(file)
                ),
                None => with_message(format!("{}: run_script", target(data))),
            },
            None,
        ),
        "contributor_failed" => (
            with_message(format!(
                "{} platform setup for {}",
                field(data, "contributor"),
                target(data)
            )),
            None,
        ),
        "launch_check_failed" => (with_message("the start was refused".into()), None),
        "prepared_file_outside_lane" => (
            format!(
                "a prepared file would be written outside the lane's worktree and data folder: {}",
                field(data, "path")
            ),
            None,
        ),
        "lane_data_unavailable" => (
            format!(
                "{} ({}); check its permissions or set lanes.data_dir in config.yaml",
                message.unwrap_or_else(|| "cannot create the lane data folder".into()),
                field(data, "path")
            ),
            None,
        ),
        "active_runs" => (
            message.unwrap_or_else(|| "runs are still recorded as running".into()),
            Some(Hint::command(["stop"])),
        ),
        "state_conflict" => (
            message.unwrap_or_else(|| "state.db already has a conflicting record".into()),
            Some(Hint::command(["status"])),
        ),
        "state_corrupt" => (
            message.unwrap_or_else(|| "state.db holds an unreadable value".into()),
            Some(Hint::command(["daemon", "reset-state", "--yes"])),
        ),
        "state_error" => (
            with_message("the state database failed".into()),
            Some(Hint::command(["daemon", "logs"])),
        ),
        "log_unavailable" => ("the unit's log cannot be read now; retry".into(), None),
        "unknown_stream" => ("the attached terminal is gone; attach again".into(), None),
        "bad_request" => (
            with_message("the daemon could not read the request".into()),
            Some(Hint::command(["daemon", "status"])),
        ),
        "no_url" => (
            match target(data) {
                unit if !unit.is_empty() => format!("{unit} has no URL"),
                _ => "this unit has no URL".into(),
            },
            Some(Hint::command(["url", "ls"])),
        ),
        "unsafe_home" => unsafe_home(data),
        // `{container, check, timeout_ms, http_path?, http_host?, expected_status?,
        // last_status?}`: an infra
        // container's ready check.
        "container_not_ready" => (
            format!(
                "container {} did not pass its {} check within {}{}",
                field(data, "container"),
                field(data, "check"),
                data.get("timeout_ms")
                    .and_then(Value::as_u64)
                    .map_or_else(|| "its timeout".into(), super::duration),
                last_answer(data)
            ),
            status_hint(data).or_else(|| Some(Hint::command(["infra", "status"]))),
        ),
        // A unit a `stop` or `restart` (`by`) took out of a running start.
        "cancelled_by_stop" => (
            format!(
                "taken out of the start by devlanes {}",
                match text(data, "by").as_str() {
                    "restart" => "restart",
                    _ => "stop",
                }
            ),
            None,
        ),
        "unassigned" => (
            match data.get("reason").and_then(Value::as_str) {
                Some("pool_exhausted") => format!(
                    "{} has no ports: the port pool is full",
                    field(data, "lane")
                ),
                Some("lanes_max") => format!(
                    "{} has no ports: lanes.max {} is reached",
                    field(data, "lane"),
                    field(data, "max")
                ),
                _ => format!("{} has no ports assigned", field(data, "lane")),
            },
            Some(Hint::command(["lane", "gc"])),
        ),
        "port_mirrored" => {
            let host = text(data, "host");
            (
                format!(
                    "port {} is mirrored from {host} for {}",
                    field(data, "port"),
                    field(data, "unit")
                ),
                Some(Hint::command(["remote", "disconnect", host.as_str()])),
            )
        }
        // Start phase skips (`! infra skipped: …`); `no_*` ones are not printed.
        "already_done" => ("already done".into(), None),
        "setup_only" => ("only setup was asked for".into(), None),
        "not_resolved" => ("the config could not be resolved".into(), None),
        "profile_disables_infra" => ("the selected profiles turn infra off".into(), None),
        "timed_out" => ("the start timed out".into(), None),
        "cancelled" => ("cancelled".into(), None),
        "no_infra" => ("no infra configured".into(), None),
        "no_setup" => ("no setup commands".into(), None),
        "no_tasks" => ("no tasks for this phase".into(), None),
        "no_services" => ("no services selected".into(), None),
        _ => return None,
    })
}

/// What runs of this machine's lane `lane` and how to stop it, from the
/// `holds`, `compose_project` and `containers` of `data`, as
/// `("acme@0 runs on this machine", "Stop it with devlanes stop --lane acme@0.")`.
/// The stop part is whole sentences, one per kind of command, each ending in
/// a period. The container commands stop only the lane's own containers, and
/// follow `devlanes stop` when processes run too, so one refusal is enough.
/// Without `holds`, from an older daemon, processes are meant.
pub(crate) fn local_hold(data: &Value, lane: &str) -> (String, String) {
    let shown = super::clean(lane);
    let processes = text(data, "holds") != "containers";
    let mut commands = Vec::new();
    let project = text(data, "compose_project");
    if !project.is_empty() {
        commands.push(format!(
            "docker compose -p {} stop",
            crate::shell_quote(&project)
        ));
    }
    let containers: Vec<String> = list(data, "containers")
        .iter()
        .filter_map(Value::as_str)
        .map(crate::shell_quote)
        .collect();
    if !containers.is_empty() {
        commands.push(format!("docker stop {}", containers.join(" ")));
    }
    let containers = commands.join(" and ");
    if !processes {
        return (
            format!("{shown}'s containers run on this machine"),
            format!("Stop them with {containers}."),
        );
    }
    let mut stop = format!(
        "Stop it with devlanes stop --lane {}.",
        crate::shell_quote(lane)
    );
    if !containers.is_empty() {
        stop.push_str(&format!(" Stop its containers with {containers}."));
    }
    (format!("{shown} runs on this machine"), stop)
}

/// A `remote.warning` event (`{host, code, lane?, unit?, hosts?, port?,
/// reason?, message?}`, which fields depending on the code) as one line. Codes
/// without their own wording show `message`.
pub(crate) fn remote_warning(code: &str, data: &Value) -> String {
    let host = field(data, "host");
    let hosts = list(data, "hosts")
        .iter()
        .map(display_value)
        .collect::<Vec<_>>()
        .join(", ");
    let other_box = text(data, "box");
    let lane = field(data, "lane");
    let winner_lane = field(data, "winner_lane");
    let switch = format!("devlanes remote use {host} {lane} switches");
    match code {
        "lane_skipped" if text(data, "cause") == "local_running" => {
            let (runs, stop) = local_hold(data, &text(data, "winner_lane"));
            format!(
                "{host}: lane {lane} is not mirrored because {runs}. {stop} Then run devlanes remote use {} {}.",
                crate::shell_quote(&text(data, "host")),
                crate::shell_quote(&text(data, "lane"))
            )
        }
        "lane_skipped" if !text(data, "cause").is_empty() && !other_box.is_empty() => format!(
            "{host}: lane {lane} is not mirrored because {other_box}'s {winner_lane} is in use. {switch}"
        ),
        "lane_skipped" if !text(data, "cause").is_empty() => format!(
            "{host}: lane {lane} is not mirrored because this machine's {winner_lane} is in use. {switch}"
        ),
        "lane_switched" => match data.get("to").and_then(Value::as_str) {
            Some(to) => format!("{lane} now comes from {}", super::clean(to)),
            None => format!("{lane} now comes from this machine"),
        },
        "choice_cleared" => {
            let local = field(data, "local_lane");
            let local = if local.is_empty() {
                lane.clone()
            } else {
                local
            };
            if text(data, "holds") == "containers" {
                format!(
                    "{host}: {local}'s containers run on this machine, so {host}'s {lane} is no longer mirrored or chosen. Stop them, then run devlanes remote use {} {} to switch back.",
                    crate::shell_quote(&text(data, "host")),
                    crate::shell_quote(&text(data, "lane"))
                )
            } else {
                format!(
                    "{host}: {local} started on this machine, so {host}'s {lane} is no longer mirrored or chosen."
                )
            }
        }
        // A daemon from before lane choices. A stopped lane keeps its
        // hostnames, so the hint names the clean.
        "lane_skipped" if !other_box.is_empty() => format!(
            "{host}: lane {} is not mirrored because box {other_box} already serves {hosts}. Run devlanes lane clean for that lane on {other_box}, or disconnect {other_box}",
            field(data, "lane")
        ),
        "lane_skipped" => {
            let lanes: Vec<String> = list(data, "local_lanes")
                .iter()
                .map(display_value)
                .collect();
            let (holders, clean) = match lanes.as_slice() {
                [] => (
                    "this machine already serves".to_owned(),
                    "<lane>".to_owned(),
                ),
                [one] => (
                    format!("lane {one} on this machine already serves"),
                    one.clone(),
                ),
                many => (
                    format!("lanes {} on this machine already serve", many.join(", ")),
                    "<lane>".to_owned(),
                ),
            };
            format!(
                "{host}: lane {} is not mirrored because {holders} {hosts}. Stopped lanes keep their hostnames, so run devlanes lane clean {clean} to free them",
                field(data, "lane")
            )
        }
        "hosts_skipped" => format!(
            "{host}: {hosts} are not mirrored; they are outside the hostnames this machine routes"
        ),
        "port_in_use" if !other_box.is_empty() => format!(
            "{host}: port {} is not mirrored because box {other_box} already mirrors it for {}",
            field(data, "port"),
            field(data, "held_by")
        ),
        "port_in_use" => format!(
            "{host}: port {} is busy here, so it is not mirrored",
            field(data, "port")
        ),
        "proxy_port_in_use" => format!(
            "{host}: this machine cannot use the box's HTTPS port {} ({}). Open its hostnames on port {}.",
            field(data, "port"),
            super::clean(&field(data, "holder")),
            field(data, "own_port")
        ),
        "ports_range_overlap" => format!(
            "{host}: the box's ports.range {} overlaps {}. Lanes that only one of them runs can get the same ports, and then only one is mirrored here. Give each box its own ports.range before such lanes get their ports.",
            field(data, "range"),
            list(data, "overlaps")
                .iter()
                .map(display_value)
                .collect::<Vec<_>>()
                .join(" and ")
        ),
        "open_failed" => {
            let unit = match target(data) {
                target if target.is_empty() => String::new(),
                target => format!(" of {target}"),
            };
            format!(
                "{host}: a connection to port {}{unit} failed because {}",
                field(data, "port"),
                super::clean(&field(data, "message"))
            )
        }
        other => match data.get("message").and_then(Value::as_str) {
            Some(message) => format!("{host}: {}", super::clean(message)),
            None => format!("{host}: {}", super::clean(other).replace('_', " ")),
        },
    }
}

/// Whether `code` has its own wording as an error, lane warning, remote
/// warning or `why` reason, rather than the generic `code: message` fallback.
pub(crate) fn has_wording(code: &str) -> bool {
    const PROBE: &str = "zz-probe";
    let data = json!({"message": PROBE});
    let (error, _) = error_message(&RpcError::new(code, data.clone(), 1));
    let fallback = format!("{code}: {PROBE}");
    // A `why` reason falls back to its code's words and the data's fields.
    let (unknown, _) = reason("zz_probe_code", &data, "lane", "unit");
    let fields = unknown.strip_prefix("zz probe code").unwrap_or_default();
    let (why, _) = reason(code, &data, "lane", "unit");
    error != fallback
        || lane_warning(code, &data) != PROBE
        || remote_warning(code, &data) != format!("unknown: {PROBE}")
        || why != format!("{}{fields}", code.replace('_', " "))
}

/// `unsafe_home` (`{path, problem, owner?, mode?, fix?}`): the daemon refuses a
/// state directory others could write; `mode` problems get `chmod 700`.
fn unsafe_home(data: &Value) -> (String, Option<Hint>) {
    let path = field(data, "path");
    let why = match text(data, "problem").as_str() {
        "mode" => match data.get("mode").filter(|mode| !mode.is_null()) {
            Some(mode) => format!("mode {} lets other users in", display_value(mode)),
            None => "other users can access it".into(),
        },
        "owner" => match data.get("owner").filter(|owner| !owner.is_null()) {
            Some(owner) => format!("it is owned by {}, not you", display_value(owner)),
            None => "another user owns it".into(),
        },
        "symlink" => "it is a symlink".into(),
        "reparse_point" => "it is a symlink or junction".into(),
        "acl" => "other accounts can access it".into(),
        "not_a_directory" => "it is not a directory".into(),
        _ => text(data, "message"),
    };
    let fix = data
        .get("fix")
        .and_then(Value::as_str)
        .map(|fix| Hint(super::clean(fix)))
        .or_else(|| {
            (text(data, "problem") == "mode")
                .then(|| Hint(format!("chmod 700 {}", crate::shell_quote(&path))))
        });
    (format!("devlanes refuses its home {path}: {why}"), fix)
}

/// A daemon of another protocol: what runs, and what restarting it costs.
fn protocol_mismatch(data: &Value) -> String {
    let cost = match int(data, "managed_processes").unwrap_or(0) {
        0 => String::new(),
        1 => "; restarting it stops its 1 managed process".into(),
        processes => format!("; restarting it stops its {processes} managed processes"),
    };
    let protocols = match (int(data, "protocol"), int(data, "client_protocol")) {
        (Some(daemon), Some(client)) => format!(" (protocol {daemon}, this CLI speaks {client})"),
        _ => String::new(),
    };
    format!(
        "the running daemon is devlanes {}{protocols} and cannot serve this CLI{cost}",
        field(data, "version")
    )
}

/// The hosts helper against this devlanes, from doctor's `hosts.helper`
/// (`{state, revision, required}`); without revisions, a general sentence.
pub(crate) fn helper_outdated(helper: &Value) -> String {
    match (
        int(helper, "revision"),
        int(helper, "required"),
        helper.get("state").and_then(Value::as_str),
    ) {
        (_, _, Some("missing")) => "the /etc/hosts helper is not installed".into(),
        (_, _, Some("unrunnable")) => "the installed /etc/hosts helper cannot run".into(),
        (_, _, Some("incompatible")) => {
            "the installed /etc/hosts helper speaks another protocol than this devlanes; /etc/hosts updates fail".into()
        }
        (Some(revision), Some(required), _) => format!(
            "the installed /etc/hosts helper is revision {revision}, devlanes needs {required}"
        ),
        _ => "the installed /etc/hosts helper is outdated".into(),
    }
}

/// A byte count field as `1.5 GiB`, `?` when absent.
fn memory(data: &Value, key: &str) -> String {
    data.get(key)
        .and_then(Value::as_u64)
        .map_or_else(|| "?".into(), super::bytes)
}

/// The `left_out` entries of an `exec` or `env` answer, one line each:
/// `DATABASE_URL left out: infra postgres is not up; devlanes infra up`, or
/// `DATABASE_URL left out: Docker is not running; devlanes doctor`.
pub(crate) fn left_out(data: &Value) -> Vec<String> {
    list(data, "left_out")
        .iter()
        .map(|entry| {
            let key = text(entry, "key");
            if text(entry, "reason") == "engine_not_running" {
                format!(
                    "{key} left out: Docker is not running; {}",
                    Hint::command(["doctor"]).0
                )
            } else {
                format!(
                    "{key} left out: infra {} is not up; {}",
                    text(entry, "infra"),
                    Hint::command(["infra", "up"]).0
                )
            }
        })
        .collect()
}

/// A lane warning (`StartResult.warnings`, `lane.warning`, doctor's `ca_warnings`)
/// as one line: `api.example.com is outside the CA's names; HTTPS will fail; try api.acme.test`.
pub(crate) fn lane_warning(code: &str, data: &Value) -> String {
    match code {
        "host_outside_ca" => {
            let mut line = format!(
                "{} is outside the CA's names; HTTPS will fail",
                field(data, "host")
            );
            if let Some(suggestion) = data.get("suggestion").and_then(Value::as_str) {
                line.push_str(&format!("; try {}", super::clean(suggestion)));
            }
            line
        }
        // The new block is allocated only when nothing in the lane runs, which a
        // reload arranges by restarting the whole lane.
        "ports_pending" => {
            let lane = text(data, "lane");
            if lane.is_empty() {
                "config changed ports; they apply at the next full start of the lane".into()
            } else {
                format!(
                    "config changed ports; {} restarts the lane with them",
                    Hint::command(["reload", "--lane", lane.as_str()]).0
                )
            }
        }
        "reload_restarted_lane" => "infra or ports changed, so the whole lane restarted".into(),
        "units_removed" => {
            let units: Vec<String> = list(data, "units").iter().map(display_value).collect();
            format!(
                "stopped {}, which the project file no longer has",
                units.join(", ")
            )
        }
        "exec_stopped" => {
            let units: Vec<String> = list(data, "units").iter().map(display_value).collect();
            let (noun, pronoun) = if units.len() == 1 {
                ("exec unit", "it")
            } else {
                ("exec units", "them")
            };
            format!(
                "stopped {noun} {}; run {pronoun} again with {}",
                units.join(", "),
                Hint::command(["exec"]).0
            )
        }
        // A result rather than advice: the start summary prints it as an ok line.
        "nothing_to_reload" => {
            let units: Vec<String> = list(data, "units").iter().map(display_value).collect();
            if units.is_empty() {
                format!(
                    "nothing to reload: {} matches its project file",
                    field(data, "lane")
                )
            } else {
                format!("nothing to reload for {}", units.join(", "))
            }
        }
        // `lane` keeps the hostname, `other` loses it.
        "host_conflict" => format!(
            "{} is routed by {} and {}; {} keeps it, so give one of them another hostname",
            field(data, "host"),
            field(data, "lane"),
            field(data, "other"),
            field(data, "lane")
        ),
        // The daemon's message says what is wrong with the name.
        "host_rejected" => {
            let mut line = format!("hostname {} is invalid", field(data, "host"));
            let (lane, unit) = (text(data, "lane"), text(data, "unit"));
            if !lane.is_empty() && !unit.is_empty() {
                line.push_str(&format!(" ({lane}:{unit})"));
            }
            match data.get("message").and_then(Value::as_str) {
                Some(message) => line.push_str(&format!(": {}", super::clean(message))),
                None => line.push_str("; the route is left out"),
            }
            line
        }
        "memory_baseline" => format!(
            "this lane's units peak at {} together, more than the {} available; starts may wait for memory",
            memory(data, "peak_memory_bytes"),
            memory(data, "available_memory_bytes")
        ),
        // A plain start restored only its own lane; these ran before the daemon stopped.
        // `others` counts other projects' lanes that `lane resume` starts too.
        "lanes_to_resume" => {
            let lanes: Vec<String> = data
                .get("lanes")
                .and_then(Value::as_array)
                .map(|lanes| lanes.iter().map(display_value).collect())
                .unwrap_or_default();
            let mut line = format!(
                "{} also ran before the daemon stopped; {} starts {}",
                lanes.join(", "),
                Hint::command(["lane", "resume"]).0,
                if lanes.len() == 1 { "it" } else { "them" }
            );
            match data.get("others").and_then(Value::as_u64).unwrap_or(0) {
                0 => {}
                1 => line.push_str(" and 1 lane of other projects"),
                others => line.push_str(&format!(" and {others} lanes of other projects")),
            }
            line
        }
        // A unit-less `stop --mine` covers the current project; these lanes are outside it.
        "mine_elsewhere" => {
            let lanes: Vec<String> = list(data, "lanes").iter().map(display_value).collect();
            let commands: Vec<String> = list(data, "projects")
                .iter()
                .map(|project| Hint::command(["-p", &display_value(project), "stop", "--mine"]).0)
                .collect();
            format!(
                "your units also run in {}; {} {}",
                lanes.join(", "),
                commands.join(", "),
                if commands.len() == 1 {
                    "stops them"
                } else {
                    "stop them"
                }
            )
        }
        // Inside WSL, `/mnt/<letter>` is the Windows drive `drive`.
        "windows_drive" => format!(
            "{} is on the Windows drive {}: {WINDOWS_DRIVE_COST}; move the repository to the Linux filesystem, for example ~/src",
            field(data, "path"),
            field(data, "drive")
        ),
        other => match data.get("message").and_then(Value::as_str) {
            Some(message) => super::clean(message),
            None => super::clean(other).replace('_', " "),
        },
    }
}

/// How one unit differs from what its config would start now: `run, env API_URL
/// changed since it started`, `removed from the project file` or `added to the
/// project file`. A change can come from `.env`, an overlay or a profile, so it
/// names no file.
pub(crate) fn unit_drift(drift: &UnitDrift) -> String {
    match drift.kind.as_str() {
        "changed" if drift.fields.is_empty() => "changed since it started".into(),
        "changed" => {
            let fields: Vec<String> = drift.fields.iter().map(|f| super::clean(f)).collect();
            format!("{} changed since it started", fields.join(", "))
        }
        "removed" => "removed from the project file".into(),
        "added" => "added to the project file".into(),
        other => super::clean(other).replace('_', " "),
    }
}

/// The lane's `config changed` note: what differs, counted, and the command that
/// applies it. Without drift (the file does not load) only `config changed`,
/// because a reload would refuse.
pub(crate) fn lane_drift(lane: &LaneSummary) -> String {
    let count = |kind: &str| {
        lane.units
            .iter()
            .filter(|unit| unit.drift.as_ref().is_some_and(|d| d.kind == kind))
            .count()
    };
    let mut parts: Vec<String> = ["changed", "removed", "added"]
        .into_iter()
        .filter_map(|kind| match count(kind) {
            0 => None,
            n => Some(format!("{n} {kind}")),
        })
        .collect();
    if lane.infra_changed {
        parts.push("infra changed".into());
    }
    if parts.is_empty() {
        return "config changed".into();
    }
    format!(
        "config changed: {}; {} applies it",
        parts.join(", "),
        Hint::command(["reload", "--lane", lane.reference.as_str()]).0
    )
}

/// How a change to WSL's own files takes effect, for fixes that edit them.
pub(crate) const WSL_RESTART: &str =
    "then run wsl.exe --shutdown from Windows and reopen the distro";

/// What a worktree on a Windows drive costs inside WSL, for the start
/// warning and `doctor`.
pub(crate) const WINDOWS_DRIVE_COST: &str =
    "file access is slow and file watching misses edits made from Windows";

/// What a running GUI service's host state means for its windows, when it is
/// not the usual one: its host exited, or this machine has none.
pub(crate) fn gui_note(gui: &devlanes_proto::GuiStatus) -> Option<String> {
    match gui.host.as_str() {
        devlanes_proto::GUI_HOST_EXITED => {
            Some("its GUI host exited, so its windows cannot be viewed until it restarts".into())
        }
        devlanes_proto::GUI_HOST_NONE => Some(match gui.hostless.as_deref() {
            Some(why) => gui_hostless(why),
            None => {
                "this machine has no GUI host, so its windows open on this machine's desktop".into()
            }
        }),
        _ => None,
    }
}

/// Why a machine with a GUI host runs a GUI service without one, by its
/// `GuiStatus::hostless` word.
pub(crate) fn gui_hostless(why: &str) -> String {
    let cause = hostless_cause(why);
    format!(
        "{cause}, so it runs without its GUI host: its windows open on this machine's desktop and cannot be viewed from another machine; devlanes doctor says what to do"
    )
}

/// The daemon's state behind a `GuiStatus::hostless` word, for the status
/// note and the `gui_no_host` error alike.
fn hostless_cause(why: &str) -> &'static str {
    match why {
        devlanes_proto::GUI_HOSTLESS_ELEVATED => "the daemon runs as administrator",
        devlanes_proto::GUI_HOSTLESS_NO_DESKTOP => {
            "the daemon runs outside the signed-in desktop session (as a service or over SSH)"
        }
        devlanes_proto::GUI_HOSTLESS_UNKNOWN => {
            "the daemon could not tell whether it runs as administrator or in the desktop session (its log has the error)"
        }
        _ => "the daemon cannot run its GUI host",
    }
}

/// What a running GUI host's missing codecs mean for its windows: a note per
/// codec, such as H.264 without OpenH264, after which viewers get the whole
/// pictures of `raw`, which every host has.
pub(crate) fn gui_codec_notes(gui: &devlanes_proto::GuiStatus) -> Vec<String> {
    gui.codecs
        .iter()
        .map(|problem| {
            let why = codec_problem(
                &problem.reason,
                problem.library.as_deref().unwrap_or_default(),
                problem.found.as_deref().unwrap_or_default(),
                problem.supported.as_deref().unwrap_or_default(),
            );
            format!(
                "its GUI host cannot encode {} ({why}), so its windows stream as whole pictures, which is slow over a network; devlanes doctor on the machine that runs it has the details",
                codec_name(&problem.codec)
            )
        })
        .collect()
}

/// A codec's name for people, such as `H.264` for `h264`.
pub(crate) fn codec_name(codec: &str) -> String {
    match codec {
        "h264" => "H.264".to_owned(),
        other => clean(other),
    }
}

/// Why a side of a codec is missing, from the facts `devlanes-gui` reports
/// (`reason`, the library, the version found and the ones devlanes uses).
pub(crate) fn codec_problem(reason: &str, library: &str, found: &str, supported: &str) -> String {
    let (library, found, supported) = (clean(library), clean(found), clean(supported));
    match reason {
        devlanes_proto::GUI_CODEC_MISSING_LIBRARY if !library.is_empty() => {
            format!("{library} is not installed")
        }
        devlanes_proto::GUI_CODEC_UNSUPPORTED_VERSION if !library.is_empty() => {
            format!("{library} {found} is installed, and devlanes uses {supported}")
        }
        devlanes_proto::GUI_CODEC_DECODER_TOO_OLD if !library.is_empty() => format!(
            "{library} {found} is installed, and devlanes decodes with {supported} only, since older versions have a security flaw in their decoder"
        ),
        devlanes_proto::GUI_CODEC_UNAVAILABLE => "the OS has none, or it did not start".to_owned(),
        // A reason from another devlanes-gui version; the detail, where
        // there is one, says more.
        _ => "devlanes-gui reports it unavailable".to_owned(),
    }
}

/// How to install OpenH264 with the package managers of the common Linux
/// distributions, for `doctor`, only where it is missing. Package names are
/// each distribution's own: Debian and Ubuntu name the library package after
/// its soname, which changes between releases; Fedora's package comes from
/// its `fedora-cisco-openh264` repository. devlanes ships glibc builds only,
/// so musl distributions are not listed.
pub(crate) const OPENH264_INSTALL: &str = "install it with the package manager: apt install libopenh264-8 (libopenh264-7 on Debian 12 and Ubuntu 24.04, libopenh264-6 on Ubuntu 22.04), dnf install openh264 (from Fedora's fedora-cisco-openh264 repository) or pacman -S openh264; then restart the GUI services. The versions in Debian 12 and Ubuntu 22.04 and 24.04 only encode; showing GUI windows on this machine needs OpenH264 2.6 or 2.7, as in Debian 13 and Ubuntu 26.04";

/// The Linux GUI host's packages per package manager: the install command,
/// the libraries `devlanes-gui` links (Pixman and xkbcommon with its keyboard
/// layouts), and Xwayland for X11 apps. `devlanes` itself needs none of them.
// Xwayland's packages bring the EGL library only as a recommendation, if at
// all, and Xwayland aborts without `libEGL.so.1` even with no GPU; the
// packages that hold it are libglvnd's: `libegl1` (Debian, Ubuntu),
// `libglvnd-egl` (Fedora), `libglvnd` (Arch).
const GUI_PACKAGES: [(&str, &str, &str); 3] = [
    (
        "apt install",
        "libpixman-1-0 libxkbcommon0 xkb-data",
        "xwayland libegl1",
    ),
    (
        "dnf install",
        "pixman libxkbcommon xkeyboard-config",
        "xorg-x11-server-Xwayland libglvnd-egl",
    ),
    (
        "pacman -S",
        "pixman libxkbcommon xkeyboard-config",
        "xorg-xwayland libglvnd",
    ),
];

/// How to install what `devlanes-gui` needs on Linux, Xwayland included.
pub(crate) fn gui_libraries_install() -> String {
    let lines: Vec<String> = GUI_PACKAGES
        .iter()
        .map(|(command, libraries, xwayland)| format!("{command} {libraries} {xwayland}"))
        .collect();
    format!(
        "install them with the package manager: {}; then restart the GUI services",
        lines.join(", ")
    )
}

/// Why `devlanes-gui codecs` gave doctor no codecs (`codecs_error`:
/// `{reason, message, exit_code, timeout_s}`), as the end of
/// `devlanes-gui codecs ...`.
pub(crate) fn codecs_probe(problem: &Value) -> String {
    match text(problem, "reason").as_str() {
        "not_started" => format!("did not start: {}", clean(&text(problem, "message"))),
        "timeout" => format!(
            "did not answer within {} seconds",
            field(problem, "timeout_s")
        ),
        "exited" => match int(problem, "exit_code") {
            Some(code) => format!("exited with code {code}"),
            None => "was killed by a signal".to_owned(),
        },
        "unreadable" => format!(
            "printed an answer devlanes cannot read: {}",
            clean(&text(problem, "message"))
        ),
        _ => "did not answer".to_owned(),
    }
}

/// How to bring the system's libraries up to date, for a `devlanes-gui`
/// built against newer ones than the system has.
pub(crate) const GUI_LIBRARIES_UPGRADE: &str = "upgrade the system's packages (apt upgrade, dnf upgrade or pacman -Syu); on a release too old for that, run GUI services on a newer one";

/// How to install the EGL library alone, as [`GUI_PACKAGES`] names it.
const EGL_INSTALL: &str = "apt install libegl1, dnf install libglvnd-egl, pacman -S libglvnd";

/// How to install Xwayland and the EGL library it needs, for X11 apps of
/// GUI services.
fn xwayland_install() -> String {
    let lines: Vec<String> = GUI_PACKAGES
        .iter()
        .map(|(command, _, xwayland)| format!("{command} {xwayland}"))
        .collect();
    lines.join(", ")
}

/// What a running GUI host's X11 fact means: why X11 apps will not start in
/// the service, and what helps.
pub(crate) fn gui_x11_note(gui: &devlanes_proto::GuiStatus) -> Option<String> {
    let x11 = gui.x11.as_ref()?;
    let detail = clean(&x11.detail);
    let why = match x11.reason.as_str() {
        "not_installed" => format!(
            "Xwayland is not installed on the machine that runs it; install it ({}), then restart the service",
            xwayland_install()
        ),
        "socket_dir_read_only" => {
            "/tmp/.X11-unix is read-only there, as on WSLg, so Xwayland cannot make its socket".to_owned()
        }
        "socket_dir_missing" => {
            "/tmp/.X11-unix is missing there; the system normally creates it at boot. Create it as root with mode 1777 (sudo install -d -m 1777 /tmp/.X11-unix), or install an X server package that does, then restart the service".to_owned()
        }
        "timeout" => {
            "Xwayland did not start within 10 seconds; the GUI host's log has Xwayland's own messages".to_owned()
        }
        // The detail is Xwayland's own first error when it had one, such as
        // a library it lacked.
        "exited" if detail.contains("libEGL") => format!(
            "Xwayland exited: {detail}. It needs the EGL library even without a GPU; install it ({EGL_INSTALL}), then restart the service"
        ),
        "exited" if !detail.is_empty() => {
            format!("Xwayland exited: {detail}. Restart the service once that is fixed")
        }
        "exited" => "Xwayland exited and could not be started again; the GUI host's log has its own messages. Restart the service".to_owned(),
        "wm_failed" => "Xwayland's window manager did not start; restart the service".to_owned(),
        _ => "devlanes-gui reports Xwayland unavailable".to_owned(),
    };
    Some(format!("X11 apps cannot start in it: {why}"))
}

/// Why auto-open's viewer of the GUI service `label` (`lane:unit`) did not
/// open its windows, and what opens them.
pub(crate) fn gui_viewer_note(gui: &devlanes_proto::GuiStatus, label: &str) -> Option<String> {
    let problem = gui.viewer.as_ref()?;
    let open = format!("devlanes gui open {label}");
    let why = match problem.reason.as_str() {
        "no_display" => format!(
            "the daemon has no display (DISPLAY and WAYLAND_DISPLAY were not set where it started); run {open} from a desktop terminal"
        ),
        "no_desktop_session" => format!(
            "the daemon runs outside the desktop session, such as over SSH or as a service; run {open} from a terminal on the desktop"
        ),
        "exited" => {
            let code = problem
                .exit_code
                .map(|code| format!(" with code {code}"))
                .unwrap_or_default();
            let log = problem
                .log
                .as_deref()
                .map(|log| format!("; its log {log} says why"))
                .unwrap_or_default();
            format!("the viewer ended at once{code}{log}; {open} tries again")
        }
        "not_started" => format!(
            "the viewer did not start ({}); {open} tries again",
            problem.message.as_deref().unwrap_or("no reason given")
        ),
        _ => format!("{open} opens them"),
    };
    Some(format!(
        "gui: its windows did not open by themselves: {why}"
    ))
}

/// For a GUI service whose host did not start, why (the end of `couldn't
/// start: ...`) and the command that helps, for the CLI and the TUI; `None`
/// for any other error.
pub fn gui_failure(code: &str, data: &Value) -> Option<(String, Option<String>)> {
    is_gui_failure(code).then(|| {
        let (cause, hint) = gui_cause(code, data);
        (cause, hint.map(|hint| hint.0))
    })
}

/// Whether `code` is a GUI service whose host did not start.
pub(crate) fn is_gui_failure(code: &str) -> bool {
    matches!(
        code,
        "gui_host_missing" | "gui_unavailable" | "gui_host_failed"
    )
}

/// The codes of `devlanes gui` failures, which the binary raises itself.
const GUI_COMMAND_ERRORS: &[&str] = &[
    "gui_not_gui_service",
    "gui_not_running",
    "gui_no_host",
    "gui_host_down",
    "gui_not_mirrored",
    "gui_unreachable",
    "gui_window_not_found",
    "gui_window_ambiguous",
    "gui_no_window",
    "gui_window_locked",
    "gui_failed",
    "gui_unknown_key",
    "gui_outside_window",
    "gui_size_too_large",
    "gui_off_in_daemon",
    "gui_bad_reference",
    "gui_write_failed",
    "gui_no_services",
    "gui_no_display",
    "gui_viewer_missing",
    "gui_viewer_failed",
    "gui_open_for_people",
];

/// Why a box's GUI port cannot be reached here, from `{port, state,
/// message}`: the mirror's own message when something holds the port, else
/// its state. For `gui ls` and the `gui_not_mirrored` error.
pub(crate) fn gui_unmirrored(mirror: &Value) -> String {
    let port = field(mirror, "port");
    let message = text(mirror, "message");
    if !message.is_empty() {
        return message;
    }
    // The mirror view's `state` words (`host.list`).
    match text(mirror, "state").as_str() {
        "local_lane" => format!("port {port} is in the port block of a lane of this machine"),
        "in_use" => format!("port {port} is in use on this machine"),
        "failed" => format!("port {port} could not be bound on this machine"),
        _ => format!("port {port} is not bound on this machine"),
    }
}

/// Whether `code` is a `devlanes gui` failure.
fn is_gui_command_error(code: &str) -> bool {
    GUI_COMMAND_ERRORS.contains(&code)
}

/// `1 "Editor", 2 "Settings"`: the windows of a `devlanes gui` error.
fn gui_windows(data: &Value) -> String {
    let windows: Vec<String> = list(data, "windows")
        .iter()
        .map(|window| match text(window, "title") {
            title if title.is_empty() => field(window, "id"),
            title => format!("{} {title:?}", field(window, "id")),
        })
        .collect();
    if windows.is_empty() {
        "none".into()
    } else {
        windows.join(", ")
    }
}

/// The message and hint of a `devlanes gui` failure. `data` has `lane` and
/// `unit` (and `box` for a box's lane) wherever a service was found.
fn gui_command_error(code: &str, data: &Value) -> (String, Option<Hint>) {
    let unit = target(data);
    let host = text(data, "box");
    let on_box = if host.is_empty() {
        String::new()
    } else {
        format!(" on box {host}")
    };
    let ls = || {
        let lane = text(data, "lane");
        if lane.is_empty() {
            Hint::command(["gui", "ls"])
        } else {
            Hint::command(["gui", "ls", "--lane", lane.as_str()])
        }
    };
    match code {
        "gui_not_gui_service" => {
            let services: Vec<String> = list(data, "services").iter().map(display_value).collect();
            let message = match (services.is_empty(), host.is_empty()) {
                (true, true) => format!("{unit} is not a GUI service, and its lane has none"),
                // A box without a GUI host (macOS, or a Windows daemon that
                // is elevated or outside the desktop session) lists no GUI
                // port for its `gui: true` services.
                (true, false) => format!(
                    "{} is not a GUI service of {}: its lane has none, or its box has no GUI host",
                    field(data, "unit"),
                    field(data, "lane")
                ),
                (false, _) => format!(
                    "{unit} is not a GUI service; GUI services there: {}",
                    services.join(", ")
                ),
            };
            (message, Some(ls()))
        }
        "gui_not_running" => (
            format!("{unit}{on_box} is not running ({})", field(data, "state")),
            Some(if host.is_empty() {
                Hint::command(["start", &unit])
            } else {
                Hint(format!(
                    "start it on {host}: devlanes start {}",
                    crate::shell_quote(&unit)
                ))
            }),
        ),
        "gui_no_host" => match data.get("hostless").and_then(Value::as_str) {
            Some(why) => (
                format!(
                    "{unit} runs without its GUI host because {}, so the gui commands cannot reach it",
                    hostless_cause(why)
                ),
                Some(Hint::command(["doctor"])),
            ),
            None => (
                format!(
                    "{unit} has no GUI host on this machine, so its windows open on this machine's desktop"
                ),
                None,
            ),
        },
        "gui_host_down" => (
            format!(
                "the GUI host of {unit} exited, so its windows cannot be reached until it restarts"
            ),
            Some(Hint::command(["restart", &unit])),
        ),
        "gui_not_mirrored" => (
            format!(
                "the GUI port of {unit}{on_box} is not mirrored to this machine: {}",
                gui_unmirrored(&data["mirror"])
            ),
            Some(Hint::command(["remote", "ls"])),
        ),
        "gui_unreachable" => (
            format!(
                "the GUI host of {unit}{on_box} at {} did not answer: {}",
                field(data, "address"),
                field(data, "message")
            ),
            Some(if host.is_empty() {
                Hint::command(["debug", "why", &unit])
            } else {
                Hint::command(["remote", "ls"])
            }),
        ),
        "gui_window_not_found" => (
            format!(
                "{unit} has no window {}; its windows: {}",
                field(data, "window"),
                gui_windows(data)
            ),
            Some(ls()),
        ),
        "gui_window_ambiguous" => (
            format!(
                "several windows of {unit} are titled {}: {}; name one by its id",
                field(data, "window"),
                gui_windows(data)
            ),
            Some(ls()),
        ),
        "gui_no_window" => (
            format!(
                "{unit} has no main window open; its windows: {}",
                gui_windows(data)
            ),
            Some(ls()),
        ),
        "gui_window_locked" => {
            let window = &data["window"];
            let name = match text(window, "title") {
                title if title.is_empty() => format!("window {}", field(window, "id")),
                title => format!("window {} {title:?}", field(window, "id")),
            };
            let lock = text(data, "lock");
            let waited = data
                .get("waited_ms")
                .and_then(Value::as_u64)
                .map(|ms| ms.div_ceil(1000));
            let (why, hint) = match (lock.as_str(), waited) {
                // The command's input asked the lane to thaw, as a click in a
                // viewer does. Here `debug thaw` thaws a local lane; a box's
                // lane is the box's daemon's, and `gui ls` shows when its
                // window takes input again.
                ("frozen", Some(seconds)) => (
                    format!(
                        "its lane is frozen for inactivity and did not thaw within {seconds} seconds of the input"
                    ),
                    Some(if host.is_empty() {
                        Hint::command(["debug", "thaw", &text(data, "lane")])
                    } else {
                        ls()
                    }),
                ),
                ("waiting", _) => ("its app is opening it again".to_owned(), None),
                // The command waited as long as the host keeps the lock.
                ("resizing", Some(seconds)) => (
                    format!("it was still resizing {seconds} seconds after the command asked"),
                    Some(Hint("run the command again".to_owned())),
                ),
                ("resizing", None) => ("it is resizing".to_owned(), None),
                _ => ("it takes no input now".to_owned(), Some(ls())),
            };
            (format!("{name} of {unit} is {lock}: {why}"), hint)
        }
        "gui_unknown_key" => {
            let known: Vec<String> = list(data, "known").iter().map(display_value).collect();
            let chord = field(data, "chord");
            let problem = match text(data, "reason").as_str() {
                "empty" => {
                    format!("{chord:?} has an empty key name; + is shift+equal on a US keyboard")
                }
                "not_a_chord" => format!(
                    "{chord:?} is not a chord: only modifiers come before the last key, once each"
                ),
                _ => format!("unknown key {:?} in {chord:?}", field(data, "name")),
            };
            (
                format!("{problem}; key names: {}", known.join(", ")),
                Some(Hint::command(["gui", "key", "--help"])),
            )
        }
        "gui_outside_window" => {
            let (at, size) = (&data["at"], &data["size"]);
            (
                format!(
                    "{},{} is outside the {}x{} window of {unit}; positions are window pixels from its top-left corner",
                    field(at, "x"),
                    field(at, "y"),
                    field(size, "width"),
                    field(size, "height")
                ),
                Some(ls()),
            )
        }
        "gui_size_too_large" => (
            format!("a window side can be at most {} pixels", field(data, "max")),
            None,
        ),
        "gui_off_in_daemon" => (
            DAEMON_WITHOUT_GUI.into(),
            Some(Hint::command(["daemon", "restart"])),
        ),
        "gui_bad_reference" => (
            match text(data, "reason").as_str() {
                "lanes" => format!(
                    "{} is in another lane than the services before it; name services of one lane",
                    field(data, "reference")
                ),
                _ => format!(
                    "{}: devlanes gui takes service names, not globs or tags",
                    field(data, "reference")
                ),
            },
            None,
        ),
        "gui_write_failed" => (
            format!(
                "cannot write the screenshot to {}: {}",
                field(data, "path"),
                field(data, "message")
            ),
            None,
        ),
        "gui_no_services" => (
            format!(
                "{}{on_box} has no running GUI service to open",
                field(data, "lane")
            ),
            Some(ls()),
        ),
        "gui_no_display" => (
            "there is no display to open windows on here: neither WAYLAND_DISPLAY nor DISPLAY is set"
                .into(),
            Some(Hint(
                "run it from a terminal of the desktop session; over SSH, use devlanes gui screenshot"
                    .into(),
            )),
        ),
        "gui_viewer_missing" => (
            format!(
                "devlanes-gui, which shows the windows, is not installed at {}",
                field(data, "path")
            ),
            Some(Hint::command(["update"])),
        ),
        "gui_viewer_failed" => (
            format!(
                "the windows of {unit}{on_box} did not open: {}",
                field(data, "message")
            ),
            None,
        ),
        "gui_open_for_people" => (
            format!(
                "devlanes gui open does not run for an agent: {}",
                crate::args::GUI_OPEN_FOR_PEOPLE
            ),
            // A person whose terminal inherited an agent's variables.
            Some(Hint(format!(
                "a person can run it with DEVLANES_AGENT=0 {}",
                Hint::command(["gui", "open", "UNIT"]).0
            ))),
        ),
        _ => (
            format!(
                "the GUI host of {unit}{on_box} failed: {}",
                field(data, "message")
            ),
            None,
        ),
    }
}

/// Why a GUI service's host did not start (`gui_host_missing`,
/// `gui_unavailable`, `gui_host_failed`), as the end of `couldn't start: ...`,
/// and the command that helps.
pub(crate) fn gui_cause(code: &str, data: &Value) -> (String, Option<Hint>) {
    let message = super::clean(&text(data, "message"));
    match code {
        "gui_host_missing" => (
            format!(
                "devlanes-gui, which runs its GUI host, is not installed at {}",
                field(data, "path")
            ),
            Some(match data.get("install").and_then(Value::as_str) {
                Some(install) => Hint(super::clean(install)),
                None => Hint::command(["update"]),
            }),
        ),
        "gui_unavailable" => (
            match text(data, "reason").as_str() {
                "no_desktop_session" => {
                    "its GUI host needs a desktop session, and this daemon runs outside one".into()
                }
                "elevated" => "its GUI host cannot drive windows from an elevated process".into(),
                "unsupported_os" => "this OS has no GUI host".into(),
                "no_capture" => {
                    "its GUI host cannot capture windows on this edition of Windows".into()
                }
                _ => format!("its GUI host cannot run here: {message}"),
            },
            Some(Hint::command(["doctor"])),
        ),
        // The loader could not start it: which system library, and the
        // packages that bring it, as doctor words them.
        _ if data.get("library_problem").is_some_and(Value::is_string) => {
            let library = field(data, "library");
            match text(data, "library_problem").as_str() {
                "too_old" => (
                    format!(
                        "its GUI host needs a newer {library} than the system's (one with {})",
                        field(data, "library_version")
                    ),
                    Some(Hint(GUI_LIBRARIES_UPGRADE.to_owned())),
                ),
                _ if library.is_empty() => (
                    "its GUI host needs a system library that is missing".into(),
                    Some(Hint(gui_libraries_install())),
                ),
                _ => (
                    format!("its GUI host needs the system library {library}, which is missing"),
                    Some(Hint(gui_libraries_install())),
                ),
            }
        }
        _ => {
            let cause = match text(data, "reason").as_str() {
                "exited" => match (int(data, "exit_code"), int(data, "signal")) {
                    (Some(code), _) => {
                        format!("its GUI host exited with code {code} before it was ready")
                    }
                    (None, Some(signal)) => {
                        format!("its GUI host was killed by signal {signal} before it was ready")
                    }
                    _ => "its GUI host exited before it was ready".into(),
                },
                "timeout" => "its GUI host did not report ready in time".into(),
                "bad_ready_line" => "its GUI host printed a line devlanes cannot read".into(),
                "version_mismatch" => format!(
                    "its GUI host, devlanes-gui {}, does not work with this daemon, devlanes {}",
                    field(data, "version"),
                    field(data, "daemon")
                ),
                _ => format!("its GUI host failed: {message}"),
            };
            // A newer devlanes-gui comes with a newer devlanes the daemon
            // has not restarted into; an older one needs the update.
            let hint = match (text(data, "reason").as_str(), text(data, "fix").as_str()) {
                ("version_mismatch", "restart") => Hint::command(["daemon", "restart"]),
                ("version_mismatch", _) => Hint::command(["update"]),
                _ => Hint::command(["doctor"]),
            };
            (format!("{cause}{}", said(data)), Some(hint))
        }
    }
}

/// `; it said: <line>` with the last line of a GUI host's standard error
/// (`stderr`), or nothing when it wrote none.
fn said(data: &Value) -> String {
    let stderr = text(data, "stderr");
    match stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
    {
        Some(line) => format!("; it said: {}", super::clean(line)),
        None => String::new(),
    }
}

/// A `why` reason as one line, plus the command that addresses it.
pub(crate) fn reason(code: &str, data: &Value, lane: &str, unit: &str) -> (String, Option<Hint>) {
    let start_unit = || Hint::command(["start", &format!("{lane}:{unit}")]);
    match code {
        "not_in_profile" => (
            format!("not selected by profile {}", field(data, "profile")),
            Some(start_unit()),
        ),
        "autostart_off" => (
            "autostart is off; it only starts when named".into(),
            Some(start_unit()),
        ),
        "needs_env" => (
            "the daemon restarted and lost this lane's shell environment".into(),
            Some(Hint::command(["start", "--lane", lane])),
        ),
        "config_error" => config_error(data),
        "unresolved_value" => (unresolved_value(data), None),
        "port_in_use" => (
            match data.get("pid").filter(|pid| !pid.is_null()) {
                Some(pid) => format!(
                    "port {} is taken by PID {}",
                    field(data, "port"),
                    display_value(pid)
                ),
                None => format!("port {} is taken by another process", field(data, "port")),
            },
            Some(Hint::command(["debug", "errors"])),
        ),
        "port_in_use_by_lane" => (
            format!(
                "port {} is taken by {}:{}",
                field(data, "port"),
                field(data, "lane"),
                field(data, "unit")
            ),
            Some(Hint::command(["stop", &target(data)])),
        ),
        "not_listening" => {
            let listening: Vec<String> =
                list(data, "listening").iter().map(display_value).collect();
            (
                format!(
                    "nothing accepts connections on port {}{}",
                    field(data, "port"),
                    if listening.is_empty() {
                        String::new()
                    } else {
                        format!("; it listens on {}", listening.join(", "))
                    }
                ),
                Some(Hint::command(["env", "show", &format!("{lane}:{unit}")])),
            )
        }
        "waiting_after_services" => (
            "waiting for the lane's services to be ready (after: services)".into(),
            Some(Hint::command(["wait", lane])),
        ),
        "queued" => (
            queued(data),
            Some(Hint::command(["start", "--all-at-once", "--lane", lane])),
        ),
        "starting" => (
            "starting; waiting for its readiness check".into(),
            Some(Hint::command(["wait", &format!("{lane}:{unit}")])),
        ),
        "ready_timeout" | "timed_out" => (
            format!(
                "did not become ready before the timeout{}",
                last_answer(data)
            ),
            status_hint(data).or_else(|| Some(Hint::logs(lane, unit, 200))),
        ),
        "task_timeout" => (task_timeout(data), Some(Hint::logs(lane, unit, 200))),
        "ready_log_failed" => (
            format!("its {}, so ready.log cannot match", log_failure(data)),
            Some(Hint::command(["daemon", "logs"])),
        ),
        "exited" => (
            match int(data, "code") {
                Some(code) => format!("exited with code {code}"),
                None => format!("killed by signal {}", field(data, "signal")),
            },
            Some(Hint::logs(lane, unit, 200)),
        ),
        "stopped" => {
            let requested = data.get("requested").and_then(Value::as_bool) == Some(true);
            let how = match (
                int(data, "exit_code"),
                data.get("signal").and_then(Value::as_i64),
            ) {
                (Some(code), _) => format!("exit code {code}"),
                (None, Some(signal)) => format!("signal {signal}"),
                _ => "no exit status".into(),
            };
            (
                if requested {
                    format!("stopped on request ({how})")
                } else {
                    format!("exited by itself ({how})")
                },
                Some(start_unit()),
            )
        }
        "unassigned" => (
            match data.get("reason").and_then(Value::as_str) {
                Some("lanes_max") => {
                    format!("lane is unassigned: lanes.max is {}", field(data, "max"))
                }
                Some("pool_exhausted") => "lane is unassigned: the port pool is full".into(),
                _ => "lane is unassigned".into(),
            },
            Some(Hint::command(["lane", "gc"])),
        ),
        "no_config" => (
            "this worktree has no devlanes.yaml".into(),
            Some(Hint::command(["config", "check"])),
        ),
        "spawn_failed" => (
            format!("couldn't start: {}", spawn_cause(data)),
            Some(spawn_hint(data).unwrap_or_else(|| Hint::logs(lane, unit, 200))),
        ),
        "gui_host_missing" | "gui_unavailable" | "gui_host_failed" => {
            let (cause, hint) = gui_cause(code, data);
            (format!("couldn't start: {cause}"), hint)
        }
        // A GUI service running on while its host is gone.
        "gui_host_exited" => {
            let how = match (int(data, "exit_code"), int(data, "signal")) {
                (Some(code), _) => format!(" with exit code {code}"),
                (None, Some(signal)) => format!(" by signal {signal}"),
                _ => String::new(),
            };
            (
                format!(
                    "its GUI host exited{how}{}, so its windows cannot be viewed until it restarts",
                    said(data)
                ),
                Some(Hint::command(["restart", &format!("{lane}:{unit}")])),
            )
        }
        "gui_no_backend" => match data.get("reason").and_then(Value::as_str) {
            Some(why) => (gui_hostless(why), Some(Hint::command(["doctor"]))),
            None => (
                "this machine has no GUI host, so its windows open on this machine's desktop"
                    .into(),
                None,
            ),
        },
        "helper_missing" | "sudo_denied" | "helper_outdated" | "helper_revision_outdated" => {
            let hosts: Vec<String> = list(data, "hosts").iter().map(display_value).collect();
            let problem = match code {
                "helper_missing" => "the /etc/hosts helper is not installed",
                "sudo_denied" => "sudo will not run the /etc/hosts helper without a password",
                _ => "the installed /etc/hosts helper is outdated",
            };
            (
                format!("{problem}, so {} may not resolve", hosts.join(", ")),
                Some(Hint::command(["setup"])),
            )
        }
        other => (
            if data.is_null() || *data == json!({}) {
                super::clean(other).replace('_', " ")
            } else {
                format!(
                    "{}: {}",
                    super::clean(other).replace('_', " "),
                    compact_fields(data)
                )
            },
            None,
        ),
    }
}
