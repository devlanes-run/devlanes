//! Logs, tasks, env, metrics, events, infra, doctor, config and daemon results.

use std::collections::BTreeMap;

use devlanes_core::redact::Redactor;
use devlanes_proto::{
    Event, LogLine, Method, RpcError, events,
    remote::{UseOutcome, WaitsFor},
};
use serde_json::{Value, json};

use super::{
    Ctx, Outcome, age, bytes, cap_line, clean, compact_fields, display_value, duration,
    endpoint_label, int, leftover_notes_of, list, percent, plural, table, tail_lines, text, tree,
    words, words::OLD_DAEMON_NO_TICKETS,
};
use crate::Hint;

/// One log line as `unit#seq text`; the cursor stays copyable. In color when the
/// output shows colors and the line had them; it then ends in a reset.
fn log_line(line: &LogLine, cx: &Ctx<'_>) -> String {
    if cx.color
        && !cx.agent()
        && let Some(styled) = &line.styled
    {
        return format!(
            "{}#{} {}",
            clean(&line.unit),
            line.seq,
            super::keep_colors(styled)
        );
    }
    let text = clean(&line.text);
    let text = if cx.agent() {
        cap_line(&text, 300)
    } else {
        text
    };
    format!("{}#{} {}", clean(&line.unit), line.seq, text)
}

/// Agent log shaping: collapses adjacent repeats and `node_modules` stack frames.
pub(crate) fn agent_logs(items: &[Value]) -> Vec<String> {
    let mut output = Vec::new();
    let mut previous: Option<(String, String, usize)> = None;
    let mut folded = 0;
    for value in items {
        let Ok(line) = serde_json::from_value::<LogLine>(value.clone()) else {
            flush_repeat(&mut previous, &mut output);
            output.push(compact_fields(value));
            continue;
        };
        let text = clean(&line.text);
        if text.trim_start().starts_with("at ") && text.contains("node_modules") {
            flush_repeat(&mut previous, &mut output);
            folded += 1;
            continue;
        }
        if folded > 0 {
            output.push(format!("  ({folded} node_modules frames folded)"));
            folded = 0;
        }
        let key = format!("{}\0{text}", line.unit);
        if let Some((old, _, count)) = &mut previous
            && *old == key
        {
            *count += 1;
            continue;
        }
        flush_repeat(&mut previous, &mut output);
        previous = Some((
            key,
            format!(
                "{}#{} {}",
                clean(&line.unit),
                line.seq,
                cap_line(&text, 300)
            ),
            1,
        ));
    }
    flush_repeat(&mut previous, &mut output);
    if folded > 0 {
        output.push(format!("  ({folded} node_modules frames folded)"));
    }
    output
}

/// Flushes only after a text change so long repeat runs take constant extra memory.
fn flush_repeat(previous: &mut Option<(String, String, usize)>, output: &mut Vec<String>) {
    if let Some((_, mut line, count)) = previous.take() {
        if count > 1 {
            line.push_str(&format!(" (x{count})"));
        }
        output.push(line);
    }
}

/// Lines of a page in the mode's shape.
fn page_lines(items: &[Value], cx: &Ctx<'_>) -> Vec<String> {
    if cx.agent() {
        return agent_logs(items);
    }
    items
        .iter()
        .map(
            |value| match serde_json::from_value::<LogLine>(value.clone()) {
                Ok(line) => log_line(&line, cx),
                Err(_) => compact_fields(value),
            },
        )
        .collect()
}

/// `logs`: one page (one unit or merged by time), one line, or `--all` grouped by unit.
pub(super) fn logs(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    if let Some(groups) = data.get("units").and_then(Value::as_array) {
        let lane = text(data, "lane");
        let mut lines = Vec::new();
        for group in groups {
            let unit = text(group, "unit");
            let items = list(group, "lines");
            let truncated = group.get("truncated").and_then(Value::as_bool) == Some(true);
            let note = if truncated { ", truncated" } else { "" };
            let count = plural(items.len(), "line");
            if cx.agent() {
                lines.push(format!("{unit}: {count}{note}"));
            } else {
                if !lines.is_empty() {
                    lines.push(String::new());
                }
                lines.push(cx.section(&format!("== {unit} ({count}{note}) ==")));
            }
            lines.extend(page_lines(items, cx));
            if truncated {
                lines.push(format!(
                    "  more: {}",
                    Hint::command(["logs", &format!("{lane}:{unit}"), "--tail", "500"]).0
                ));
            }
        }
        if lines.is_empty() {
            lines.push("no units in this lane".into());
        }
        return lines;
    }
    if let Some(items) = data
        .as_array()
        .or_else(|| data.get("items").and_then(Value::as_array))
    {
        if items.is_empty() {
            return vec!["no log lines".into()];
        }
        return page_lines(items, cx);
    }
    match serde_json::from_value::<LogLine>(data.clone()) {
        Ok(line) => vec![log_line(&line, cx)],
        Err(_) => tree(data),
    }
}

/// `run`: the task's exit, or where a detached or interactive task can be found.
pub(super) fn run(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let lane = text(data, "lane");
    let task = text(data, "task");
    let unit = data
        .get("unit")
        .and_then(Value::as_str)
        .map(clean)
        .unwrap_or_else(|| task.clone());
    let target = format!("{lane}:{unit}");
    if data.get("exit_code").is_some() || data.get("state").is_some() {
        let state = match text(data, "state") {
            // Daemons before `state` answered with the exit code alone.
            state if state.is_empty() => "exited".to_owned(),
            state => clean(&state),
        };
        let failed = state == "failed";
        let mut line = format!("{} {lane}:{task}", cx.state(&state));
        if let Some(code) = int(data, "exit_code") {
            line.push_str(&format!(" exit={code}"));
        }
        let mut lines = vec![line];
        // `exit=N` already says why a run with a code failed.
        if let Some(reason) = data
            .get("reason")
            .filter(|_| int(data, "exit_code").is_none())
            .and_then(|reason| serde_json::from_value::<RpcError>(reason.clone()).ok())
        {
            lines.push(format!("  {}", words::error_message(&reason).0));
        }
        for leftovers in list(data, "leftovers") {
            // Steps run as their own units; name them, but not the task itself.
            let prefix = match text(leftovers, "unit") {
                name if name == task => "  ".to_owned(),
                name => format!("  {name}: "),
            };
            lines.extend(leftover_notes_of(&prefix, leftovers));
        }
        if failed {
            // Set by the client when the output budget hid the end of the task's output.
            lines.extend(tail_lines(list(data, "log_tail")));
            lines.push(format!("  more: {}", Hint::logs(&lane, &unit, 200).0));
        }
        return lines;
    }
    let interactive = data.get("interactive").and_then(Value::as_bool) == Some(true);
    let mut lines = vec![format!(
        "started {lane}:{task} ({})",
        if interactive {
            "interactive"
        } else {
            "detached"
        }
    )];
    lines.push(if interactive {
        format!("  attach: {}", Hint::command(["attach", target.as_str()]).0)
    } else {
        format!(
            "  logs: {}",
            Hint::command(["logs", target.as_str(), "-f"]).0
        )
    });
    lines
}

/// Comma-joined strings of an array field, `-` when empty.
fn joined(value: &Value, key: &str) -> String {
    let items: Vec<String> = list(value, key).iter().map(display_value).collect();
    if items.is_empty() {
        "-".into()
    } else {
        items.join(",")
    }
}

/// What a task runs: its script, its steps, or its own command.
fn task_runs(task: &Value) -> String {
    let mut runs = if let Some(script) = task.get("run_script").filter(|s| s.is_object()) {
        format!(
            "script {} in {}",
            text(script, "name"),
            text(script, "file")
        )
    } else if !list(task, "steps").is_empty() {
        format!("tasks {} in order", joined(task, "steps"))
    } else {
        "its `run` command".into()
    };
    for (flag, note) in [
        ("confirm", "asks first"),
        ("interactive", "needs a terminal"),
    ] {
        if task.get(flag).and_then(Value::as_bool) == Some(true) {
            runs.push_str(&format!(" ({note})"));
        }
    }
    runs
}

/// `run --list`: tasks with their hooks, plus the script sources they use.
pub(super) fn tasks(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let items = list(data, "items");
    let mut lines = Vec::new();
    if items.is_empty() {
        lines.push("no tasks in this project's config".into());
    } else if cx.agent() {
        for task in items {
            let mut line = format!("task {}", text(task, "name"));
            for key in ["when", "after"] {
                let value = text(task, key);
                if !value.is_empty() {
                    line.push_str(&format!(" {key}={value}"));
                }
            }
            if !list(task, "profiles").is_empty() {
                line.push_str(&format!(" profiles={}", joined(task, "profiles")));
            }
            if let Some(script) = task.get("run_script").filter(|s| s.is_object()) {
                line.push_str(&format!(
                    " script_file={} script={}",
                    text(script, "file"),
                    text(script, "name")
                ));
            }
            if !list(task, "steps").is_empty() {
                line.push_str(&format!(" steps={}", joined(task, "steps")));
            }
            for flag in ["confirm", "interactive"] {
                if task.get(flag).and_then(Value::as_bool) == Some(true) {
                    line.push_str(&format!(" {flag}"));
                }
            }
            lines.push(line);
        }
    } else {
        let mut rows = vec![
            ["TASK", "WHEN", "AFTER", "PROFILES", "RUNS"]
                .map(str::to_owned)
                .to_vec(),
        ];
        for task in items {
            let or_dash = |key: &str| {
                let value = text(task, key);
                if value.is_empty() { "-".into() } else { value }
            };
            rows.push(vec![
                text(task, "name"),
                or_dash("when"),
                or_dash("after"),
                joined(task, "profiles"),
                task_runs(task),
            ]);
        }
        lines.extend(table(&rows, ""));
    }
    let sources: Vec<String> = list(data, "sources")
        .iter()
        .map(|source| {
            let runner = source
                .get("runner")
                .and_then(Value::as_str)
                .map_or("no runner".into(), clean);
            format!("{} ({runner})", text(source, "file"))
        })
        .collect();
    if !sources.is_empty() {
        lines.push(format!("sources: {}", sources.join(", ")));
    }
    lines
}

/// Escapes line breaks so one variable stays on one line.
fn one_line(value: &str) -> String {
    clean(&value.replace('\r', "\\r").replace('\n', "\\n"))
}

/// `data`, an `env` result in either shape (`env` map or `--explain` items),
/// with each value as [`Redactor::screen`] of the same variables shows it.
pub(crate) fn hide_env_values(data: &Value) -> Value {
    let mut data = data.clone();
    if let Some(env) = data.get_mut("env").and_then(Value::as_object_mut) {
        let redactor = Redactor::screen(
            env.iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned()))),
        );
        for (key, value) in env.iter_mut() {
            if let Some(text) = value.as_str() {
                *value = redactor.value(key, text).into();
            }
        }
    }
    if let Some(items) = data.get_mut("items").and_then(Value::as_array_mut) {
        let pair = |item: &Value| {
            Some((
                item.get("key")?.as_str()?.to_owned(),
                item.get("value")?.as_str()?.to_owned(),
            ))
        };
        let redactor = Redactor::screen(items.iter().filter_map(pair));
        for item in items.iter_mut() {
            if let Some((key, value)) = pair(item) {
                item["value"] = redactor.value(&key, &value).into();
            }
        }
    }
    data
}

/// `env`: `KEY=VALUE` lines, or with `--explain` a `KEY VALUE LAYER` table.
/// Variables left out until infra is up follow, as `#` comments after `KEY=VALUE`
/// lines so the output still reads as shell assignments. The table ends with
/// the launch's notes.
pub(super) fn env(data: &Value) -> Vec<String> {
    let left_out = words::left_out(data);
    if let Some(items) = data.get("items").and_then(Value::as_array) {
        let mut rows = vec![["KEY", "VALUE", "LAYER"].map(str::to_owned).to_vec()];
        for item in items {
            let value = item
                .get("value")
                .and_then(Value::as_str)
                .map(one_line)
                .unwrap_or_default();
            // The value sits between key and layer, so long values stay readable.
            rows.push(vec![
                text(item, "key"),
                cap_line(&value, 120),
                text(item, "layer"),
            ]);
        }
        let mut lines = table(&rows, "");
        lines.extend(left_out);
        for note in list(data, "notes").iter().filter_map(Value::as_str) {
            lines.push(format!("note: {}", one_line(note)));
        }
        return lines;
    }
    let Some(env) = data.get("env").and_then(Value::as_object) else {
        return tree(data);
    };
    let sorted: BTreeMap<&String, &Value> = env.iter().collect();
    sorted
        .into_iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                clean(key),
                value
                    .as_str()
                    .map(one_line)
                    .unwrap_or_else(|| display_value(value))
            )
        })
        .chain(left_out.into_iter().map(|note| format!("# {note}")))
        .collect()
}

/// `url`: only the URL outside a terminal, for scripts and agents (which read
/// `clients` from `--json`). Human output adds one `on <client>: <url>` line
/// per connected client that reports its mirror (on a box), or why the unit
/// does not open there.
pub(super) fn url(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let found = data
        .as_str()
        .or_else(|| data.get("url").and_then(Value::as_str))
        .or_else(|| list(data, "urls").first().and_then(Value::as_str));
    let mut lines: Vec<String> = found.map(clean).into_iter().collect();
    if cx.human() {
        lines.extend(list(data, "clients").iter().map(client_url_line));
    }
    lines
}

/// `on laptop: https://web.acme1.localhost`, or `on desktop, not reachable:
/// <reason>`, for one entry of `url`'s `clients`.
fn client_url_line(client: &Value) -> String {
    let name = text(client, "client");
    match client.get("url").and_then(Value::as_str) {
        Some(url) if client.get("reachable").and_then(Value::as_bool) != Some(false) => {
            format!("on {name}: {}", clean(url))
        }
        _ => format!("on {name}, not reachable: {}", text(client, "reason")),
    }
}

/// `top`: CPU and memory per lane and unit, or the run's peaks.
pub(super) fn metrics(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let cpu = |value: Option<f64>| value.map_or("–".into(), percent);
    let memory = |value: Option<u64>| value.map_or("–".into(), bytes);
    if let Some(peaks) = data.get("peaks").and_then(Value::as_array) {
        let lane = text(data, "lane");
        if cx.agent() {
            return peaks
                .iter()
                .map(|peak| {
                    format!(
                        "{lane}:{} peak_cpu={} peak_mem={}",
                        text(peak, "unit"),
                        cpu(peak.get("peak_cpu_percent").and_then(Value::as_f64)),
                        memory(peak.get("peak_memory_bytes").and_then(Value::as_u64))
                    )
                })
                .collect();
        }
        let mut rows = vec![["UNIT", "PEAK CPU", "PEAK MEM"].map(str::to_owned).to_vec()];
        for peak in peaks {
            rows.push(vec![
                text(peak, "unit"),
                cpu(peak.get("peak_cpu_percent").and_then(Value::as_f64)),
                memory(peak.get("peak_memory_bytes").and_then(Value::as_u64)),
            ]);
        }
        let mut lines = vec![lane];
        lines.extend(table(&rows, "  "));
        return lines;
    }
    // The daemon also sends units and lanes that stopped within the range, so
    // the monitor's graphs keep their past; `top` is about what runs now.
    let units: Vec<&Value> = list(data, "units")
        .iter()
        .filter(|unit| unit.get("ended").and_then(Value::as_bool) != Some(true))
        .collect();
    if units.is_empty() {
        return vec!["no running units".into()];
    }
    let mut lanes: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for unit in units {
        lanes.entry(text(unit, "lane")).or_default().push(unit);
    }
    let mut lines = Vec::new();
    for (lane, units) in lanes {
        if cx.agent() {
            for unit in units {
                lines.push(format!(
                    "{lane}:{} cpu={} mem={}",
                    text(unit, "unit"),
                    cpu(unit.get("cpu_percent").and_then(Value::as_f64)),
                    memory(unit.get("memory_bytes").and_then(Value::as_u64))
                ));
            }
            continue;
        }
        let cpus: Vec<f64> = units
            .iter()
            .filter_map(|u| u.get("cpu_percent").and_then(Value::as_f64))
            .collect();
        let memories: Vec<u64> = units
            .iter()
            .filter_map(|u| u.get("memory_bytes").and_then(Value::as_u64))
            .collect();
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(format!(
            "{lane}  cpu {}  mem {}",
            cpu((!cpus.is_empty()).then(|| cpus.iter().sum())),
            memory((!memories.is_empty()).then(|| memories.iter().sum()))
        ));
        let mut rows = vec![["UNIT", "CPU", "MEM"].map(str::to_owned).to_vec()];
        for unit in units {
            rows.push(vec![
                text(unit, "unit"),
                cpu(unit.get("cpu_percent").and_then(Value::as_f64)),
                memory(unit.get("memory_bytes").and_then(Value::as_u64)),
            ]);
        }
        lines.extend(table(&rows, "  "));
    }
    lines
}

/// A `status --watch` lane change: [`event_line`] plus the lane's units counted by
/// state, so queued and failed units show without printing every unit each time.
pub fn watch_line(event: &Event) -> String {
    const ORDER: [&str; 5] = ["failed", "queued", "starting", "stopping", "ready"];
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for unit in event.data["lane"]["units"].as_array().into_iter().flatten() {
        let state = clean(&text(unit, "state"));
        if !state.is_empty() && state != "idle" {
            *counts.entry(state).or_default() += 1;
        }
    }
    let rank = |state: &str| {
        ORDER
            .iter()
            .position(|s| *s == state)
            .unwrap_or(ORDER.len())
    };
    let mut states: Vec<(String, usize)> = counts.into_iter().collect();
    states.sort_by_key(|(state, _)| rank(state));
    let mut line = event_line(event);
    for (state, count) in states {
        line.push_str(&format!(" {state}={count}"));
    }
    line
}

/// One event as `name subject state`, for `events` and streams without progress lines.
pub(crate) fn event_line(event: &Event) -> String {
    let data = &event.data;
    let name = clean(&event.event);
    match event.event.as_str() {
        events::LANE_CHANGED => {
            let lane = &data["lane"];
            let line = format!("{name} {} {}", text(lane, "reference"), text(lane, "state"));
            match text(&lane["power"], "level") {
                level if level.is_empty() => line,
                level => format!("{line} {level}"),
            }
        }
        events::UNIT_CHANGED => {
            let unit = &data["unit"];
            let line = format!(
                "{name} {}:{} {}",
                text(unit, "lane"),
                text(unit, "name"),
                text(unit, "state")
            );
            match text(unit, "power") {
                power if power.is_empty() => line,
                power => format!("{line} {power}"),
            }
        }
        events::LANE_IDLE => format!("{name} {} {}", text(data, "lane"), text(data, "level")),
        events::LANE_THAWED => format!(
            "{name} {} from {} by {}",
            text(data, "lane"),
            text(data, "from"),
            words::activity(&text(data, "activity"))
        ),
        events::LANE_IDLE_FAILED => {
            let message = match text(data, "message") {
                message if message.is_empty() => text(data, "code"),
                message => message,
            };
            // `normal` is a failed thaw: the lane stays idle and is retried.
            let step = match text(data, "level") {
                level if level == "normal" || text(data, "code") == "thaw_failed" => "thaw".into(),
                level if level.is_empty() => "idle".into(),
                level => level,
            };
            format!("{name} {} {step}: {message}", text(data, "lane"))
        }
        events::PHASE => format!(
            "{name} {} {} {}",
            text(data, "lane"),
            text(data, "phase"),
            text(data, "state")
        ),
        events::TASK => {
            let mut line = format!(
                "{name} {} {} {}",
                text(data, "lane"),
                text(data, "task"),
                text(data, "state")
            );
            if let Some(code) = int(data, "exit_code") {
                line.push_str(&format!(" exit={code}"));
            }
            line
        }
        events::LOG => {
            let line = &data["line"];
            format!(
                "{name} {}#{} {}",
                text(line, "unit"),
                display_value(&line["seq"]),
                cap_line(&text(line, "text"), 300)
            )
        }
        events::LANE_REMOVED => format!("{name} {}", text(data, "lane")),
        _ => format!("{name} {}", compact_fields(data))
            .trim_end()
            .to_owned(),
    }
}

/// `events` without `-f`: the recent events.
pub(super) fn events_page(data: &Value) -> Vec<String> {
    let items = list(data, "items");
    if items.is_empty() {
        return vec!["no recent events".into()];
    }
    items
        .iter()
        .filter_map(|item| serde_json::from_value::<Event>(item.clone()).ok())
        .map(|event| event_line(&event))
        .collect()
}

/// A `{code, data}` reason as words.
fn reason_text(reason: &Value) -> Option<String> {
    let code = reason.get("code").and_then(Value::as_str)?;
    let error = RpcError::new(code, reason.get("data").cloned().unwrap_or(Value::Null), 1);
    Some(words::error_message(&error).0)
}

/// A finished start phase: `✓ infra`, `✗ setup: reason`, `! seed skipped: reason`.
/// Phases skipped because the project has nothing for them print nothing, and
/// so do finished task and services phases: their task lines and the result's
/// services line already say it.
pub(super) fn phase_line(data: &Value, cx: &Ctx<'_>) -> Option<String> {
    let phase = text(data, "phase");
    let reason = data.get("reason").and_then(reason_text);
    match text(data, "state").as_str() {
        // Human output only: the binary replaces the line when the phase ends
        // (or erases it when the phase had nothing to do).
        "started" if cx.human() => {
            let units: Vec<String> = list(data, "units").iter().map(display_value).collect();
            let what = match phase.as_str() {
                "infra" => ": starting containers, waiting until they are healthy".to_owned(),
                "setup" => ": running infra.setup".to_owned(),
                "services" if !units.is_empty() => format!(": starting {}", units.join(", ")),
                _ => String::new(),
            };
            Some(cx.paint(&format!("… {phase}{what}"), "2"))
        }
        // What the phase waits on now; replaces the line above the same way.
        "progress" if cx.human() => devlanes_term::phase_detail(data)
            .map(|detail| cx.paint(&format!("… {phase}: {}", clean(&detail)), "2")),
        // Sent once every unit the start brought up is ready.
        "ready" => Some(format!("{} {phase} ready", cx.mark(Outcome::Ok))),
        "done" if matches!(phase.as_str(), "tasks" | "services" | "after-services") => None,
        "done" => Some(format!("{} {phase}", cx.mark(Outcome::Ok))),
        "failed" => Some(format!(
            "{} {phase}{}",
            cx.mark(Outcome::Fail),
            reason.map(|r| format!(": {r}")).unwrap_or_default()
        )),
        "skipped" => {
            let code = data
                .get("reason")
                .and_then(|r| r.get("code"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            // Phases with nothing to do, and the lane-level phases a start into a
            // running lane never repeats, are not news.
            (!code.starts_with("no_") && code != "lane_running")
                .then(|| cx.skipped(&phase, reason.as_deref()))
        }
        _ => None,
    }
}

/// A finished task during a start: `✓ migrate` or `✗ migrate exit=1`.
pub(super) fn task_line(data: &Value, cx: &Ctx<'_>) -> Option<String> {
    let task = text(data, "task");
    match text(data, "state").as_str() {
        "done" | "exited" => Some(format!("{} {task}", cx.mark(Outcome::Ok))),
        "stopped" => Some(format!("{} {task} stopped", cx.mark(Outcome::Fail))),
        "failed" => Some(format!(
            "{} {task}{}",
            cx.mark(Outcome::Fail),
            int(data, "exit_code")
                .map(|code| format!(" exit={code}"))
                .unwrap_or_default()
        )),
        "skipped" => Some(cx.skipped(&task, data.get("reason").and_then(reason_text).as_deref())),
        _ => None,
    }
}

/// `infra up`, `infra status` and `infra down`.
pub(super) fn infra(method: Method, data: &Value) -> Vec<String> {
    let lane = text(data, "lane");
    match method {
        Method::InfraUp => {
            let mut lines = vec![format!("infra up for {lane}")];
            if let Some(endpoints) = data.get("endpoints").and_then(Value::as_object) {
                let mut rows = vec![["SERVICE", "PORT", "PORTS"].map(str::to_owned).to_vec()];
                for (name, endpoint) in endpoints {
                    let ports: Vec<String> = endpoint
                        .get("ports")
                        .and_then(Value::as_object)
                        .map(|ports| {
                            ports
                                .iter()
                                .map(|(inner, host)| {
                                    format!("{}->{}", clean(inner), display_value(host))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    rows.push(vec![
                        clean(name),
                        endpoint.get("port").map_or("-".into(), display_value),
                        ports.join(", "),
                    ]);
                }
                if rows.len() > 1 {
                    lines.extend(table(&rows, "  "));
                }
            }
            lines
        }
        Method::InfraStatus => {
            let mut lines = vec![format!("infra for {lane}")];
            let report = tree(&data["infra"]);
            if report.is_empty() {
                lines.push("  no infra declared".into());
            }
            lines.extend(report.into_iter().map(|line| format!("  {line}")));
            lines
        }
        _ => {
            let stopped: Vec<String> = data
                .get("containers")
                .and_then(Value::as_array)
                .map(|names| names.iter().filter_map(Value::as_str).map(clean).collect())
                .unwrap_or_default();
            vec![
                "infra down; container data is kept".to_owned(),
                if stopped.is_empty() {
                    "  no container was running".to_owned()
                } else {
                    format!("  stopped {}", stopped.join(", "))
                },
            ]
        }
    }
}

/// One doctor check.
struct Check {
    group: &'static str,
    outcome: Outcome,
    text: String,
    detail: Option<String>,
    fix: Option<String>,
}

impl Check {
    /// A check with no detail and no fix.
    fn new(group: &'static str, outcome: Outcome, text: impl Into<String>) -> Self {
        Self {
            group,
            outcome,
            text: text.into(),
            detail: None,
            fix: None,
        }
    }

    /// Adds the detail line, shown under the text and before the fix.
    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Adds the fix line.
    fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }
}

/// Why a bound listener kind is not serving, from its `listeners`: each stopped
/// accept loop and each pending accept error with its count.
fn not_serving(entry: &Value) -> String {
    let problems: Vec<String> = list(entry, "listeners")
        .iter()
        .filter_map(|listener| {
            let address = text(listener, "address");
            let errors = int(listener, "accept_errors").unwrap_or(0);
            match listener.get("last_error").and_then(Value::as_str) {
                Some(error) => Some(format!(
                    "{address}: {} ({})",
                    clean(error),
                    plural(usize::try_from(errors).unwrap_or(0), "accept error")
                )),
                None if listener.get("running").and_then(Value::as_bool) == Some(false) => {
                    Some(format!("{address} stopped accepting connections"))
                }
                None => None,
            }
        })
        .collect();
    if problems.is_empty() {
        "no listener is running".into()
    } else {
        problems.join("; ")
    }
}

/// Listener checks for `http` or `https`.
fn listener(proxy: &Value, name: &'static str) -> Option<Check> {
    let entry = proxy.get(name)?;
    if entry.get("bound").and_then(Value::as_bool) == Some(true) {
        let port = display_value(&entry["port"]);
        // Bound once is not enough: an accept loop can stop or keep failing.
        if entry.get("serving").and_then(Value::as_bool) == Some(false) {
            return Some(
                Check::new(
                    "proxy",
                    Outcome::Fail,
                    format!(
                        "{name} on port {port} is not serving: {}",
                        not_serving(entry)
                    ),
                )
                .fix("devlanes daemon restart; if it persists, devlanes daemon logs"),
            );
        }
        return Some(match entry.get("fallback_reason").and_then(Value::as_str) {
            Some(reason) => Check::new(
                "proxy",
                Outcome::Skip,
                format!("{name} on fallback port {port}: {}", clean(reason)),
            )
            .fix("free the standard port or set proxy ports in ~/.devlanes/config.yaml"),
            None => match list(entry, "shared_with").first() {
                Some(other) => Check::new(
                    "proxy",
                    Outcome::Skip,
                    format!(
                        "{name} on port {port}, where {} (pid {}) listens too; requests to localhost reach devlanes, not it",
                        other
                            .get("command")
                            .and_then(Value::as_str)
                            .map_or_else(|| "another process".to_owned(), clean),
                        display_value(&other["pid"]),
                    ),
                )
                .fix(format!(
                    "set proxy.{name}_port in ~/.devlanes/config.yaml, or stop the other program"
                )),
                None => Check::new("proxy", Outcome::Ok, format!("{name} on port {port}")),
            },
        });
    }
    if entry.get("reason").and_then(Value::as_str) == Some("no_ca") {
        return Some(
            Check::new("proxy", Outcome::Skip, format!("{name} off: no CA")).fix("devlanes setup"),
        );
    }
    Some(
        Check::new(
            "proxy",
            Outcome::Fail,
            format!("{name} not bound: {}", text(entry, "error")),
        )
        .fix("stop the process holding the port, then devlanes daemon restart"),
    )
}

/// Every doctor check from the daemon facts and this invocation's output policy.
fn doctor_checks(data: &Value, cx: &Ctx<'_>) -> Vec<Check> {
    let mut checks = fact_checks(data);
    checks.push(Check::new(
        "output",
        Outcome::Ok,
        format!(
            "mode {} ({})",
            cx.runtime.output_description(),
            cx.runtime.reason
        ),
    ));
    checks
}

/// How a doctor check came out, for clients that word checks as the CLI does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorState {
    Ok,
    Warn,
    Fail,
}

/// One doctor check as `devlanes doctor` words it: the group (`tls`, `hosts`),
/// the outcome, the line, an optional detail line shown under it (such as the
/// units a check names) and the command that fixes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    pub group: &'static str,
    pub state: DoctorState,
    pub text: String,
    pub detail: Option<String>,
    pub fix: Option<String>,
}

/// The checks `devlanes doctor` shows for `data` (the daemon's `doctor` facts,
/// with `service` and other client facts when the caller has them), in the
/// CLI's order and words, without the line about this command's output mode.
/// The TUI's daemon page shows these, so both say the same thing.
pub fn doctor_checks_of(data: &Value) -> Vec<DoctorCheck> {
    fact_checks(data)
        .into_iter()
        .map(|check| DoctorCheck {
            group: check.group,
            state: match check.outcome {
                Outcome::Ok => DoctorState::Ok,
                Outcome::Skip => DoctorState::Warn,
                Outcome::Fail => DoctorState::Fail,
            },
            text: check.text,
            detail: check.detail,
            fix: check.fix,
        })
        .collect()
}

/// The checks of the facts themselves: everything but the output mode.
fn fact_checks(data: &Value) -> Vec<Check> {
    // `running: false` comes from the CLI's own checks when no daemon answered.
    let running = data.get("running").and_then(Value::as_bool) != Some(false);
    let socket = display_value(&data["socket"]);
    let endpoint = endpoint_label(&socket);
    let mut checks = vec![if running {
        Check::new(
            "daemon",
            Outcome::Ok,
            format!(
                "devlanes {}, pid {}, {endpoint} {socket}",
                text(data, "version"),
                display_value(&data["pid"]),
            ),
        )
    } else {
        Check::new(
            "daemon",
            Outcome::Skip,
            format!("not running ({endpoint} {socket})"),
        )
        .fix("devlanes daemon start")
    }];
    checks.extend(home_checks(&data["home_check"]));
    match (
        int(data, "schema_version"),
        int(data, "supported_schema_version"),
    ) {
        // Only a running daemon reads the database.
        _ if !running => {}
        (Some(found), Some(supported)) if found > supported => checks.push(
            Check::new(
                "daemon",
                Outcome::Fail,
                format!("state schema {found} is newer than this devlanes ({supported})"),
            )
            .fix("upgrade devlanes"),
        ),
        (Some(found), _) => checks.push(Check::new(
            "daemon",
            Outcome::Ok,
            format!(
                "state schema {found} at {}",
                display_value(&data["db_path"])
            ),
        )),
        (None, _) => checks.push(
            Check::new(
                "daemon",
                Outcome::Fail,
                "state database schema is unreadable",
            )
            .fix("devlanes daemon reset-state --yes"),
        ),
    }
    let sandbox = &data["sandbox"];
    let sandboxed = ["codex_sandbox", "app_sandbox"]
        .into_iter()
        .filter(|key| sandbox.get(*key).and_then(Value::as_bool) == Some(true))
        .collect::<Vec<_>>();
    checks.push(if sandboxed.is_empty() {
        Check::new("sandbox", Outcome::Ok, "not sandboxed")
    } else {
        Check::new(
            "sandbox",
            Outcome::Skip,
            format!(
                "{} inside a sandbox ({})",
                if running {
                    "daemon runs"
                } else {
                    "this shell runs"
                },
                sandboxed.join(", ")
            ),
        )
        .fix("devlanes daemon install, so the daemon starts outside the sandbox")
    });
    checks.extend(elevation_checks(data));
    checks.extend(shell_checks(&data["shell"]));
    checks.extend(wsl_checks(data));
    // Docker is the daemon's to ask; without one there is nothing to say.
    if data.get("infra").is_some() {
        checks.extend(docker_checks(data));
    }
    let proxy = &data["proxy"];
    checks.extend(
        ["http", "https"]
            .into_iter()
            .filter_map(|name| listener(proxy, name)),
    );
    // Without a daemon: what holds the ports its proxy will want.
    for holder in list(data, "port_holders") {
        let command = holder
            .get("command")
            .and_then(Value::as_str)
            .map_or_else(|| "another process".to_owned(), clean);
        checks.push(
            Check::new(
                "proxy",
                Outcome::Skip,
                format!(
                    "port {} is held by {command} (pid {}); the {} proxy will fall back to another port",
                    display_value(&holder["port"]),
                    display_value(&holder["pid"]),
                    text(holder, "listener")
                ),
            )
            .fix("stop that process, or set proxy ports in ~/.devlanes/config.yaml"),
        );
    }
    checks.extend(reserved_port_checks(&data["reserved_ports"]));
    checks.extend(service_checks(data));
    checks.extend(browser_checks(&data["browser"]));
    checks.extend(tls_and_hosts_checks(data, running));
    checks.extend(p2p_checks(&data["p2p"]));
    checks
}

/// The peer-to-peer section (`p2p`, from a daemon with a peer-to-peer
/// endpoint): this box's listener when it has paired machines or a valid
/// pairing code, then whether direct connections are likely from this
/// network, from the endpoint's last check. A network that was not checked
/// is the normal state of a machine not using peer-to-peer connections
/// now, so it reads as a plain statement. Nothing without the section.
fn p2p_checks(p2p: &Value) -> Vec<Check> {
    if !p2p.is_object() {
        return Vec::new();
    }
    if p2p["no_daemon"] == true {
        return vec![
            Check::new(
                "p2p",
                Outcome::Skip,
                "network not checked: the daemon is not running",
            )
            .fix("devlanes daemon start, then devlanes doctor --p2p"),
        ];
    }
    let mut checks = Vec::new();
    let clients = usize::try_from(int(p2p, "clients").unwrap_or(0)).unwrap_or(0);
    let machines = plural(clients, "paired machine");
    if p2p["load_failed"] == true {
        checks.push(
            Check::new(
                "p2p",
                Outcome::Fail,
                "cannot read the clients paired peer to peer",
            )
            .detail("none of them can connect")
            .fix("devlanes daemon restart once the state database is readable"),
        );
    } else if clients > 0 && p2p["listening"] != true {
        let error = match text(p2p, "listen_error") {
            error if error.is_empty() => "this box is not listening".to_owned(),
            error => format!("this box is not listening: {error}"),
        };
        checks.push(
            Check::new("p2p", Outcome::Fail, error)
                .detail(format!("{machines} cannot connect"))
                .fix("fix what the error names, then devlanes daemon restart"),
        );
    } else if p2p["listening"] == true {
        checks.push(Check::new(
            "p2p",
            Outcome::Ok,
            if clients > 0 {
                format!("listening for {machines}")
            } else {
                "listening while a pairing code is valid".to_owned()
            },
        ));
    }
    checks.push(p2p_network_check(p2p));
    checks.extend(p2p_router(&p2p["report"]));
    checks
}

/// The network line of [`p2p_checks`], with what was measured as its detail.
fn p2p_network_check(p2p: &Value) -> Check {
    let report = &p2p["report"];
    let checked_now = p2p["checked_now"] == true;
    if !report.is_object() {
        let error = text(p2p, "check_error");
        if !error.is_empty() {
            return Check::new(
                "p2p",
                Outcome::Skip,
                format!("cannot start peer-to-peer networking: {error}"),
            )
            .fix("devlanes daemon logs");
        }
        return Check::new(
            "p2p",
            Outcome::Ok,
            "not checked yet: devlanes doctor --p2p checks whether this network allows direct \
             connections",
        );
    }
    let check = match (text(p2p, "outlook").as_str(), text(p2p, "reason").as_str()) {
        ("likely", _) => Check::new(
            "p2p",
            Outcome::Ok,
            "nothing on this machine's network blocks direct connections; the box's network \
             decides the rest",
        ),
        ("blocked", "no_udp") => Check::new(
            "p2p",
            Outcome::Skip,
            "direct connections are unlikely: this network blocks UDP",
        )
        .fix(
            "ask whoever runs this network to allow outgoing UDP, or connect over SSH or Tailscale",
        ),
        ("limited", "varies_by_destination") => Check::new(
            "p2p",
            Outcome::Skip,
            "direct connections may fail: the router changes the port for each destination",
        )
        // A box with a public address or a forwarded port is still reached;
        // a router that offers a mapping already has the advice's setting on.
        .fix(if report["port_mapping"] == true {
            "if the box has no public address or forwarded port and connecting fails, connect \
             over SSH or Tailscale"
        } else {
            "if the box has no public address or forwarded port, turn on UPnP or NAT-PMP on the \
             router, or connect over SSH or Tailscale"
        }),
        ("blocked" | "limited", _) => Check::new(
            "p2p",
            Outcome::Skip,
            "direct connections may fail from this network",
        )
        .fix("connect over SSH or Tailscale"),
        (_, "no_relays") => Check::new("p2p", Outcome::Ok, "not checked: remote.relays is empty")
            .detail("machines on different networks usually need a relay"),
        (_, "no_relay_answered") => Check::new(
            "p2p",
            Outcome::Skip,
            "no relay answered: whether direct connections work across networks is unknown",
        )
        .fix(
            "check this machine's internet connection and that the relays in remote.relays are \
             up, or connect over SSH or Tailscale",
        ),
        _ if checked_now => Check::new(
            "p2p",
            Outcome::Skip,
            "the network check did not finish within 10 seconds",
        )
        .fix("devlanes doctor --p2p"),
        _ => Check::new(
            "p2p",
            Outcome::Ok,
            "checking the network; run devlanes doctor again in a few seconds",
        ),
    };
    // The measured findings replace a fixed detail; there are none where a
    // line has one (no relays).
    match p2p_findings(p2p) {
        Some(findings) => check.detail(findings),
        None => check,
    }
}

/// What the endpoint measured, as one line, without any address: the home
/// relay and its round trip, UDP, and whether ports change per destination
/// (or why that is unknown). Only once a relay is connected, the proof that
/// a relay answered; `None` before.
fn p2p_findings(p2p: &Value) -> Option<String> {
    let report = &p2p["report"];
    let flag = |key: &str| report.get(key).and_then(Value::as_bool);
    let mut parts = Vec::new();
    if flag("relay_connected") == Some(true) {
        let (v4, v6) = (flag("udp_v4") == Some(true), flag("udp_v6") == Some(true));
        match (text(report, "relay"), int(report, "relay_latency_ms")) {
            (relay, Some(ms)) if !relay.is_empty() => {
                parts.push(format!("connected to {relay}, {ms} ms"));
            }
            (relay, None) if !relay.is_empty() => parts.push(format!("connected to {relay}")),
            (_, Some(ms)) => parts.push(format!("nearest relay {ms} ms")),
            _ => {}
        }
        parts.push(
            match (v4, v6) {
                (true, true) => "UDP over IPv4 and IPv6",
                (true, false) => "UDP over IPv4",
                (false, true) => "UDP over IPv6",
                (false, false) => "no UDP",
            }
            .to_owned(),
        );
        parts.extend(p2p_ports(p2p, v4, v6));
    }
    // `captive_portal` stays in the JSON only: iroh also reports one when a
    // relay's host is a server that is no relay, so it decides nothing.
    // The relays' answers are as fresh as iroh's last report, but the port
    // findings can be older, and `--p2p` on a bound endpoint cannot make
    // iroh check again.
    (!parts.is_empty()).then(|| format!("last check: {}", parts.join("; ")))
}

/// The ports part of [`p2p_findings`], for the IP versions with UDP:
/// iroh's answer over IPv4 counts before the doctor's own check, as in
/// `NetworkReport::ports`, and a check that disagrees is said so.
fn p2p_ports(p2p: &Value, v4: bool, v6: bool) -> Option<String> {
    let report = &p2p["report"];
    let flag = |key: &str| report.get(key).and_then(Value::as_bool);
    let (own, probed) = (flag("varies_by_destination_v4"), flag("probed_v4"));
    // As `NetworkReport::ports`: the test socket's changing ports count for
    // nothing while the router offers a mapping.
    let counted = probed.filter(|varies| !(*varies && flag("port_mapping") == Some(true)));
    let ipv4 = own.or(counted).filter(|_| v4);
    let ipv6 = flag("varies_by_destination_v6").filter(|_| v6);
    let port = |varies: bool, version: &str| {
        if varies {
            format!("a new port per destination over {version}")
        } else {
            format!("one port for all destinations over {version}")
        }
    };
    match (ipv4, ipv6) {
        (Some(varies), _) => {
            let mut notes = Vec::new();
            if matches!((own, probed), (Some(own), Some(probed)) if own != probed) {
                notes.push("checks disagreed");
            }
            if v6 && ipv6.is_none() {
                notes.push("IPv6 not compared");
            }
            let text = port(varies, "IPv4");
            Some(if notes.is_empty() {
                text
            } else {
                format!("{text} ({})", notes.join("; "))
            })
        }
        // The verdict rests on IPv6 alone.
        (None, Some(false)) => Some(format!("{}; the box needs IPv6 too", port(false, "IPv6"))),
        (None, Some(true)) => Some(port(true, "IPv6")),
        // The daemon says why (`NetworkReport::ports_unknown`).
        (None, None) => match text(p2p, "ports_unknown").as_str() {
            "one_relay_configured" => Some("ports not compared: remote.relays has one relay"),
            "needs_ipv4" => Some("ports not compared: the comparison needs IPv4"),
            "not_compared_yet" => {
                Some("ports not compared yet: devlanes doctor --p2p compares them")
            }
            "comparing" => Some("ports not compared yet: the comparison is running"),
            "did_not_finish" => Some("ports not compared: the comparison ran out of time"),
            "fewer_than_two_answered" => Some("ports not compared: fewer than two relays answered"),
            // The router's mapping may keep the endpoint's own port, which
            // the comparison's new socket does not use.
            "mapping_may_avoid" => Some(
                "a test socket got a new port per destination; the router's mapping may avoid that",
            ),
            _ => None,
        }
        .map(str::to_owned),
    }
}

/// The router line of the peer-to-peer section: the router is asked once
/// when peer-to-peer networking starts, and a box that keeps listening
/// never starts it again, so the line says when. Nothing when it was not
/// asked or did not answer.
fn p2p_router(report: &Value) -> Option<Check> {
    let offered = report.get("port_mapping").and_then(Value::as_bool)?;
    Some(Check::new(
        "p2p",
        Outcome::Ok,
        if offered {
            "when peer-to-peer networking started, the router offered a port mapping"
        } else {
            "when peer-to-peer networking started, the router offered no port mapping"
        },
    ))
}

/// The browser extension's host (`browser`: `{registered, stale, found}`,
/// added by the CLI): the browsers it is registered for, and a warning per
/// registration that runs a program that is gone or another devlanes. A
/// `kept` one, which a build leaves alone, gets a fix for that install, and
/// an `ours` one is this install's own and only out of date.
/// Nothing when no browser was found.
fn browser_checks(browser: &Value) -> Vec<Check> {
    let names =
        |key: &str| -> Vec<String> { list(browser, key).iter().map(display_value).collect() };
    let (registered, stale) = (names("registered"), list(browser, "stale"));
    if names("found").is_empty() {
        return Vec::new();
    }
    let mut checks = vec![if registered.is_empty() {
        Check::new(
            "browser",
            Outcome::Ok,
            "extension host not registered (devlanes setup registers it)",
        )
    } else {
        Check::new(
            "browser",
            Outcome::Ok,
            format!("extension host registered for {}", and_list(&registered)),
        )
    }];
    for entry in stale {
        let why = match (entry["runs"].as_str(), entry["error"].as_str()) {
            (_, Some(error)) => format!("can't be read: {}", clean(error)),
            // This install's own manifest, written by an older devlanes or
            // changed by hand.
            (Some(_), _) if entry["ours"] == true => "is out of date".to_owned(),
            (Some(runs), _) if entry["gone"] == true => {
                format!("runs {}, which is gone", clean(runs))
            }
            (Some(runs), _) => format!("runs {}, another devlanes install", clean(runs)),
            (None, None) => "names a manifest that is missing".to_owned(),
        };
        // A build leaves another install's registration alone, so setup
        // from here wouldn't change it.
        let fix = if entry["kept"] == true {
            "devlanes setup --remove from that install, then devlanes setup from this build"
        } else {
            "devlanes setup"
        };
        checks.push(
            Check::new(
                "browser",
                Outcome::Skip,
                format!("{}'s extension host {why}", text(entry, "browser")),
            )
            .fix(fix),
        );
    }
    checks
}

/// `Chrome`, `Chrome and Brave`, `Chrome, Brave and Edge`.
fn and_list(names: &[String]) -> String {
    match names {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.join(""),
    }
}

/// The WSL distro this CLI runs in (`wsl`: `{distro, version, interop,
/// systemd}`, added by the CLI inside WSL only) and what it changes: interop
/// off, no systemd for `daemon install`, a CA that browsers on Windows do not
/// trust because `tls.trust` leaves out `windows`, and worktrees on Windows
/// drives (`windows_drive_worktrees`, from the daemon).
fn wsl_checks(data: &Value) -> Vec<Check> {
    let wsl = &data["wsl"];
    if !wsl.is_object() {
        return Vec::new();
    }
    let interop = wsl.get("interop").and_then(Value::as_bool) == Some(true);
    let name = match wsl.get("distro").and_then(Value::as_str) {
        Some(distro) => format!("WSL {} ({})", display_value(&wsl["version"]), clean(distro)),
        None => format!("WSL {}", display_value(&wsl["version"])),
    };
    let restart = words::WSL_RESTART;
    let mut checks = vec![if interop {
        Check::new("wsl", Outcome::Ok, format!("{name}, Windows interop on"))
    } else {
        Check::new(
            "wsl",
            Outcome::Skip,
            format!(
                "{name}, Windows interop off: devlanes cannot open URLs in Windows or trust the CA there"
            ),
        )
        .fix(format!(
            "set enabled=true under [interop] in /etc/wsl.conf, {restart}"
        ))
    }];
    if wsl.get("systemd").and_then(Value::as_bool) == Some(false) {
        checks.push(
            Check::new(
                "wsl",
                Outcome::Skip,
                "systemd is not running in this distro, so devlanes daemon install cannot start the daemon with it",
            )
            .fix(format!(
                "set systemd=true under [boot] in /etc/wsl.conf, {restart}"
            )),
        );
    }
    let ca = &data["ca"];
    let windows_listed = list(ca, "trust")
        .iter()
        .any(|entry| text(entry, "store") == "windows");
    if interop && ca.get("present").and_then(Value::as_bool) == Some(true) && !windows_listed {
        checks.push(
            Check::new(
                "wsl",
                Outcome::Skip,
                "browsers on Windows do not trust the CA: tls.trust leaves out windows",
            )
            .fix("add windows to tls.trust in ~/.devlanes/config.yaml, then devlanes setup"),
        );
    }
    for worktree in list(data, "windows_drive_worktrees") {
        checks.push(
            Check::new(
                "wsl",
                Outcome::Skip,
                format!(
                    "{} is on the Windows drive {} ({}): {}",
                    text(worktree, "lane"),
                    text(worktree, "drive"),
                    text(worktree, "path"),
                    words::WINDOWS_DRIVE_COST
                ),
            )
            .fix("move the repository to the Linux filesystem, for example ~/src"),
        );
    }
    checks
}

/// The embedded DNS server of the `resolver` hostname strategy (`dns`:
/// `{tld, listen, running, error, resolver_file}`), and whether the OS sends
/// the TLD's lookups to it. Nothing without that strategy.
fn dns_checks(dns: &Value) -> Vec<Check> {
    if !dns.is_object() {
        return Vec::new();
    }
    let tld = text(dns, "tld");
    let listen = display_value(&dns["listen"]);
    if dns.get("running").and_then(Value::as_bool) != Some(true) {
        return vec![
            Check::new(
                "dns",
                Outcome::Fail,
                format!(
                    "DNS server for .{tld} is not running on {listen}: {}",
                    text(dns, "error")
                ),
            )
            .fix("free that address, then devlanes daemon restart"),
        ];
    }
    let file = &dns["resolver_file"];
    let path = text(file, "path");
    // Only Windows reports an NRPT rule (`kind: nrpt`) in place of the file.
    let nrpt = text(file, "kind") == "nrpt";
    let check = if let Some(error) = file.get("error").and_then(Value::as_str) {
        let what = if nrpt {
            format!("cannot check the NRPT rule for .{tld}")
        } else {
            format!("this OS has no resolver file for .{tld}")
        };
        Check::new("dns", Outcome::Skip, format!("{what}: {}", clean(error)))
    } else if !file.is_object() {
        Check::new(
            "dns",
            Outcome::Ok,
            format!("DNS server for .{tld} on {listen}"),
        )
    } else if file.get("installed").and_then(Value::as_bool) != Some(true) {
        let missing = if nrpt {
            format!("no NRPT rule at {path}")
        } else {
            format!("nothing at {path}")
        };
        Check::new(
            "dns",
            Outcome::Skip,
            format!(".{tld} lookups do not reach the devlanes DNS server: {missing}"),
        )
        .fix("devlanes setup")
    } else if file.get("matches").and_then(Value::as_bool) != Some(true) {
        Check::new(
            "dns",
            Outcome::Skip,
            format!("{path} sends .{tld} lookups elsewhere, not to {listen}"),
        )
        .fix("devlanes setup")
    } else {
        let what = if nrpt { "NRPT rule" } else { "resolver file" };
        Check::new(
            "dns",
            Outcome::Ok,
            format!("DNS server for .{tld} on {listen}, {what} {path}"),
        )
    };
    let mut checks = vec![check];
    if file.get("group_policy").and_then(Value::as_bool) == Some(true) {
        checks.push(Check::new(
            "dns",
            Outcome::Skip,
            format!(
                "Group Policy sets NRPT rules on this machine, so Windows ignores the devlanes rule; ask an administrator for a rule sending .{tld} to {}",
                dns["listen"]
                    .as_str()
                    .and_then(|listen| listen.rsplit_once(':'))
                    .map_or(listen.as_str(), |(ip, _)| ip)
            ),
        ));
    }
    let foreign: Vec<String> = list(file, "foreign").iter().map(display_value).collect();
    if !foreign.is_empty() {
        checks.push(Check::new(
            "dns",
            Outcome::Skip,
            format!(
                "another NRPT rule also covers .{tld} ({}) and may take its lookups",
                foreign.join(", ")
            ),
        ));
    }
    checks
}

/// Seconds a shutdown needs past a unit's stop timeout, to record exits and
/// close state.db.
const SHUTDOWN_MARGIN_S: i64 = 5;

/// Units a doctor line names before it counts the rest.
const NAMED_UNITS: usize = 5;

/// The per-user service (`service`: its manager, file and stop window) and the
/// services whose stop timeout (`stop_timeouts`) does not fit in that window
/// with the shutdown's margin: the service manager kills the daemon before
/// they stopped, which leaves them running.
fn service_checks(data: &Value) -> Vec<Check> {
    let service = &data["service"];
    let Some(window) = int(service, "stop_window_s") else {
        return logon_checks(service);
    };
    let manager = text(service, "manager");
    let installed = service.get("installed").and_then(Value::as_bool) == Some(true);
    let recommended = int(service, "recommended_window_s").unwrap_or(window);
    let mut checks = Vec::new();
    if installed {
        let path = text(service, "path");
        checks.push(if window < recommended {
            let source = if text(service, "window_source") == "default" {
                ", its default"
            } else {
                ""
            };
            Check::new(
                "service",
                Outcome::Skip,
                format!(
                    "the {manager} at {path} gives the daemon {window}s to stop{source}; devlanes now installs {recommended}s"
                ),
            )
            .fix("devlanes daemon install")
        } else {
            Check::new(
                "service",
                Outcome::Ok,
                format!("{manager} at {path}; the daemon gets {window}s to stop"),
            )
        });
    }
    let late: Vec<(String, i64)> = list(data, "stop_timeouts")
        .iter()
        .filter_map(|entry| {
            let seconds = (int(entry, "timeout_ms")? + 999) / 1000;
            (seconds + SHUTDOWN_MARGIN_S > window).then(|| {
                (
                    format!("{}:{}", text(entry, "project"), text(entry, "unit")),
                    seconds,
                )
            })
        })
        .collect();
    let Some(longest) = late.iter().map(|(_, seconds)| *seconds).max() else {
        return checks;
    };
    let mut named: Vec<String> = late
        .iter()
        .take(NAMED_UNITS)
        .map(|(unit, seconds)| format!("{unit} ({seconds}s)"))
        .collect();
    if late.len() > NAMED_UNITS {
        named.push(format!("{} more", late.len() - NAMED_UNITS));
    }
    let units = plural(late.len(), "unit");
    // "can take": the check reads the configured stop timeout, an upper bound,
    // and the shutdown margin flags units whose timeout is just under the window.
    let summary = if installed {
        format!(
            "{units} can take too long to stop for the {window}s the {manager} gives the daemon"
        )
    } else {
        format!(
            "{units} can take too long to stop for the {window}s a {manager} gets by default (devlanes is not installed as a service)"
        )
    };
    let label = if late.len() == 1 { "unit" } else { "units" };
    let fits = recommended - SHUTDOWN_MARGIN_S;
    let fix = if window >= recommended {
        format!(
            "lower services.<name>.stop.timeout to {}s or less",
            window - SHUTDOWN_MARGIN_S
        )
    } else if longest <= fits {
        format!("devlanes daemon install (gives the daemon {recommended}s to stop)")
    } else {
        format!(
            "devlanes daemon install, and lower services.<name>.stop.timeout to {fits}s or less"
        )
    };
    checks.push(
        Check::new("service", Outcome::Skip, summary)
            .detail(format!("{label}: {}", named.join(", ")))
            .fix(fix),
    );
    checks
}

/// A logon start without a stop window (the Windows `Run` entry, whose
/// `service` has `enabled`, `command` and `current`): ok while it is on and
/// runs this devlanes, a warning when Task Manager turned it off or it runs
/// another binary. Nothing when it is not installed or `service` has none of
/// these facts.
fn logon_checks(service: &Value) -> Vec<Check> {
    let Some(enabled) = service.get("enabled").and_then(Value::as_bool) else {
        return Vec::new();
    };
    if service.get("installed").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    let (manager, path) = (text(service, "manager"), text(service, "path"));
    let check = if !enabled {
        Check::new(
            "service",
            Outcome::Skip,
            format!("the {manager} at {path} is turned off in Task Manager's Startup apps"),
        )
        .fix("devlanes daemon install")
    } else if service.get("current").and_then(Value::as_bool) == Some(false) {
        Check::new(
            "service",
            Outcome::Skip,
            format!(
                "the {manager} at {path} runs another devlanes: {}",
                text(service, "command")
            ),
        )
        .fix("devlanes daemon install")
    } else {
        Check::new(
            "service",
            Outcome::Ok,
            format!("{manager} at {path}; the daemon starts at logon"),
        )
    };
    vec![check]
}

/// Whether any doctor check failed; doctor then exits 1. Warnings (a stopped
/// daemon included) do not count.
pub(crate) fn doctor_failed(data: &Value, runtime: &crate::Runtime) -> bool {
    let cx = Ctx {
        mode: runtime.mode,
        color: false,
        runtime,
    };
    doctor_checks(data, &cx)
        .iter()
        .any(|check| check.outcome == Outcome::Fail)
}

/// Windows' reserved TCP port ranges (`reserved_ports`: `{ranges, pool,
/// pool_overlaps, lanes, proxy, mirrored, error, spawn_denied, command}`),
/// which no program can bind. New lanes skip them, so an overlap with
/// `ports.range` is only noted; a lane port, proxy port or mirrored port inside
/// one is a warning. `spawn_denied` (Windows refused to start `netsh`) is a
/// warning of its own, since lane services would be refused the same way.
/// Only Windows reports the fact.
fn reserved_port_checks(reserved: &Value) -> Vec<Check> {
    if !reserved.is_object() {
        return Vec::new();
    }
    let command = text(reserved, "command");
    let ranges = |key: &str| -> Vec<String> {
        list(reserved, key)
            .iter()
            .map(|range| match (int(range, "start"), int(range, "end")) {
                (Some(start), Some(end)) if start == end => start.to_string(),
                (Some(start), Some(end)) => format!("{start}-{end}"),
                _ => display_value(range),
            })
            .collect()
    };
    let mut checks = Vec::new();
    if reserved["spawn_denied"].as_bool() == Some(true) {
        checks.push(
            Check::new(
                "ports",
                Outcome::Skip,
                "Windows refused to let devlanes start netsh, so it may not be allowed to start any program",
            )
            .fix("an antivirus or application control may restrict devlanes.exe; mark it as trusted there"),
        );
    }
    if reserved.get("ranges").is_none() {
        checks.push(
            Check::new(
                "ports",
                Outcome::Skip,
                format!(
                    "cannot read the Windows reserved port ranges: {}",
                    clean(&text(reserved, "error"))
                ),
            )
            .fix(command.clone()),
        );
        return checks;
    }
    for entry in list(reserved, "lanes") {
        let ports: Vec<String> = list(entry, "ports").iter().map(display_value).collect();
        let lane = text(entry, "lane");
        checks.push(
            Check::new(
                "ports",
                Outcome::Skip,
                format!(
                    "{lane} has {} {} in a Windows reserved port range, which cannot be bound",
                    if ports.len() == 1 { "port" } else { "ports" },
                    ports.join(", ")
                ),
            )
            .fix(format!(
                "devlanes lane clean {lane} (runs its teardown and deletes its data folder) gives it new ports on its next start; {command} lists the ranges"
            )),
        );
    }
    for entry in list(reserved, "proxy") {
        let kind = if entry.get("fallback").and_then(Value::as_bool) == Some(true) {
            "fallback port"
        } else {
            "port"
        };
        checks.push(
            Check::new(
                "ports",
                Outcome::Skip,
                format!(
                    "the {} proxy {kind} {} is in a Windows reserved port range",
                    text(entry, "listener"),
                    display_value(&entry["port"])
                ),
            )
            .fix(format!(
                "{command} lists them; set proxy ports outside them in ~/.devlanes/config.yaml"
            )),
        );
    }
    let mirrored: Vec<String> = list(reserved, "mirrored")
        .iter()
        .map(display_value)
        .collect();
    if !mirrored.is_empty() {
        checks.push(
            Check::new(
                "ports",
                Outcome::Skip,
                format!(
                    "mirrored {} {} in a Windows reserved port range and cannot be bound here",
                    if mirrored.len() == 1 { "port" } else { "ports" },
                    mirrored.join(", ")
                ),
            )
            .fix(command.clone()),
        );
    }
    if let Some(error) = reserved.get("error").and_then(Value::as_str) {
        checks.push(
            Check::new(
                "ports",
                Outcome::Skip,
                format!(
                    "some Windows reserved port ranges could not be read: {}",
                    clean(error)
                ),
            )
            .fix(command.clone()),
        );
    }
    if checks.is_empty() {
        let overlaps = ranges("pool_overlaps");
        let message = if overlaps.is_empty() {
            "no Windows reserved port range overlaps ports.range or the proxy ports".to_owned()
        } else {
            let pool = &reserved["pool"];
            format!(
                "new lanes skip the Windows reserved ports in ports.range {}-{} ({})",
                display_value(&pool["start"]),
                display_value(&pool["end"]),
                overlaps.join(", ")
            )
        };
        checks.push(Check::new("ports", Outcome::Ok, message));
    }
    checks
}

/// Facts only Windows reports, as warnings: the daemon (`elevated`) or this
/// terminal (`terminal.elevated`) running as administrator, which every unit
/// the daemon starts inherits, and a terminal whose job ends what it started
/// when it closes (`terminal.job_kills_on_close`), a daemon started from it
/// included.
fn elevation_checks(data: &Value) -> Vec<Check> {
    let set = |value: &Value| value.as_bool() == Some(true);
    let terminal = &data["terminal"];
    let mut checks = Vec::new();
    if set(&data["elevated"]) {
        checks.push(
            Check::new(
                "daemon",
                Outcome::Skip,
                "the daemon runs as administrator, and so does every unit it starts",
            )
            .fix("devlanes daemon restart from a terminal that is not elevated"),
        );
    }
    if set(&terminal["elevated"]) {
        checks.push(
            Check::new(
                "terminal",
                Outcome::Skip,
                "this terminal runs as administrator; a daemon it starts runs every unit that way",
            )
            .fix("run devlanes from a terminal that is not elevated"),
        );
    }
    if set(&terminal["job_kills_on_close"]) {
        checks.push(
            Check::new(
                "terminal",
                Outcome::Skip,
                "this terminal ends the processes it started when it closes, so a daemon started here stops with it",
            )
            .fix("start the daemon from another terminal"),
        );
    }
    checks
}

/// The daemon's `shell` (`{path}`, Windows only): the Git for Windows `sh.exe`
/// that runs `run:` strings and `ready.cmd` checks, or null when none was found.
fn shell_checks(shell: &Value) -> Vec<Check> {
    if !shell.is_object() {
        return Vec::new();
    }
    vec![match shell.get("path").and_then(Value::as_str) {
        Some(path) => Check::new("shell", Outcome::Ok, format!("run strings use {path}")),
        None => Check::new(
            "shell",
            Outcome::Fail,
            "Git for Windows was not found, so units with run strings and ready.cmd checks cannot start",
        )
        .fix("install Git for Windows (https://gitforwindows.org), then devlanes daemon restart"),
    }]
}

/// `home_check` (`{path, exists, mode, problem, fix?}`) from the CLI's own checks.
fn home_checks(home: &Value) -> Vec<Check> {
    if !home.is_object() {
        return Vec::new();
    }
    let path = text(home, "path");
    let check = match home.get("problem").and_then(Value::as_str) {
        _ if home.get("exists").and_then(Value::as_bool) == Some(false) => Check::new(
            "home",
            Outcome::Ok,
            format!("{path} does not exist yet; the first command creates it"),
        ),
        None => Check::new("home", Outcome::Ok, format!("{path} is private")),
        Some("mode") => Check::new(
            "home",
            Outcome::Skip,
            format!(
                "{path} has mode {}; the daemon makes it 0700 when it starts",
                text(home, "mode")
            ),
        )
        .fix(format!("chmod 700 {}", crate::shell_quote(&path))),
        // An empty one comes without a fix: the daemon tightens it.
        Some("acl") => match home.get("fix").and_then(Value::as_str) {
            Some(fix) => Check::new(
                "home",
                Outcome::Fail,
                format!("devlanes refuses {path}: other accounts can access it"),
            )
            .fix(clean(fix)),
            None => Check::new(
                "home",
                Outcome::Skip,
                format!(
                    "other accounts can access {path}; the daemon makes it private when it starts"
                ),
            ),
        },
        Some(problem) => Check::new(
            "home",
            Outcome::Fail,
            format!(
                "devlanes refuses {path}: {}",
                match problem {
                    "owner" => "another user owns it",
                    "symlink" => "it is a symlink",
                    "reparse_point" => "it is a symlink or junction",
                    "not_a_directory" => "it is not a directory",
                    _ => "it cannot be read",
                }
            ),
        )
        .fix("point DEVLANES_HOME at a directory you own, or fix that path by hand"),
    };
    vec![check]
}

/// Docker and Compose from the daemon's `infra` facts.
fn docker_checks(data: &Value) -> Vec<Check> {
    let mut checks = Vec::new();
    let docker = &data["infra"]["docker"];
    let reachable = docker.get("reachable").and_then(Value::as_bool) == Some(true);
    checks.push(if reachable {
        Check::new(
            "docker",
            Outcome::Ok,
            format!("Docker {}", display_value(&docker["version"])),
        )
    } else {
        Check::new("docker", Outcome::Skip, "Docker is not reachable")
            .fix("start Docker; only projects with infra need it")
    });
    let compose = &data["infra"]["compose"];
    if compose.get("version").is_some() {
        checks.push(
            if compose
                .get("supports_lane_overrides")
                .and_then(Value::as_bool)
                == Some(false)
            {
                Check::new(
                    "docker",
                    Outcome::Skip,
                    format!(
                        "Compose {} cannot apply per-lane overrides",
                        text(compose, "version")
                    ),
                )
                .fix("upgrade Docker Compose")
            } else {
                Check::new(
                    "docker",
                    Outcome::Ok,
                    format!("Compose {}", text(compose, "version")),
                )
            },
        );
    } else if compose.get("error").is_some() && reachable {
        // Without Docker, Compose fails for the same reason; one check says it.
        checks.push(
            Check::new(
                "docker",
                Outcome::Skip,
                format!("Compose unavailable ({})", display_value(&compose["error"])),
            )
            .fix("install the Docker Compose plugin"),
        );
    }
    checks
}

/// CA, trust, route warnings, hosts file, DNS, user config, daemon counts and
/// release.
fn tls_and_hosts_checks(data: &Value, running: bool) -> Vec<Check> {
    let mut checks = Vec::new();
    let ca = &data["ca"];
    if ca.get("pending").and_then(Value::as_bool) == Some(true) {
        checks.push(Check::new(
            "tls",
            Outcome::Ok,
            "no CA yet; the daemon creates one when it starts",
        ));
    } else if ca.get("present").and_then(Value::as_bool) == Some(true) {
        checks.push(Check::new(
            "tls",
            Outcome::Ok,
            format!("CA at {}", display_value(&ca["path"])),
        ));
        // `[{store, state, reason?}]`, added by the CLI from this user's stores.
        for entry in list(ca, "trust") {
            let store = text(entry, "store");
            checks.push(match text(entry, "state").as_str() {
                "trusted" => Check::new("tls", Outcome::Ok, format!("CA trusted by {store}")),
                "untrusted" => {
                    Check::new("tls", Outcome::Fail, format!("CA not trusted by {store}"))
                        .fix("devlanes setup")
                }
                _ => Check::new(
                    "tls",
                    Outcome::Skip,
                    match entry.get("reason").and_then(Value::as_str) {
                        Some(reason) => format!(
                            "cannot tell whether {store} trusts the CA: {}",
                            clean(reason)
                        ),
                        None => format!("cannot tell whether {store} trusts the CA"),
                    },
                ),
            });
        }
        // A CA from before name constraints stays until the user recreates it.
        if let Some(hint) = ca.get("hint").and_then(Value::as_str) {
            let check = Check::new("tls", Outcome::Skip, hint);
            checks.push(match ca.get("fix").and_then(Value::as_str) {
                Some(fix) => check.fix(fix),
                None => check,
            });
        }
        // Written by the daemon next to bundle.pem when it starts; only JVMs lose
        // the devlanes root.
        if let Some(error) = ca.get("truststore_error").and_then(Value::as_str) {
            checks.push(
                Check::new(
                    "tls",
                    Outcome::Skip,
                    format!(
                        "no Java trust store, so JVMs do not trust the CA: {}",
                        clean(error)
                    ),
                )
                .fix("devlanes daemon restart"),
            );
        }
    } else if ca.is_object() {
        checks.push(
            Check::new(
                "tls",
                Outcome::Fail,
                format!("no CA: {}", text(ca, "error")),
            )
            .fix("devlanes setup"),
        );
    }
    // Routed hosts the CA cannot certify: HTTPS fails for them, plain HTTP works.
    for warning in list(data, "ca_warnings") {
        let warning_data = &warning["data"];
        let line = words::lane_warning(&text(warning, "code"), warning_data);
        let lane = text(warning_data, "lane");
        let unit = text(warning_data, "unit");
        let owner = match (lane.is_empty(), unit.is_empty()) {
            (false, false) => format!(" ({lane}:{unit})"),
            (false, true) => format!(" ({lane})"),
            _ => String::new(),
        };
        let check = Check::new("tls", Outcome::Skip, format!("{line}{owner}"));
        checks.push(match warning_data.get("fix").and_then(Value::as_str) {
            Some(fix) => check.fix(clean(fix)),
            None => check,
        });
    }
    // Hostnames two lanes claim, invalid ones, and entries the proxy dropped.
    for line in super::lanes::route_warnings(data) {
        checks.push(Check::new("proxy", Outcome::Skip, line));
    }
    let hosts = &data["hosts"];
    // Without a daemon only the helper's version is known.
    if hosts.is_object() && hosts.get("mode").is_none() {
        checks.extend(helper_check(hosts));
    } else if text(hosts, "state") == "native" {
        checks.push(native_hosts_check(hosts));
    } else if hosts.is_object() {
        let mode = text(hosts, "mode");
        let probe = hosts
            .get("probe")
            .and_then(Value::as_str)
            .map_or("not probed".into(), |probe| {
                format!("resolver {}", probe.replace('_', " "))
            });
        if let Some(error) = hosts.get("last_error").filter(|e| e.is_object()) {
            let code = text(error, "code");
            let check = Check::new(
                "hosts",
                Outcome::Fail,
                format!("/etc/hosts fallback {mode}: {}", text(error, "message")),
            );
            checks.push(match code.as_str() {
                "hosts_file_refused" => check.fix("fix the devlanes markers in /etc/hosts by hand"),
                _ => check.fix("devlanes setup"),
            });
        } else {
            let state = match (text(hosts, "state").as_str(), int(hosts, "names")) {
                ("applied", Some(names)) => format!("{names} names written"),
                ("idle", _) => "nothing written".into(),
                (other, _) => other.to_owned(),
            };
            checks.push(Check::new(
                "hosts",
                Outcome::Ok,
                format!("/etc/hosts fallback {mode}, {probe}, {state}"),
            ));
        }
        if let Some(error) = hosts.get("tld_error").filter(|e| e.is_object()) {
            checks.push(Check::new(
                "hosts",
                Outcome::Skip,
                format!(
                    "{}; only .localhost names are written",
                    text(error, "message")
                ),
            ));
        }
        if let Some(check) = helper_check(hosts) {
            checks.push(check);
        }
    }
    checks.extend(dns_checks(&data["dns"]));
    checks.extend(user_config_checks(&data["user_config"]));
    if running {
        checks.push(Check::new(
            "daemon",
            Outcome::Ok,
            format!(
                "{} loaded, {}",
                count(data, "projects", "project"),
                count(data, "subscribers", "event subscriber")
            ),
        ));
    }
    if let Some(release) = data.get("release").filter(|r| r.is_object()) {
        checks.extend(release_checks(release));
    }
    checks
}

/// The hosts status Windows reports (`state: native`, with `mode` and the
/// startup `probe`): devlanes never writes the hosts file there, so the probe
/// is the whole story. Windows 11 answers `*.localhost` itself; Windows Server
/// does not.
fn native_hosts_check(hosts: &Value) -> Check {
    match hosts.get("probe").and_then(Value::as_str) {
        Some("loopback") => Check::new(
            "hosts",
            Outcome::Ok,
            "*.localhost resolves to loopback; no hosts file entries needed",
        ),
        None => Check::new(
            "hosts",
            Outcome::Ok,
            format!(
                "hosts file fallback {}; devlanes writes no hosts file entries on Windows",
                text(hosts, "mode")
            ),
        ),
        Some(probe) => Check::new(
            "hosts",
            Outcome::Skip,
            format!(
                "a test lookup of a *.localhost name {} at daemon start, and devlanes does not write the hosts file on Windows",
                if probe == "not_loopback" {
                    "answered with an address that is not loopback"
                } else {
                    "failed"
                }
            ),
        )
        .fix("add the lane hostnames to %SystemRoot%\\System32\\drivers\\etc\\hosts from an elevated shell, or set hostnames.resolver: resolver and hostnames.tld, then devlanes setup"),
    }
}

/// `hosts.helper` (`{state, level, installed, revision, required, fix}`, `null`
/// before the daemon checked it). A failed write that already blames the outdated
/// helper says the same, so it is not repeated.
fn helper_check(hosts: &Value) -> Option<Check> {
    let helper = hosts.get("helper").filter(|helper| helper.is_object())?;
    if text(&hosts["last_error"], "code") == "helper_revision_outdated" {
        return None;
    }
    if text(helper, "level") == "ok" {
        return Some(Check::new(
            "hosts",
            Outcome::Ok,
            format!("hosts helper {}", text(helper, "installed")),
        ));
    }
    let fix = helper
        .get("fix")
        .and_then(Value::as_str)
        .map_or_else(|| "devlanes setup".to_owned(), clean);
    Some(Check::new("hosts", Outcome::Skip, words::helper_outdated(helper)).fix(fix))
}

/// `user_config` (`{path, valid, error {message, file, line, column}, warnings}`):
/// an invalid file fails with its location; ignored settings warn.
fn user_config_checks(config: &Value) -> Vec<Check> {
    if !config.is_object() {
        return Vec::new();
    }
    let path = text(config, "path");
    let mut checks = Vec::new();
    if config.get("valid").and_then(Value::as_bool) == Some(false) {
        let error = &config["error"];
        let file = match text(error, "file") {
            file if file.is_empty() => path.clone(),
            file => file,
        };
        let location = match (int(error, "line"), int(error, "column")) {
            (Some(line), Some(column)) => format!("{file}:{line}:{column}"),
            (Some(line), None) => format!("{file}:{line}"),
            _ => file,
        };
        checks.push(
            Check::new(
                "config",
                Outcome::Fail,
                format!("user config {location}: {}", text(error, "message")),
            )
            .fix(format!("edit {path}, then devlanes daemon restart")),
        );
    } else {
        checks.push(Check::new(
            "config",
            Outcome::Ok,
            format!("user config {path}"),
        ));
    }
    for warning in list(config, "warnings") {
        checks.push(Check::new(
            "config",
            Outcome::Skip,
            format!(
                "user config {}: {}",
                text(warning, "path"),
                text(warning, "message")
            ),
        ));
    }
    checks
}

/// The `release` facts the client adds to doctor: this binary, how it was
/// installed and the path that runs the install, a version difference with
/// the daemon, and the daemon's release check: its mode, where it reads
/// releases, the latest release and how far this binary is behind it.
fn release_checks(release: &Value) -> Vec<Check> {
    let version = text(release, "version");
    let build = match release.get("build").and_then(Value::as_str) {
        Some("local") | None => "local build".to_owned(),
        Some(build) => format!("release build {build}"),
    };
    let mut checks = vec![Check::new(
        "release",
        Outcome::Ok,
        // `a standalone binary in DIR` and `a source checkout` describe the binary.
        match text(release, "install_method") {
            how if how.starts_with("a ") => format!("devlanes {version} ({build}), {how}"),
            how => format!("devlanes {version} ({build}), installed with {how}"),
        },
    )];
    let entry = text(release, "entry");
    if !entry.is_empty() {
        checks.push(Check::new(
            "release",
            Outcome::Ok,
            format!("runs from {entry}"),
        ));
    }
    let daemon = text(release, "daemon_version");
    if !daemon.is_empty() && daemon != version {
        checks.push(
            Check::new(
                "release",
                Outcome::Skip,
                format!("the daemon runs {daemon}, this CLI is {version}"),
            )
            .fix("devlanes daemon restart when convenient (it stops services)"),
        );
    }
    let latest = release.get("latest").and_then(Value::as_str);
    let checked = release
        .get("checked_at")
        .and_then(Value::as_u64)
        .map(|ms| format!(", checked {}", ago(ms)))
        .unwrap_or_default();
    // `, read from npm, updates.mode: notify`: where the daemon reads releases
    // and what it does about them.
    let mut how = String::new();
    if let Some(source) = release.get("source").and_then(Value::as_str) {
        how.push_str(&format!(", read from {source}"));
    }
    if let Some(mode) = release.get("mode").and_then(Value::as_str) {
        how.push_str(&format!(", updates.mode: {mode}"));
    }
    let check = match release.get("check").and_then(Value::as_str) {
        Some("off") => Check::new(
            "release",
            Outcome::Ok,
            match release.get("check_off_reason").and_then(Value::as_str) {
                Some("config") => "release checks are off (updates.mode: disable)",
                Some("env") => "release checks are off (DEVLANES_NO_UPDATE_CHECK)",
                Some("ci") => "release checks are off in CI",
                Some("debug_build") => "release checks are off in debug builds",
                Some("local") => {
                    "release checks are off for a project dependency; its manifest sets the version"
                }
                Some("source") => "release checks are off for a build from a checkout",
                _ => "release checks are off",
            },
        ),
        Some("ok") if release.get("update_available").and_then(Value::as_bool) == Some(true) => {
            let breaking = match release.get("bump").and_then(Value::as_str) {
                Some("minor") => " with breaking changes",
                _ => "",
            };
            Check::new(
                "release",
                Outcome::Skip,
                format!(
                    "devlanes {} is available{breaking}{how}{checked}",
                    latest.unwrap_or("?")
                ),
            )
            .fix(text(release, "command"))
        }
        Some("ok") => Check::new(
            "release",
            Outcome::Ok,
            format!("latest release {}{how}{checked}", latest.unwrap_or("?")),
        ),
        _ => Check::new("release", Outcome::Ok, format!("no release check yet{how}")),
    };
    checks.push(check);
    checks.extend(old_copy_checks(&release["old_copies"]));
    checks
}

/// Facts only Windows reports: `devlanes.exe.old-*` copies that `install.ps1`
/// left behind, which doctor deleted or kept because they still run.
fn old_copy_checks(copies: &Value) -> Vec<Check> {
    let mut checks = Vec::new();
    let removed = list(copies, "removed");
    if !removed.is_empty() {
        checks.push(Check::new(
            "release",
            Outcome::Ok,
            format!(
                "deleted {} old executable{} left by an upgrade",
                removed.len(),
                if removed.len() == 1 { "" } else { "s" }
            ),
        ));
    }
    for path in list(copies, "in_use") {
        checks.push(Check::new(
            "release",
            Outcome::Ok,
            format!(
                "old executable {} still runs; doctor deletes it after devlanes daemon restart",
                display_value(path)
            ),
        ));
    }
    checks
}

/// `remote ls`: the generic tree, with each mirrored port's `last_error` on one
/// line (`last_error: <message> (<reason>, 5m ago)`) and left out when there is none.
/// The box's `registry`, `box`, `proxy` and `suffixes` are for the TUI and
/// `--json`: the tree has its mirrored ports, routes and warnings already.
/// `connected_since_ms` reads `connected_since: 5m ago`. A skipped lane gets
/// a `note` naming the lane in use and how to switch, `chosen_lanes` reads
/// `chosen`, and this machine's lanes a box lane is in use instead of are
/// listed with a note.
pub(super) fn host_list(data: &Value) -> Vec<String> {
    let mut data = data.clone();
    if let Some(fields) = data.as_object_mut()
        && let Some(yielded) = fields.remove("yielded_local_lanes")
    {
        let notes: Vec<Value> = yielded
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| {
                let lane = text(entry, "lane");
                json!({
                    "lane": lane,
                    "note": format!(
                        "{}'s lane is in use instead. devlanes remote use --local {lane} switches back.",
                        text(entry, "winner")
                    ),
                })
            })
            .collect();
        if !notes.is_empty() {
            fields.insert("local_lanes_not_in_use".into(), Value::Array(notes));
        }
    }
    for item in data
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let host = text(item, "host");
        let Some(fields) = item.as_object_mut() else {
            continue;
        };
        // The box's devlanes release is the one fact of its handshake worth a line.
        if let Some(version) = fields
            .get("box")
            .and_then(|about| about.get("version"))
            .and_then(Value::as_str)
            .map(|version| Value::String(format!("devlanes {version}")))
        {
            fields.insert("version".into(), version);
        }
        for key in ["registry", "box", "proxy", "suffixes"] {
            fields.remove(key);
        }
        if let Some(chosen) = fields.remove("chosen_lanes")
            && chosen.as_array().is_some_and(|lanes| !lanes.is_empty())
        {
            fields.insert("chosen".into(), chosen);
        }
        for skipped in fields
            .get_mut("skipped_lanes")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let note = skipped_note(&host, skipped);
            if let Some(entry) = skipped.as_object_mut() {
                // The note says all of these in words.
                for key in [
                    "box",
                    "reason",
                    "cause",
                    "winner",
                    "winner_lane",
                    "can_use",
                    "holds",
                    "compose_project",
                    "containers",
                ] {
                    entry.remove(key);
                }
                entry.insert("note".into(), Value::String(note));
            }
        }
        if let Some(since) = fields.remove("connected_since_ms")
            && let Some(ms) = since.as_u64()
        {
            fields.insert("connected_since".into(), Value::String(ago(ms)));
        }
        // A time, so the wait is right whenever this runs.
        if let Some(at) = fields.remove("pairing_retry_at_ms")
            && let Some(wait) = until(&at)
        {
            fields.insert(
                "pairing_paused".into(),
                Value::String(format!("the box takes codes again in {wait}")),
            );
        }
    }
    let ports = data
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get_mut("ports").and_then(Value::as_array_mut))
        .flatten();
    for port in ports {
        let Some(fields) = port.as_object_mut() else {
            continue;
        };
        let Some(error) = fields.remove("last_error").filter(Value::is_object) else {
            continue;
        };
        let mut about = vec![text(&error, "reason")];
        about.extend(error.get("at_ms").and_then(Value::as_u64).map(ago));
        about.retain(|part| !part.is_empty());
        let line = if about.is_empty() {
            text(&error, "message")
        } else {
            format!("{} ({})", text(&error, "message"), about.join(", "))
        };
        fields.insert("last_error".into(), Value::String(line));
    }
    tree(&data)
}

/// The `remote ls` note of a lane box `host` skips: why, from the daemon's
/// `reason`, and the command that switches to it, or what to do first while
/// a lane running here keeps the hostnames.
fn skipped_note(host: &str, skipped: &Value) -> String {
    let lane = crate::shell_quote(&text(skipped, "lane"));
    let host = crate::shell_quote(host);
    let reason = super::clean(&text(skipped, "reason"));
    match skipped.get("can_use").and_then(Value::as_bool) {
        Some(true) => {
            format!("not mirrored because {reason}. devlanes remote use {host} {lane} switches.")
        }
        Some(false) => {
            let (_, stop) = super::words::local_hold(skipped, &text(skipped, "winner_lane"));
            format!(
                "not mirrored because {reason}. {stop} Then run devlanes remote use {host} {lane}."
            )
        }
        // A daemon from before lane choices.
        None => format!("not mirrored because {reason}"),
    }
}

/// `remote disconnect`: the boxes disconnected, and for each one forgotten
/// what its name now means. A box's name comes from its host name, which
/// often resolves on a LAN, so typing it again would try SSH, or a
/// `remote.boxes` entry of that name.
pub(super) fn remote_disconnect(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let names = |key: &str| -> Vec<&str> {
        data.get(key)
            .and_then(Value::as_array)
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    };
    let forgotten = names("forgotten");
    if cx.mode == crate::OutputMode::Plain || forgotten.is_empty() {
        return tree(data);
    }
    let mut lines: Vec<String> = names("disconnected")
        .into_iter()
        .filter(|name| !forgotten.contains(name))
        .map(|name| format!("disconnected: {}", clean(name)))
        .collect();
    let tick = if cx.agent() { "`" } else { "" };
    lines.extend(forgotten.into_iter().map(|name| {
        format!(
            "forgot {}; connecting to it again needs a new ticket, and \
             {tick}devlanes remote connect {}{tick} would now take it as an SSH host or a \
             remote.boxes entry of that name",
            clean(name),
            crate::shell_quote(name)
        )
    }));
    lines
}

/// `remote use`: where the lane's hostnames come from now, and the lane that
/// no longer serves them.
pub(super) fn remote_use(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let lane = text(data, "lane");
    let host = data.get("host").and_then(Value::as_str);
    let previous = data.get("previous").and_then(Value::as_str);
    let outcome = UseOutcome::of_reply(data);
    if cx.agent() {
        let (mirrored, pending, extra) = match outcome {
            UseOutcome::Mirrored => (true, false, ""),
            UseOutcome::Pending(WaitsFor::Connect) => (false, true, " waits_for=connect"),
            UseOutcome::Pending(WaitsFor::Mirror) => (false, true, " waits_for=mirror"),
            UseOutcome::NothingToMirror => (false, false, " nothing_to_mirror=true"),
            UseOutcome::NotMirrored => (false, false, ""),
        };
        return vec![format!(
            "remote use lane={lane} from={} previous={} mirrored={mirrored} pending={pending}{extra}",
            host.unwrap_or("local"),
            previous.unwrap_or("local")
        )];
    }
    let from = host.map_or_else(|| "this machine".to_owned(), str::to_owned);
    let owner = host.map_or_else(|| "this machine's".to_owned(), |host| format!("{host}'s"));
    match outcome {
        UseOutcome::Mirrored => {}
        UseOutcome::Pending(WaitsFor::Connect) => {
            return vec![format!("{lane} will come from {from} once it connects.")];
        }
        UseOutcome::Pending(WaitsFor::Mirror) => {
            return vec![format!(
                "{lane} will come from {from} once this machine mirrors it."
            )];
        }
        UseOutcome::NothingToMirror => {
            return vec![format!(
                "{owner} {lane} is chosen, but it has nothing this machine mirrors: no service, container or external port."
            )];
        }
        UseOutcome::NotMirrored => {
            return vec![format!(
                "{owner} {lane} is chosen but not mirrored yet. devlanes remote ls shows why."
            )];
        }
    }
    let mut lines = if previous == host {
        vec![format!("{lane} already comes from {from}.")]
    } else {
        let before = match previous {
            Some(previous) => format!("{previous}'s lane is no longer mirrored."),
            None => "This machine's lane gets the hostnames back when it starts.".to_owned(),
        };
        vec![format!("{lane} now comes from {from}. {before}")]
    };
    for replaced in data
        .get("replaced")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        lines.push(format!(
            "The choice of {}'s {} is deleted, since it clashes.",
            text(replaced, "host"),
            text(replaced, "lane")
        ));
    }
    lines
}

/// `remote connect`: after pairing by ticket, the name the box is kept
/// under, then the link's state.
pub(super) fn connect(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let Some(paired) = data.get("paired") else {
        return tree(data);
    };
    let mut lines = paired_lines(paired, cx);
    let mut state = data.clone();
    if let Some(fields) = state.as_object_mut() {
        fields.remove("paired");
    }
    lines.extend(tree(&state));
    lines
}

/// The name a box paired by ticket is kept under (`paired: {name, kept,
/// name_ignored, held_by_pairing}`), the earlier pairing that holds the name
/// it would have had, and the command that connects it again. The box chose
/// the name, which may equal an SSH alias of the user's, so it gets lines
/// of its own.
pub(super) fn paired_lines(paired: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let name = text(paired, "name");
    let kept = paired.get("kept").and_then(Value::as_bool) == Some(true);
    let ignored = paired.get("name_ignored").and_then(Value::as_bool) == Some(true);
    let again = format!("devlanes remote connect {}", crate::shell_quote(&name));
    let tick = if cx.agent() { "`" } else { "" };
    // The name this box would have had, held by another box paired by
    // ticket; often this box itself under an earlier key.
    let held = paired
        .get("held_by_pairing")
        .and_then(Value::as_str)
        .filter(|held| !held.is_empty())
        .map(|held| {
            // The name this pairing asked for is the stored one without the
            // daemon's `-2` to `-9`; the holder keeps its own spelling.
            let wanted = name
                .rsplit_once('-')
                .filter(|(_, n)| matches!(n.as_bytes(), [b'2'..=b'9']))
                .map_or(held, |(base, _)| base);
            // A re-pair of the same key keeps its name, so forgetting the
            // holder alone leaves this box under the suffix.
            format!(
                "{shown} is kept by an earlier pairing; if that was this box before its key \
                 changed, forget it with {tick}devlanes remote disconnect {quoted} --forget{tick}. \
                 This box stays {name}; to have it as {wanted}, forget {name} too and pair again \
                 with a new ticket.",
                shown = clean(held),
                quoted = crate::shell_quote(held),
                wanted = clean(wanted),
            )
        });
    if cx.agent() {
        let mut lines = vec![format!(
            "paired box={name} kept={kept}{}: `{again}` connects to it again without a ticket",
            if ignored { " name_ignored=true" } else { "" }
        )];
        lines.extend(held);
        return lines;
    }
    let mut lines = vec![
        match (kept, ignored) {
            (true, true) => format!(
                "this machine was already paired with the box and keeps its name {name}; --name \
                 was ignored"
            ),
            (true, false) => {
                format!("this machine was already paired with the box and keeps its name {name}")
            }
            (false, _) => format!("paired; this machine keeps the box as {name}"),
        },
        format!("to connect to it again: {again}"),
    ];
    if let Some(held) = held {
        lines.insert(1, held);
    }
    lines
}

/// The error for a `remote.pair` answer with neither a code nor a ticket:
/// `pairing_paused` when it says codes are paused (with the ticket's
/// reason when it gave one), else `pairing_empty`. This release's daemon
/// answers both cases as errors; printing such an answer would leave a
/// script an empty code and a person or agent nothing to do.
pub fn nothing_minted(data: &Value) -> Option<RpcError> {
    if data.get("code").is_some() || data.get("ticket").is_some() {
        return None;
    }
    Some(match data.get("code_paused_ms").and_then(Value::as_u64) {
        Some(wait) => RpcError::new(
            "pairing_paused",
            json!({"retry_after_ms": wait, "ticket_error": data.get("ticket_error")}),
            crate::exit::DAEMON,
        ),
        None => RpcError::new("pairing_empty", json!({}), crate::exit::FAILED),
    })
}

/// `daemon pair`: the ticket and the code, and what to run on the other
/// machine. Plain output is one line for scripts: the code, or the ticket
/// when only a ticket was asked for. Agents get one line saying what to ask
/// the user. The ticket stands on a line of its own, so it copies whole.
pub(super) fn daemon_pair(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    // `devlanes` turns such an answer into this error before rendering;
    // a caller that renders it anyway gets the same words and no empty code.
    if let Some(error) = nothing_minted(data) {
        return if cx.mode == crate::OutputMode::Plain {
            Vec::new()
        } else {
            vec![words::error_message(&error).0]
        };
    }
    let code = data.get("code").and_then(Value::as_str).map(clean);
    let ticket = data.get("ticket").and_then(Value::as_str).map(clean);
    // Wrong codes paused codes, and the ticket went out alone.
    let paused = data
        .get("code_paused_ms")
        .and_then(Value::as_u64)
        .map(|ms| {
            plural(
                usize::try_from(ms.div_ceil(60_000).max(1)).unwrap_or(usize::MAX),
                "minute",
            )
        });
    if cx.mode == crate::OutputMode::Plain {
        // A ticket without a code was asked for alone, or went out while
        // codes are paused: never an empty line.
        return match (code, ticket) {
            (None, Some(ticket)) => vec![ticket],
            (code, _) => vec![code.unwrap_or_default()],
        };
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    // Whole minutes, rounded up.
    let valid = data
        .get("expires_at_ms")
        .and_then(Value::as_u64)
        .map(|expires| expires.saturating_sub(now).div_ceil(60_000).max(1));
    // `devlanes` adds these: the tunnel reads the user config, and the
    // login start is this user's.
    let unpaired = data.get("require_pairing").and_then(Value::as_bool) == Some(false);
    let not_at_login =
        ticket.is_some() && data.get("starts_at_login").and_then(Value::as_bool) == Some(false);
    let with_code = code
        .as_ref()
        .map(|code| format!("devlanes remote connect <box> --code {code}"));
    // Why a code came without a ticket: the daemon says, and one that
    // says nothing predates tickets.
    let no_ticket = match (&ticket, data.get("ticket_error")) {
        (Some(_), _) => None,
        (None, Some(error)) if text(error, "code") == "ticket_not_ready" => {
            Some(format!("no ticket yet: {}", text(error, "message")))
        }
        (None, Some(error)) => Some(format!("no ticket: {}", text(error, "message"))),
        (None, None) => Some(format!(
            "{OLD_DAEMON_NO_TICKETS}; devlanes daemon restart starts this release's daemon"
        )),
    };
    let valid_for = valid
        .map(|valid| format!(" valid_for={valid}m"))
        .unwrap_or_default();
    if cx.agent() {
        let mut line = match (&ticket, &code, &with_code) {
            (Some(ticket), _, _) => format!(
                "pairing ticket={ticket}{valid_for} single_use: show the user the ticket whole, \
                 on a line of its own, and ask them to run `devlanes remote connect <ticket>` \
                 on their other machine."
            ),
            (None, Some(code), Some(connect)) => format!(
                "pairing code {code}{valid_for} single_use: ask the user to run `{connect}` on \
                 their machine. <box> is this machine's SSH host or remote.boxes name."
            ),
            // Neither: `nothing_minted` answered above, so this is never
            // reached; the same words if it were.
            _ => return vec![words::PAIRING_EMPTY.to_owned()],
        };
        if let (Some(_), Some(connect)) = (&ticket, &with_code) {
            line.push_str(&format!(
                " For a box reached over SSH or remote.boxes: `{connect}`, where <box> is this \
                 machine's SSH host or remote.boxes name."
            ));
        }
        if let Some(no_ticket) = &no_ticket {
            let mut sentence = no_ticket.clone();
            sentence[..1].make_ascii_uppercase();
            line.push_str(&format!(" {sentence}."));
        }
        if let Some(paused) = &paused {
            line.push_str(&format!(
                " Pairing codes are paused for {paused} after 5 wrong codes."
            ));
        }
        if not_at_login {
            line.push_str(
                " This daemon does not start at login, and a machine paired by ticket reaches it \
                 only while it runs: run `devlanes daemon install` here if the user agrees.",
            );
        }
        if unpaired && with_code.is_some() {
            line.push_str(" remote.require_pairing is false here, so --code is optional.");
        }
        return vec![line];
    }
    let minutes = valid.map(|valid| plural(usize::try_from(valid).unwrap_or(usize::MAX), "minute"));
    let mut lines = Vec::new();
    if let Some(ticket) = &ticket {
        lines.extend([
            match &minutes {
                Some(minutes) => format!("pairing ticket, valid once for {minutes}:"),
                None => "pairing ticket, valid once:".into(),
            },
            String::new(),
            ticket.clone(),
            String::new(),
            "on your other machine, run: devlanes remote connect <ticket>".into(),
        ]);
    }
    match (&code, &with_code) {
        (Some(_), Some(connect)) if ticket.is_some() => {
            lines.push(format!(
                "if that machine reaches this one over SSH or remote.boxes, run there: {connect}"
            ));
        }
        (Some(code), Some(connect)) => {
            lines.extend([
                format!("pairing code: {code}"),
                match &minutes {
                    Some(minutes) => format!("it works once and expires in {minutes}"),
                    None => "it works once".into(),
                },
                format!("on your other machine, run: {connect}"),
            ]);
        }
        _ => {}
    }
    if let Some(no_ticket) = &no_ticket {
        lines.push(cx.warning(no_ticket));
    }
    if let Some(paused) = &paused {
        lines.push(cx.warning(&format!(
            "pairing codes for boxes reached over SSH or remote.boxes are paused for {paused} after 5 wrong codes"
        )));
    }
    if not_at_login {
        lines.push(cx.warning(
            "this daemon does not start at login, and a machine paired by ticket reaches it only \
             while it runs; run devlanes daemon install to start it at login",
        ));
    }
    if unpaired && with_code.is_some() {
        lines.push(
            cx.warning("remote.require_pairing is false here, so clients connect without a code"),
        );
    }
    lines
}

/// `daemon clients`: one row per client by name, with its short id, whether
/// it is paired, its connections or when it was last seen, the devlanes
/// release it runs, and what it mirrors.
pub(super) fn daemon_clients(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let items = list(data, "items");
    if items.is_empty() {
        return vec![
            "no paired or connected clients".into(),
            "to pair one, run: devlanes daemon pair".into(),
        ];
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            let id = text(item, "id");
            let paired = item.get("paired").and_then(Value::as_bool) == Some(true);
            let connections = list(item, "connections");
            let seen = match connections.first() {
                Some(connection) => {
                    let since = connection
                        .get("since_ms")
                        .and_then(Value::as_u64)
                        .map(age)
                        .unwrap_or_default();
                    let from = text(connection, "address");
                    let mut word = format!("connected for {since}");
                    if !from.is_empty() {
                        word.push_str(&format!(" from {from}"));
                    }
                    if connections.len() > 1 {
                        word.push_str(&format!(" (+{})", connections.len() - 1));
                    }
                    word
                }
                None => match item.get("last_seen_ms").and_then(Value::as_u64) {
                    Some(ms) => format!("last seen {}", ago(ms)),
                    None => "not seen yet".into(),
                },
            };
            let mirror = connections
                .iter()
                .find_map(|connection| connection.get("mirror").filter(|m| m.is_object()))
                .map(|mirror| {
                    let ports = if mirror["ports"].as_u64() == Some(1) {
                        "port"
                    } else {
                        "ports"
                    };
                    format!(
                        "mirrors {} of {} {ports}",
                        display_value(&mirror["bound"]),
                        display_value(&mirror["ports"])
                    )
                })
                .unwrap_or_default();
            let version = connections
                .iter()
                .find_map(|connection| connection.get("version").and_then(Value::as_str))
                .map(super::clean);
            // Only clients paired by ticket have these.
            let key = text(item, "key");
            let by_ticket = text(item, "transport") == "p2p";
            if cx.agent() {
                return vec![format!(
                    "client {} id={id} paired={paired}{} connections={}{} {seen}{}",
                    text(item, "name"),
                    if by_ticket {
                        format!(" transport=p2p key={key}")
                    } else {
                        String::new()
                    },
                    connections.len(),
                    version
                        .map(|version| format!(" version={version}"))
                        .unwrap_or_default(),
                    if mirror.is_empty() {
                        String::new()
                    } else {
                        format!(" {mirror}")
                    }
                )];
            }
            let version = version
                .map(|version| format!("devlanes {version}"))
                .unwrap_or_default();
            let pairings = item.get("pairings").and_then(Value::as_u64).unwrap_or(0);
            // `pairings` counts codes and ticket keys alike: one machine
            // paired twice by ticket has two.
            let mut state = match (paired, pairings) {
                (false, _) => "not paired".to_owned(),
                (true, 0 | 1) => "paired".to_owned(),
                (true, pairings) => format!("{pairings} pairings"),
            };
            if by_ticket {
                state.push_str(&format!(", ticket key {key}"));
            }
            vec![
                text(item, "name"),
                short_id(&id),
                state,
                seen,
                version,
                mirror,
            ]
        })
        .collect();
    if cx.agent() {
        return rows.into_iter().flatten().collect();
    }
    table(&rows, "")
}

/// The start of a client id that `daemon revoke` takes: the prefix and 8
/// hex digits.
fn short_id(id: &str) -> String {
    let keep = devlanes_proto::remote::CLIENT_ID_PREFIX.len() + 8;
    id.chars().take(keep).collect()
}

/// `daemon revoke`: whom it revoked and how many connections it ended.
pub(super) fn daemon_revoke(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let ended = data.get("ended").and_then(Value::as_u64).unwrap_or(0);
    list(data, "revoked")
        .iter()
        .map(|client| {
            let (name, id) = (text(client, "name"), text(client, "id"));
            let short = short_id(&id);
            if cx.agent() {
                format!("revoked {name} id={id} ended={ended}")
            } else if ended == 0 {
                format!("revoked {name} ({short})")
            } else {
                format!(
                    "revoked {name} ({short}) and ended {}",
                    plural(usize::try_from(ended).unwrap_or(usize::MAX), "connection")
                )
            }
        })
        .collect()
}

/// `7 minutes` until an epoch-milliseconds time still ahead, rounded up;
/// `None` once it passed or when `at` is not a time.
pub(super) fn until(at: &Value) -> Option<String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let left = at.as_u64()?.checked_sub(now).filter(|left| *left > 0)?;
    let minutes = usize::try_from(left.div_ceil(60_000)).unwrap_or(usize::MAX);
    Some(plural(minutes, "minute"))
}

/// A past epoch-milliseconds time as `5m ago`, `3h ago` or `2d ago`.
fn ago(ms: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let seconds = now.saturating_sub(ms) / 1000;
    match seconds {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86_400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

/// `doctor`: grouped checks, each failing or degraded one with a fix, and a
/// check's detail on its own line before the fix.
pub(super) fn doctor(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let mut checks = doctor_checks(data, cx);
    let mut lines = Vec::new();
    if cx.agent() {
        checks.sort_by_key(|check| match check.outcome {
            Outcome::Fail => 0,
            Outcome::Skip => 1,
            Outcome::Ok => 2,
        });
        for check in checks {
            let word = match check.outcome {
                Outcome::Ok => "ok",
                Outcome::Skip => "warn",
                Outcome::Fail => "fail",
            };
            lines.push(format!("{word} {}: {}", check.group, check.text));
            if let Some(detail) = check.detail {
                lines.push(format!("  {detail}"));
            }
            if let Some(fix) = check.fix {
                lines.push(format!("  fix: {fix}"));
            }
        }
        return lines;
    }
    let mut groups: Vec<&'static str> = Vec::new();
    for check in &checks {
        if !groups.contains(&check.group) {
            groups.push(check.group);
        }
    }
    for group in groups {
        lines.push(group.to_owned());
        for check in checks.iter().filter(|check| check.group == group) {
            let word = match (check.outcome, cx.human()) {
                (outcome, true) => cx.mark(outcome),
                (Outcome::Ok, false) => "ok".into(),
                (Outcome::Skip, false) => "warn".into(),
                (Outcome::Fail, false) => "fail".into(),
            };
            lines.push(format!("  {word} {}", check.text));
            if let Some(detail) = &check.detail {
                lines.push(format!("    {detail}"));
            }
            if let Some(fix) = &check.fix {
                lines.push(format!("    fix: {fix}"));
            }
        }
    }
    lines
}

/// `config check`: the project and its warnings; errors arrive as `config_error`.
pub(super) fn config_check(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let mut lines = vec![format!(
        "{} {} ({})",
        cx.state("ok"),
        text(data, "project"),
        display_value(&data["path"])
    )];
    // Hostnames of a lane laid out from the file, so a worktree that gets another
    // lane does not read them as its own.
    let provisional = text(data, "provisional");
    let hosts = list(data, "warnings")
        .iter()
        .any(|warning| text(warning, "code") == "host_outside_ca");
    if !provisional.is_empty() && hosts {
        lines.push(format!(
            "hostname warnings for {provisional}, laid out from the file"
        ));
    }
    if list(data, "skipped")
        .iter()
        .any(|skipped| skipped.as_str() == Some("hostnames"))
    {
        lines.push(
            "hostnames not checked: they need a lane; check again after `devlanes start`".into(),
        );
    }
    for warning in list(data, "warnings") {
        let message = match text(warning, "code").as_str() {
            "unknown_platform" => {
                let data = &warning["data"];
                let known: Vec<String> = list(data, "known").iter().map(display_value).collect();
                format!(
                    "unknown platform {} for service {}; it starts without platform setup. Known: {}. Fix the name or drop platform: to detect it",
                    text(data, "platform"),
                    text(data, "service"),
                    known.join(", ")
                )
            }
            // `{path, code, ...data}`, worded like the same warning in start and status.
            code @ ("host_outside_ca" | "ports_pending" | "host_conflict" | "host_rejected") => {
                words::lane_warning(code, warning)
            }
            _ => text(warning, "message"),
        };
        lines.push(format!(
            "{} {}: {message}",
            cx.state("warn"),
            text(warning, "path"),
        ));
    }
    lines
}

/// `debug config`: `# lane` and `# from` comment lines, then the config as YAML, so
/// the whole output still parses as a project file. Unset fields and empty mappings
/// are left out of the YAML; `--json` keeps them.
pub(super) fn config_show(data: &Value) -> Vec<String> {
    let mut lines = vec![match text(data, "lane") {
        // A project nobody started: the file as it stands, with no lane yet.
        lane if lane.is_empty() => format!("# project {}, no lane yet", text(data, "project")),
        lane => format!("# lane {lane}"),
    }];
    for file in list(data, "files") {
        lines.push(format!("# from {}", clean(&display_value(file))));
    }
    let config = without_unset(&data["config"]);
    match serde_saphyr::to_string(&config) {
        Ok(yaml) => lines.extend(yaml.lines().map(str::to_owned)),
        // serde_json values always serialize; keep a readable view if that ever changes.
        Err(_) => lines.extend(tree(&config)),
    }
    lines
}

/// `value` without null fields and the mappings left empty once those are gone,
/// which the daemon sends for every setting the files leave at its default. The
/// daemon also sends unset maps as `{}`, so an empty mapping a file wrote (an empty
/// profile) goes too.
fn without_unset(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), without_unset(value)))
                .filter(|(_, value)| match value {
                    Value::Null => false,
                    Value::Object(inner) => !inner.is_empty(),
                    _ => true,
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_unset).collect()),
        _ => value.clone(),
    }
}

/// `daemon status`.
pub(super) fn daemon_status(data: &Value) -> Vec<String> {
    let mut line = format!(
        "running devlanes {} pid {}",
        text(data, "version"),
        display_value(&data["pid"])
    );
    if let Some(uptime) = data.get("uptime_ms").and_then(Value::as_u64) {
        line.push_str(&format!(", up {}", duration(uptime)));
    }
    if data.get("managed_processes").is_some_and(Value::is_u64) {
        line.push_str(&format!(
            ", {}",
            count(data, "managed_processes", "managed process")
        ));
    }
    let mut lines = vec![line];
    if data.get("socket").is_some() {
        let socket = display_value(&data["socket"]);
        lines.push(format!("{}: {socket}", endpoint_label(&socket)));
    }
    lines
}

/// How a `lane.stop` or `lane.clean` task, or a teardown entry, ended.
pub(super) enum HookTaskEnd {
    /// It ran and exited on its own with 0.
    Exited,
    /// It ended `state` (`failed`, `stopped`), with its reason in words or its
    /// exit code (`exit 3`) when it has either.
    Ended(String, Option<String>),
    /// It could not run: the daemon's error code.
    Error(String),
    /// A daemon before `state` sent only the exit code.
    Unnamed,
}

/// How result `task` (`{task|entry, exit_code, state, reason?}` or `{task|entry,
/// error}`) ended.
pub(super) fn hook_task_end(task: &Value) -> HookTaskEnd {
    if let Some(code) = task.get("error").and_then(|error| error.get("code")) {
        return HookTaskEnd::Error(display_value(code));
    }
    match task.get("state").and_then(Value::as_str) {
        None => HookTaskEnd::Unnamed,
        Some("exited") => HookTaskEnd::Exited,
        Some(state) => {
            let reason = task
                .get("reason")
                .and_then(|reason| serde_json::from_value::<RpcError>(reason.clone()).ok());
            let detail = match reason {
                Some(reason) => Some(words::error_message(&reason).0),
                None => int(task, "exit_code")
                    .filter(|code| *code != 0)
                    .map(|code| format!("exit {code}")),
            };
            HookTaskEnd::Ended(clean(state), detail)
        }
    }
}

/// `daemon stop`: the stopped units and the `lane.stop` tasks it ran, each
/// failed task on its own line. A daemon from before the report answered
/// before stopping, with the process count alone.
pub(super) fn daemon_shutdown(data: &Value) -> Vec<String> {
    let Some(stopped) = data.get("stopped").and_then(Value::as_array) else {
        return match int(data, "processes") {
            Some(0) | None => vec!["stopping the daemon".into()],
            Some(_) => vec![format!(
                "stopping the daemon and {}",
                count(data, "processes", "process")
            )],
        };
    };
    let mut lines = vec![match stopped.len() {
        0 => "stopped the daemon".to_owned(),
        units => format!("stopped the daemon and {}", plural(units, "unit")),
    }];
    let tasks = list(data, "tasks");
    if !tasks.is_empty() {
        lines.push(format!("ran {}", plural(tasks.len(), "lane.stop task")));
    }
    for task in tasks {
        let outcome = match hook_task_end(task) {
            HookTaskEnd::Exited => continue,
            HookTaskEnd::Ended(state, Some(detail)) => format!("{state}, {detail}"),
            HookTaskEnd::Ended(state, None) => state,
            HookTaskEnd::Error(code) => code,
            // Daemons before `state` named nothing; the exit code says it.
            HookTaskEnd::Unnamed => match int(task, "exit_code") {
                Some(0) => continue,
                Some(code) => format!("exit {code}"),
                None => "interrupted".to_owned(),
            },
        };
        lines.push(format!(
            "  {} {}: {outcome}",
            text(task, "lane"),
            text(task, "task")
        ));
    }
    lines
}

/// `1 project`, `3 projects` from an integer field; `? projects` when absent.
fn count(data: &Value, key: &str, word: &str) -> String {
    match data.get(key).and_then(Value::as_u64) {
        Some(n) => plural(usize::try_from(n).unwrap_or(usize::MAX), word),
        None => plural(2, word).replacen('2', "?", 1),
    }
}

/// `daemon reset-state`.
pub(super) fn reset_state(data: &Value) -> Vec<String> {
    vec![format!(
        "reset the state database; stopped {} units; lane numbers and ports are reassigned",
        data.get("stopped")
            .map_or("0".into(), |stopped| match stopped {
                Value::Array(items) => items.len().to_string(),
                other => display_value(other),
            })
    )]
}
