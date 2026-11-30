//! Lanes and units: start, resume, stop, status, lane commands, exec, wait, errors,
//! why and hosts.

use devlanes_proto::{LaneSummary, RpcError, StartResult, UnitFailureData, UnitSummary};
use serde_json::Value;

use super::{
    Ctx, Outcome, bytes, clean, display_value, int, leftover_notes, leftover_notes_of, list,
    other::{HookTaskEnd, hook_task_end},
    percent, plural, table, tail_lines, text, tree, words,
};
use crate::{Hint, OutputMode};

/// Ready units listed by name before the rest fold into `ready +N`.
const READY_SHOWN: usize = 10;

/// `6/40` for a unit waiting on the start gate: its place in line of all queued starts.
fn queue_place(unit: &UnitSummary) -> Option<String> {
    let reason = unit.reason.as_ref().filter(|r| r.code == "queued")?;
    let position = int(&reason.data, "position")?;
    Some(match int(&reason.data, "queued") {
        Some(total) => format!("{position}/{total}"),
        None => position.to_string(),
    })
}

/// The unit's display name for people, its key for everything else.
fn unit_label(unit: &UnitSummary, cx: &Ctx<'_>) -> String {
    if cx.human() {
        clean(unit.label())
    } else {
        clean(&unit.name)
    }
}

/// The state word people see ([`UnitSummary::shown_state`]: `running`, `frozen`,
/// `throttled`); other modes keep the protocol word, which scripts match.
fn state_word<'a>(unit: &'a UnitSummary, cx: &Ctx<'_>) -> &'a str {
    if cx.human() {
        unit.shown_state()
    } else {
        &unit.state
    }
}

/// The state word, with the queue place for queued units (`queued 6/40`). People
/// see `running` for a unit that is ready only because its process started.
fn state_label(unit: &UnitSummary, cx: &Ctx<'_>) -> String {
    let state = clean(&state_word(unit, cx).to_lowercase());
    match queue_place(unit).filter(|_| state == "queued") {
        Some(place) => format!("{state} {place}"),
        None => state,
    }
}

/// Whether a previous daemon left `unit` running; this daemon does not supervise it.
fn orphaned(unit: &UnitSummary) -> bool {
    unit.state == devlanes_proto::ORPHANED
}

/// `left running by a previous daemon (pid N); stop it: devlanes stop api --lane acme@2`.
fn orphan_note(unit: &UnitSummary) -> String {
    let pid = unit
        .pid
        .map(|pid| format!(" (pid {pid})"))
        .unwrap_or_default();
    format!(
        "left running by a previous daemon{pid}; stop it: {}",
        Hint::command([
            "stop",
            clean(&unit.name).as_str(),
            "--lane",
            clean(&unit.lane).as_str()
        ])
        .0
    )
}

/// Agent line for one unit: `state lane:unit exit=N urls ports actor=`.
pub(crate) fn unit_line(unit: &UnitSummary, cx: &Ctx<'_>) -> String {
    // Never the power word: the line keeps `ready` first and adds `power=` below.
    let mut line = format!(
        "{} {}:{}",
        cx.state(&clean(&unit.state.to_lowercase())),
        clean(&unit.lane),
        cx.unit_name(&clean(&unit.name), &unit.state, unit.color.as_deref())
    );
    if unit.state == "queued"
        && let Some(place) = queue_place(unit)
    {
        line.push_str(&format!(" {place}"));
    }
    if let Some(code) = unit.exit_code {
        line.push_str(&format!(" exit={code}"));
    }
    // The line keeps `ready` first: a frozen unit still serves, its next request thaws it.
    if let Some(power) = &unit.power {
        line.push_str(&format!(" power={}", clean(power)));
    }
    // A GUI service, with its host's state: `gui=running`, `gui=exited`.
    if let Some(gui) = &unit.gui {
        line.push_str(&format!(" gui={}", clean(&gui.host)));
    }
    if orphaned(unit)
        && let Some(pid) = unit.pid
    {
        line.push_str(&format!(" pid={pid}"));
    }
    for url in &unit.urls {
        line.push(' ');
        line.push_str(&clean(url));
    }
    for (name, port) in &unit.ports {
        line.push_str(&format!(" {}={port}", clean(name)));
    }
    if let Some(id) = &unit.actor.agent_id {
        line.push_str(&format!(" actor={}", clean(id)));
    }
    line
}

/// A unit with its reason, failure tail and, for agents, the command to see more.
fn unit_block(unit: &UnitSummary, tail: &[Value], styled: &[Value], cx: &Ctx<'_>) -> Vec<String> {
    let mut lines = vec![unit_line(unit, cx)];
    if let Some(reason) = &unit.reason {
        lines.push(format!("  {}", words::error_message(reason).0));
    }
    if orphaned(unit) {
        lines.push(format!("  {}", orphan_note(unit)));
    }
    if let Some(drift) = &unit.drift {
        lines.push(format!("  {}", words::unit_drift(drift)));
    }
    if let Some(note) = unit.gui.as_ref().and_then(words::gui_note) {
        lines.push(format!("  {note}"));
    }
    if let Some(gui) = &unit.gui {
        let label = format!("{}:{}", unit.lane, unit.name);
        lines.extend(
            words::gui_codec_notes(gui)
                .into_iter()
                .chain(words::gui_x11_note(gui))
                .chain(words::gui_viewer_note(gui, &label))
                .map(|note| format!("  {note}")),
        );
    }
    lines.extend(leftover_notes("  ", &unit.left_running, &unit.escaped));
    if unit.state == "failed" {
        lines.extend(super::tail_lines_in(tail, styled, cx));
        if cx.agent() {
            lines.push(format!(
                "  more: {}",
                Hint::logs(&unit.lane, &unit.name, 200).0
            ));
        }
    }
    lines
}

/// A unit from a full or partial summary (event payloads and `with` failure pages
/// omit fields); missing fields take their defaults.
fn loose_unit(value: &Value) -> Option<UnitSummary> {
    let mut merged = serde_json::to_value(UnitSummary::default()).ok()?;
    let (Some(target), Some(fields)) = (merged.as_object_mut(), value.as_object()) else {
        return None;
    };
    for (key, field) in fields {
        // These are left out of the defaults' JSON while empty.
        let listed = matches!(key.as_str(), "left_running" | "escaped" | "drift" | "gui");
        if (listed || target.contains_key(key)) && !field.is_null() {
            target.insert(key.clone(), field.clone());
        }
    }
    serde_json::from_value(merged).ok()
}

/// Units as data: a page of them, or one; failed first for agents.
fn units(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let items: Vec<&Value> = match data.get("items").and_then(Value::as_array) {
        Some(items) => items.iter().collect(),
        None if data.get("name").is_some() => vec![data],
        // `unit.changed` payloads: `{unit: UnitSummary}`.
        None if data.get("unit").is_some_and(Value::is_object) => vec![&data["unit"]],
        None => return tree(data),
    };
    let mut parsed: Vec<(UnitSummary, &[Value], &[Value])> = items
        .into_iter()
        .filter_map(|value| {
            Some((
                loose_unit(value)?,
                list(value, "log_tail"),
                list(value, "log_tail_styled"),
            ))
        })
        .collect();
    if cx.agent() {
        parsed.sort_by_key(|(unit, _, _)| unit.state != "failed");
    }
    parsed
        .iter()
        .flat_map(|(unit, tail, styled)| unit_block(unit, tail, styled, cx))
        .collect()
}

/// `start`, `restart`, `reload` and the start part of `lane new --start`: a [`StartResult`].
/// Anything else (`with` passes failure pages and an empty object) renders as units.
pub(super) fn start_like(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    if data.get("ready").is_none() || data.get("lane").is_none() {
        return if data.as_object().is_some_and(|map| map.is_empty()) {
            Vec::new()
        } else {
            units(data, cx)
        };
    }
    match serde_json::from_value::<StartResult>(data.clone()) {
        Ok(result) => start_result(&result, cx),
        Err(_) => tree(data),
    }
}

/// Counts and groups of one start result.
struct StartView<'a> {
    services: Vec<&'a UnitSummary>,
    ready: Vec<&'a UnitSummary>,
    failed: Vec<(
        &'a str,
        Option<&'a UnitFailureData>,
        Option<&'a UnitSummary>,
    )>,
    pending: Vec<&'a UnitSummary>,
}

impl<'a> StartView<'a> {
    /// Splits `result` into ready, failed and still starting units.
    fn new(result: &'a StartResult) -> Self {
        let services: Vec<&UnitSummary> = result
            .units
            .iter()
            .filter(|unit| unit.kind.is_empty() || unit.kind == "service")
            .filter(|unit| unit.autostart || !matches!(unit.state.as_str(), "idle" | "stopped"))
            .collect();
        let ready = result
            .units
            .iter()
            .filter(|unit| unit.state == "ready")
            .collect();
        let mut failed: Vec<(&str, Option<&UnitFailureData>, Option<&UnitSummary>)> = result
            .failures
            .iter()
            .map(|failure| {
                let unit = result.units.iter().find(|unit| unit.name == failure.unit);
                (failure.unit.as_str(), Some(failure), unit)
            })
            .collect();
        for unit in result.units.iter().filter(|unit| unit.state == "failed") {
            if !failed.iter().any(|(name, _, _)| *name == unit.name) {
                failed.push((unit.name.as_str(), None, Some(unit)));
            }
        }
        // A unit `with` reports as timed out is listed once, as a failure.
        let pending = result
            .units
            .iter()
            .filter(|unit| matches!(unit.state.as_str(), "starting" | "queued"))
            .filter(|unit| !failed.iter().any(|(name, _, _)| *name == unit.name))
            .collect();
        Self {
            services,
            ready,
            failed,
            pending,
        }
    }

    /// Ready services among the lane's services.
    fn ready_services(&self) -> usize {
        self.services
            .iter()
            .filter(|unit| unit.state == "ready")
            .count()
    }
}

/// Exit code of a failed unit, from the failure or its summary.
fn failure_exit(failure: Option<&UnitFailureData>, unit: Option<&UnitSummary>) -> Option<i32> {
    failure
        .and_then(|failure| failure.exit_code)
        .or_else(|| unit.and_then(|unit| unit.exit_code))
}

/// Reason of a failed unit, from the failure or its summary.
fn failure_reason<'a>(
    failure: Option<&'a UnitFailureData>,
    unit: Option<&'a UnitSummary>,
) -> Option<&'a RpcError> {
    failure
        .and_then(|failure| failure.reason.as_ref())
        .or_else(|| unit.and_then(|unit| unit.reason.as_ref()))
}

/// Ready units with URLs come first; the rest fold into a count.
fn split_ready<'a>(ready: &[&'a UnitSummary]) -> (Vec<&'a UnitSummary>, usize) {
    let shown: Vec<&UnitSummary> = ready
        .iter()
        .filter(|unit| !unit.urls.is_empty())
        .take(READY_SHOWN)
        .copied()
        .collect();
    (shown.clone(), ready.len() - shown.len())
}

/// One line per [`devlanes_proto::LaneWarning`] of a start: advice, never a failure.
/// `nothing_to_reload` reports the reload's outcome, so it reads as an ok line.
fn start_warnings(result: &StartResult, cx: &Ctx<'_>) -> Vec<String> {
    result
        .warnings
        .iter()
        .map(|warning| {
            let line = words::lane_warning(&warning.code, &warning.data);
            if warning.code == "nothing_to_reload" {
                format!("{} {line}", cx.mark(Outcome::Ok))
            } else {
                cx.warning(&line)
            }
        })
        .collect()
}

/// A start that found every selected unit up: it spawned nothing and ran no
/// task or setup entry.
fn nothing_started(result: &StartResult) -> bool {
    result.started.is_empty()
        && result.ran.is_empty()
        && !result.already_running.is_empty()
        && result.failures.is_empty()
}

/// A reload that started nothing: it only stopped removed units or found no
/// change, which its warnings say, so `nothing to start` would only repeat them.
fn reload_only(result: &StartResult) -> bool {
    result
        .warnings
        .iter()
        .any(|warning| matches!(warning.code.as_str(), "units_removed" | "nothing_to_reload"))
}

/// The cli-design 3.5 start summary.
fn start_result(result: &StartResult, cx: &Ctx<'_>) -> Vec<String> {
    let view = StartView::new(result);
    let lane = clean(&result.lane);
    let (shown, folded) = split_ready(&view.ready);
    let mut lines = Vec::new();
    if cx.agent() {
        let mut header = match &result.branch {
            Some(branch) => format!("{lane} ({}): ", clean(branch)),
            None => format!("{lane}: "),
        };
        if view.services.is_empty() {
            header.push_str(if result.ready { "ready" } else { "not ready" });
        } else {
            header.push_str(&format!(
                "{}/{} ready",
                view.ready_services(),
                view.services.len()
            ));
        }
        if !view.failed.is_empty() {
            header.push_str(&format!(", {} failed", view.failed.len()));
        }
        if result.timed_out {
            header.push_str(", timed out");
        }
        if nothing_started(result) {
            header.push_str(", already running (nothing started)");
        }
        if result.started.is_empty() && !result.ran.is_empty() {
            let names: Vec<String> = result
                .ran
                .iter()
                .map(|unit| clean(unit.split_once(':').map_or(unit.as_str(), |(_, name)| name)))
                .collect();
            header.push_str(&format!(", ran {}", names.join(", ")));
        }
        if !result.skipped_tasks.is_empty() {
            let names: Vec<String> = result.skipped_tasks.iter().map(|t| clean(t)).collect();
            header.push_str(&format!(", {} skipped", names.join(", ")));
        }
        lines.push(header);
        for (name, failure, unit) in &view.failed {
            let mut line = format!("failed {}", clean(name));
            if let Some(code) = failure_exit(*failure, *unit) {
                line.push_str(&format!(" exit={code}"));
            }
            lines.push(line);
            if let Some(reason) = failure_reason(*failure, *unit) {
                lines.push(format!("  {}", row_reason(reason)));
            }
            if let Some(failure) = failure {
                let tail: Vec<Value> = own_lines(&failure.log_tail)
                    .map(|line| Value::String(line.clone()))
                    .collect();
                lines.extend(tail_lines(&tail));
            }
            lines.push(
                match (refusal_hint(*failure, *unit), unit_fix(*failure, *unit)) {
                    (Some(hint), _) => format!("  stop: {}", hint.0),
                    (None, Some(hint)) => format!("  hint: {}", hint.0),
                    (None, None) => format!("  more: {}", Hint::logs(&lane, name, 200).0),
                },
            );
        }
        for unit in &view.pending {
            let label = state_label(unit, cx);
            let (word, place) = label.split_once(' ').unwrap_or((label.as_str(), ""));
            let place = if place.is_empty() {
                String::new()
            } else {
                format!(" {place}")
            };
            lines.push(format!("{word} {}{place}", clean(&unit.name)));
        }
        for unit in &shown {
            lines.push(format!(
                "ready {} {}",
                clean(&unit.name),
                unit.urls
                    .iter()
                    .map(|url| clean(url))
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        if folded > 0 {
            lines.push(format!(
                "ready +{folded} ({})",
                Hint::command(["status", lane.as_str()]).0
            ));
        }
        lines.extend(start_leftovers(result, ""));
        lines.extend(start_warnings(result, cx));
        // The next step for a timeout: why the first unit still waits.
        if result.timed_out
            && let Some(unit) = view.pending.first()
        {
            lines.push(format!(
                "next: {}",
                Hint::command(["debug", "why", &format!("{lane}:{}", clean(&unit.name))]).0
            ));
        }
        return lines;
    }
    lines.push(match &result.branch {
        Some(branch) => format!("{lane} · {}", clean(branch)),
        None => lane.clone(),
    });
    // A start that ran no service (its units were refused) has no services
    // line: "0 of 0 ready" says nothing.
    if !view.services.is_empty() {
        let line = format!(
            "services  {} of {} ready",
            view.ready_services(),
            view.services.len()
        );
        // A timeout with nothing failed leaves units starting, not failed.
        lines.push(if view.failed.is_empty() && result.ready {
            format!("{} {line}", cx.mark(Outcome::Ok))
        } else if view.failed.is_empty() && result.timed_out {
            cx.warning(&line)
        } else {
            format!("{} {line}", cx.mark(Outcome::Fail))
        });
    } else if result.ready && !reload_only(result) {
        lines.push(format!("{} nothing to start", cx.mark(Outcome::Ok)));
    }
    if nothing_started(result) {
        lines.push(format!(
            "{} already running; nothing was started",
            cx.mark(Outcome::Ok)
        ));
    }
    let mut rows = Vec::new();
    for (name, failure, unit) in &view.failed {
        let mut detail = match failure_exit(*failure, *unit) {
            Some(code) => format!("exited {code}"),
            None => failure_reason(*failure, *unit)
                .map(row_reason)
                .unwrap_or_else(|| "failed".into()),
        };
        // The last line that is not a stack frame usually names the error.
        let (tail, styled) = failure.map_or((&[][..], &[][..]), |f| {
            (f.log_tail.as_slice(), f.log_tail_styled.as_slice())
        });
        let own: Vec<(usize, &String)> = tail
            .iter()
            .enumerate()
            .filter(|(_, line)| !line.starts_with("[devlanes] "))
            .collect();
        if let Some((index, line)) = own
            .iter()
            .rev()
            .find(|(_, line)| !clean(line).trim_start().starts_with("at "))
            .or(own.last())
        {
            // `log_tail_styled` matches `log_tail` line for line when present.
            let styled = (styled.len() == tail.len()).then(|| styled[*index].as_str());
            detail.push_str(&format!("   {}", super::styled_line(line, styled, 120, cx)));
        }
        // Each failure is a place to jump to in a long start's output.
        rows.push(vec![
            cx.section(&cx.mark(Outcome::Fail)),
            clean(name),
            detail,
        ]);
    }
    for unit in &view.pending {
        rows.push(vec![
            cx.state(&clean(&unit.state)),
            unit_label(unit, cx),
            queue_place(unit)
                .map(|place| cx.paint(&format!("{place} in line"), "2"))
                .unwrap_or_default(),
        ]);
    }
    for unit in &shown {
        rows.push(vec![
            cx.mark(Outcome::Ok),
            unit_label(unit, cx),
            display_url(&unit.urls).map_or_else(String::new, |url| url_cell(url, cx)),
        ]);
    }
    lines.extend(table(&rows, "  "));
    if folded > 0 {
        let dots = if cx.human() { "…" } else { "+" };
        lines.push(format!(
            "  {dots}{folded} more ready ({})",
            Hint::command(["status", lane.as_str()]).0
        ));
    }
    if result.timed_out {
        let prefix = if cx.human() {
            format!("{} ", cx.mark(Outcome::Skip))
        } else {
            String::new()
        };
        lines.push(format!("{prefix}timed out before every unit was ready"));
    }
    lines.extend(start_warnings(result, cx));
    let cause = view
        .failed
        .first()
        .map(|(name, _, _)| format!("{} failed", clean(name)));
    for task in &result.skipped_tasks {
        lines.push(cx.skipped(&clean(task), cause.as_deref()));
    }
    lines.extend(start_leftovers(result, "  "));
    if let Some((name, failure, unit)) = view.failed.first() {
        lines.push(String::new());
        lines.push(
            match (refusal_hint(*failure, *unit), unit_fix(*failure, *unit)) {
                (Some(hint), _) => format!("stop: {}", hint.0),
                (None, Some(hint)) => format!("hint: {}", hint.0),
                (None, None) => format!("logs: {}", Hint::logs(&lane, name, 200).0),
            },
        );
    }
    lines
}

/// A failure reason on its unit's row or under its `failed` line, where the unit
/// is already named.
fn row_reason(reason: &RpcError) -> String {
    if reason.code == "spawn_failed" && reason.data.get("unit").is_some() {
        format!("couldn't start: {}", words::spawn_cause(&reason.data))
    } else if words::is_gui_failure(&reason.code) {
        format!(
            "couldn't start: {}",
            words::gui_cause(&reason.code, &reason.data).0
        )
    } else {
        words::error_message(reason).0
    }
}

/// The unit's own lines of a failure tail, without the `[devlanes]` notes
/// that repeat the failure's reason.
fn own_lines(tail: &[String]) -> impl Iterator<Item = &String> {
    tail.iter().filter(|line| !line.starts_with("[devlanes] "))
}

/// The fix for a unit whose program could not be run (see [`words::spawn_hint`])
/// or whose http check got a non-2xx answer (see [`words::status_hint`]).
fn unit_fix(failure: Option<&UnitFailureData>, unit: Option<&UnitSummary>) -> Option<Hint> {
    let reason = failure_reason(failure, unit)?;
    match reason.code.as_str() {
        "spawn_failed" => words::spawn_hint(&reason.data),
        "ready_timeout" => words::status_hint(&reason.data),
        code if words::is_gui_failure(code) => words::gui_cause(code, &reason.data).1,
        _ => None,
    }
}

/// The command for a unit the start refused rather than ran: a previous
/// daemon's orphan has no new logs, it needs stopping first.
fn refusal_hint(failure: Option<&UnitFailureData>, unit: Option<&UnitSummary>) -> Option<Hint> {
    failure_reason(failure, unit)
        .filter(|reason| reason.code == "unit_orphaned")
        .and_then(|reason| words::error_message(reason).1)
}

/// `<unit>: left running: ...` notes for the start's tasks and setup commands.
fn start_leftovers(result: &StartResult, indent: &str) -> Vec<String> {
    result
        .leftovers
        .iter()
        .flat_map(|leftovers| {
            leftover_notes(
                &format!("{indent}{}: ", clean(&leftovers.unit)),
                &leftovers.left_running,
                &leftovers.escaped,
            )
        })
        .collect()
}

/// `resume`: one start summary per lane, or the lane's error.
pub(super) fn resume(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let items = list(data, "items");
    if items.is_empty() {
        return vec!["nothing to resume".into()];
    }
    let mut lines = Vec::new();
    for item in items {
        if !cx.agent() && !lines.is_empty() {
            lines.push(String::new());
        }
        match item.get("error") {
            Some(error) => {
                let message = serde_json::from_value::<RpcError>(error.clone())
                    .map(|error| words::error_message(&error).0)
                    .unwrap_or_else(|_| display_value(error));
                lines.push(format!(
                    "{} {}: {message}",
                    cx.state("failed"),
                    text(item, "lane")
                ));
            }
            None => lines.extend(start_like(item, cx)),
        }
    }
    lines
}

/// `stop`: one `stopped lane:unit` line per stopped unit, then the warnings.
pub(super) fn stop(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let items = list(data, "items");
    let mut lines: Vec<String> = items
        .iter()
        .filter_map(|value| serde_json::from_value::<UnitSummary>(value.clone()).ok())
        .map(|unit| {
            // Stable agent wording: the process is gone, whatever its exit looked like.
            let word = if unit.state == "failed" {
                "failed"
            } else {
                "stopped"
            };
            let mut line = format!(
                "{} {}:{}",
                cx.state(word),
                clean(&unit.lane),
                clean(&unit.name)
            );
            if let Some(code) = unit.exit_code.filter(|code| *code != 0) {
                line.push_str(&format!(" exit={code}"));
            }
            // A stopped orphan keeps `orphaned_since_ms`.
            if unit.orphaned_since_ms.is_some() {
                line.push_str(" (left running by a previous daemon)");
            }
            line
        })
        .collect();
    if items.is_empty() {
        lines.push("nothing was running".into());
    }
    lines.extend(list(data, "warnings").iter().map(|warning| {
        cx.warning(&words::lane_warning(
            &text(warning, "code"),
            warning.get("data").unwrap_or(&Value::Null),
        ))
    }));
    lines
}

/// Service units of a lane.
pub(super) fn services(lane: &LaneSummary) -> Vec<&UnitSummary> {
    lane.units
        .iter()
        .filter(|unit| unit.kind.is_empty() || unit.kind == "service")
        // A service that only starts when named counts once it runs.
        .filter(|unit| unit.autostart || !matches!(unit.state.as_str(), "idle" | "stopped"))
        .collect()
}

/// `frozen 12m` or `throttled 3m` for an idle lane: its level and how long it has held it.
fn power_note(lane: &LaneSummary) -> Option<String> {
    let power = lane.power.as_ref()?;
    Some(format!(
        "{} {}",
        clean(&power.level),
        super::age(power.since_ms)
    ))
}

/// Notes shown after a lane row: moves, config, missing env or worktree, reasons.
fn lane_notes(lane: &LaneSummary) -> Vec<String> {
    let mut notes = Vec::new();
    if let Some(index) = lane.moves_to {
        notes.push(format!("moves to lane {index}"));
    }
    if lane.config_changed {
        notes.push(words::lane_drift(lane));
    }
    if lane.needs_env {
        notes.push(format!(
            "needs start from a shell: {}",
            Hint::command(["start", "--lane", lane.reference.as_str()]).0
        ));
    }
    if let Some(reason) = &lane.reason {
        notes.push(match reason.code.as_str() {
            "worktree_missing" => format!("worktree missing: {}", Hint::command(["lane", "gc"]).0),
            "unassigned" => match reason.data.get("reason").and_then(Value::as_str) {
                Some("pool_exhausted") => {
                    format!("port pool full; {}", Hint::command(["lane", "gc"]).0)
                }
                Some("lanes_max") => format!(
                    "lanes.max {} reached; {}",
                    display_value(&reason.data["max"]),
                    Hint::command(["lane", "gc"]).0
                ),
                _ => "unassigned".into(),
            },
            _ => words::error_message(reason).0,
        });
    }
    if lane.state == "no-config" && lane.reason.is_none() {
        notes.push("no devlanes.yaml".into());
    }
    notes
}

/// The lane's warnings (`ports_pending`, `host_conflict`), one marked line each,
/// below the lane rather than in its note: they carry commands and semicolons.
fn lane_warning_lines(lane: &LaneSummary, cx: &Ctx<'_>) -> Vec<String> {
    lane.warnings
        .iter()
        .map(|warning| {
            cx.warning(&format!(
                "{}: {}",
                clean(&lane.reference),
                words::lane_warning(&warning.code, &warning.data)
            ))
        })
        .collect()
}

/// Whether `url` goes straight to a port on this machine (`http://127.0.0.1:20101`)
/// rather than through the proxy by hostname.
pub(super) fn loopback(url: &str) -> bool {
    let authority = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split('/')
        .next()
        .unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    matches!(host, "127.0.0.1" | "::1" | "localhost" | "0.0.0.0")
}

/// A URL as shown in a table, clickable where the terminal shows links.
fn url_cell(url: &str, cx: &Ctx<'_>) -> String {
    let url = clean(url);
    cx.link(&url, &url)
}

/// The URL to show for a unit: its first proxied (hostname) URL, else its first.
pub(crate) fn display_url(urls: &[String]) -> Option<&String> {
    urls.iter().find(|url| !loopback(url)).or(urls.first())
}

/// `scheme://` and `:port` of the first proxied unit URL of `lanes` (the proxy
/// serves every lane on the same listener), for lane URLs.
fn proxy_origin(lanes: &[LaneSummary]) -> Option<(String, String)> {
    lanes
        .iter()
        .flat_map(|lane| lane.units.iter())
        .flat_map(|unit| unit.urls.iter())
        .filter(|url| !loopback(url))
        .find_map(|url| {
            let (scheme, rest) = url.split_once("://")?;
            let authority = rest.split('/').next().unwrap_or_default();
            let port = authority
                .rsplit_once(':')
                .filter(|(host, port)| {
                    !host.ends_with(']') || port.bytes().all(|b| b.is_ascii_digit())
                })
                .filter(|(_, port)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
                .map(|(_, port)| format!(":{port}"))
                .unwrap_or_default();
            Some((scheme.to_owned(), port))
        })
}

/// The lane's base URL, such as `https://acme2.localhost:8443`: the daemon's,
/// else from its domain with the scheme and port the proxy serves units on
/// (older daemons), else the bare domain.
fn lane_url(lane: &LaneSummary, origin: Option<&(String, String)>) -> String {
    if let Some(url) = &lane.url {
        return clean(url);
    }
    match (&lane.domain, origin) {
        (None, _) => "–".into(),
        (Some(domain), Some((scheme, port))) => format!("{scheme}://{}{port}", clean(domain)),
        (Some(domain), None) => clean(domain),
    }
}

/// Sum of the units' and the lane's own containers' CPU and memory, when sampled.
/// Shared containers serve every lane, so no lane total counts them.
fn usage(lane: &LaneSummary) -> (Option<f64>, Option<u64>) {
    let own = lane.containers.iter().filter(|container| !container.shared);
    let cpu: Vec<f64> = lane
        .units
        .iter()
        .filter_map(|unit| unit.cpu_percent)
        .chain(own.clone().filter_map(|container| container.cpu_percent))
        .collect();
    let memory: Vec<u64> = lane
        .units
        .iter()
        .filter_map(|unit| unit.memory_bytes)
        .chain(own.filter_map(|container| container.memory_bytes))
        .collect();
    (
        (!cpu.is_empty()).then(|| cpu.iter().sum()),
        (!memory.is_empty()).then(|| memory.iter().sum()),
    )
}

/// `status` and `lane ls`: lanes per project; units too when one lane is shown.
pub(super) fn status(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let items = list(data, "items");
    let lanes: Vec<LaneSummary> = items
        .iter()
        .filter(|item| item.get("reference").is_some())
        .filter_map(|item| serde_json::from_value(item.clone()).ok())
        .collect();
    if lanes.is_empty() {
        // Older callers pass unit pages under `status`.
        if items.iter().any(|item| item.get("name").is_some()) {
            return units(data, cx);
        }
        // A start without devlanes.yaml fails, so name the file and an example too.
        return vec![format!(
            "no lanes; run devlanes start in a repository that has a devlanes.yaml (a minimal one: {})",
            words::EXAMPLE_CONFIG
        )];
    }
    let single = lanes.len() == 1;
    let mut lines = Vec::new();
    if cx.agent() {
        for lane in &lanes {
            lines.push(agent_lane(lane));
            lines.extend(lane_warning_lines(lane, cx));
            if single {
                let mut units: Vec<&UnitSummary> = lane.units.iter().collect();
                units.sort_by_key(|unit| unit.state != "failed");
                for unit in units {
                    lines.extend(unit_block(unit, &[], &[], cx));
                }
            }
        }
        return lines;
    }
    let origin = proxy_origin(&lanes);
    let mut project: Option<&str> = None;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut notes: Vec<Vec<String>> = Vec::new();
    let flush =
        |lines: &mut Vec<String>, rows: &mut Vec<Vec<String>>, notes: &mut Vec<Vec<String>>| {
            if rows.is_empty() {
                return;
            }
            for (line, note) in table(rows, "  ").into_iter().zip(notes.iter()) {
                if note.is_empty() || line.trim_start().starts_with("LANE") {
                    lines.push(line);
                } else {
                    lines.push(format!("{line}  ({})", note.join("; ")));
                }
            }
            rows.clear();
            notes.clear();
        };
    for lane in &lanes {
        if project != Some(lane.project.as_str()) {
            flush(&mut lines, &mut rows, &mut notes);
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(clean(&lane.project));
            rows.push(
                ["LANE", "BRANCH", "STATE", "SERVICES", "CPU", "MEM", "URL"]
                    .map(str::to_owned)
                    .to_vec(),
            );
            notes.push(Vec::new());
            project = Some(lane.project.as_str());
        }
        let services = services(lane);
        let ready = services.iter().filter(|unit| unit.state == "ready").count();
        let active = matches!(
            lane.state.as_str(),
            "running" | "failed" | "starting" | "stopping"
        );
        let (cpu, memory) = usage(lane);
        rows.push(vec![
            clean(lane_part(lane)),
            lane.branch.as_deref().map_or("–".into(), clean),
            match power_note(lane) {
                Some(note) => format!("{} {}", cx.state(&clean(&lane.state)), cx.paint(&note, "2")),
                None => cx.state(&clean(&lane.state)),
            },
            if active && !services.is_empty() {
                format!("{ready}/{}", services.len())
            } else {
                "–".into()
            },
            cpu.map_or("–".into(), percent),
            memory.map_or("–".into(), bytes),
            if lane.index.is_some() {
                // The lane's own units first: their URLs carry the port it is served on.
                let url = lane_url(
                    lane,
                    proxy_origin(std::slice::from_ref(lane))
                        .as_ref()
                        .or(origin.as_ref()),
                );
                // Only a full URL is worth a click; a bare domain or `–` is not.
                if url.contains("://") {
                    cx.link(&url, &url)
                } else {
                    url
                }
            } else {
                "–".into()
            },
        ]);
        notes.push(lane_notes(lane));
    }
    flush(&mut lines, &mut rows, &mut notes);
    lines.extend(lanes.iter().flat_map(|lane| lane_warning_lines(lane, cx)));
    if let [lane] = lanes.as_slice()
        && !lane.units.is_empty()
    {
        lines.push(String::new());
        lines.extend(unit_table(lane, cx));
    }
    // An all-idle table reads like a stale one; say so, as the TUI does. A lane
    // that needs a start from a shell already names the command in its note.
    if lanes.iter().all(|lane| lane.state == "idle") {
        let note = match lanes.as_slice() {
            [lane] if lane.needs_env => None,
            [lane] => Some(format!(
                "not running; next: {}",
                Hint::command(["start", "--lane", lane.reference.as_str()]).0
            )),
            _ => Some("nothing is running".into()),
        };
        if let Some(note) = note {
            lines.push(String::new());
            lines.push(note);
        }
    }
    lines
}

/// The lane part of the daemon's reference, as `--lane` takes it: `2` of
/// `acme@2`, or the name or folder of a lane still waiting for an index.
fn lane_part(lane: &LaneSummary) -> &str {
    lane.reference
        .strip_prefix(lane.project.as_str())
        .and_then(|rest| rest.strip_prefix('@'))
        .unwrap_or(&lane.reference)
}

/// `state project@N branch ready/total [failed=a,b] [notes]` for agents.
fn agent_lane(lane: &LaneSummary) -> String {
    let services = services(lane);
    if lane.index.is_none() {
        let mut line = format!(
            "{} {} {}",
            clean(&lane.state),
            clean(&lane.reference),
            lane.branch
                .as_deref()
                .map_or_else(|| clean(&lane.path.display().to_string()), clean)
        );
        if let Some(reason) = &lane.reason {
            let why = match reason.data.get("reason").and_then(Value::as_str) {
                Some("pool_exhausted") => "pool full".into(),
                Some("lanes_max") => "lanes.max reached".into(),
                Some(other) => other.replace('_', " "),
                None => reason.code.replace('_', " "),
            };
            line.push_str(&format!(" reason=\"{why}\""));
        }
        return line;
    }
    let mut line = format!("{} {}", clean(&lane.state), clean(&lane.reference));
    if let Some(branch) = &lane.branch {
        line.push_str(&format!(" {}", clean(branch)));
    }
    if matches!(
        lane.state.as_str(),
        "running" | "failed" | "starting" | "stopping"
    ) && !services.is_empty()
    {
        let ready = services.iter().filter(|unit| unit.state == "ready").count();
        line.push_str(&format!(" {ready}/{}", services.len()));
    }
    let failed: Vec<String> = lane
        .units
        .iter()
        .filter(|unit| unit.state == "failed")
        .map(|unit| clean(&unit.name))
        .collect();
    if !failed.is_empty() {
        line.push_str(&format!(" failed={}", failed.join(",")));
    }
    if let Some(power) = &lane.power {
        line.push_str(&format!(" power={}", clean(&power.level)));
    }
    for note in lane_notes(lane) {
        line.push_str(&format!(" ({note})"));
    }
    line
}

/// Units of one lane: `UNIT STATE PORT CPU MEM URL`, failed first.
fn unit_table(lane: &LaneSummary, cx: &Ctx<'_>) -> Vec<String> {
    let mut units: Vec<&UnitSummary> = lane.units.iter().collect();
    units.sort_by_key(|unit| unit.state != "failed");
    let mut rows = vec![
        ["UNIT", "STATE", "PORT", "CPU", "MEM", "URL"]
            .map(str::to_owned)
            .to_vec(),
    ];
    let mut extra = Vec::new();
    for unit in &units {
        let ports: Vec<String> = unit.ports.values().map(u16::to_string).collect();
        let mut state = state_label(unit, cx);
        if let Some(code) = unit.exit_code.filter(|_| unit.state == "failed") {
            state.push_str(&format!(" ({code})"));
        }
        if unit.gui.is_some() {
            state.push_str(", gui");
        }
        rows.push(vec![
            cx.unit_name(&unit_label(unit, cx), &unit.state, unit.color.as_deref()),
            cx.state_text(state_word(unit, cx), &state),
            if ports.is_empty() {
                "–".into()
            } else {
                ports.join(",")
            },
            unit.cpu_percent.map_or("–".into(), percent),
            unit.memory_bytes.map_or("–".into(), bytes),
            display_url(&unit.urls).map_or_else(String::new, |url| url_cell(url, cx)),
        ]);
        if let Some(reason) = &unit.reason {
            extra.push(format!(
                "  {}: {}",
                clean(&unit.name),
                words::error_message(reason).0
            ));
        }
        if orphaned(unit) {
            let note = format!("{}: {}", clean(&unit.name), orphan_note(unit));
            extra.push(format!("  {}", cx.state_text(&unit.state, &note)));
        }
        if let Some(drift) = &unit.drift {
            extra.push(format!(
                "  {}: {}",
                clean(&unit.name),
                words::unit_drift(drift)
            ));
        }
        if let Some(note) = unit.gui.as_ref().and_then(words::gui_note) {
            extra.push(format!("  {}: {note}", clean(&unit.name)));
        }
        if let Some(gui) = &unit.gui {
            let label = format!("{}:{}", unit.lane, unit.name);
            for note in words::gui_codec_notes(gui)
                .into_iter()
                .chain(words::gui_x11_note(gui))
                .chain(words::gui_viewer_note(gui, &label))
            {
                extra.push(format!("  {}: {note}", clean(&unit.name)));
            }
        }
        extra.extend(leftover_notes(
            &format!("  {}: ", clean(&unit.name)),
            &unit.left_running,
            &unit.escaped,
        ));
    }
    // Containers with a Docker stats sample are running; the rest stay in `infra status`.
    for container in lane
        .containers
        .iter()
        .filter(|c| c.cpu_percent.is_some() || c.memory_bytes.is_some())
    {
        let ports: Vec<String> = container.ports.values().map(u16::to_string).collect();
        let kind = if container.shared {
            "shared container"
        } else {
            "container"
        };
        rows.push(vec![
            cx.unit_name(&clean(&container.name), "ready", container.color.as_deref()),
            cx.state_text("idle", kind),
            if ports.is_empty() {
                "–".into()
            } else {
                ports.join(",")
            },
            container.cpu_percent.map_or("–".into(), percent),
            container.memory_bytes.map_or("–".into(), bytes),
            display_url(&container.urls).map_or_else(String::new, |url| url_cell(url, cx)),
        ]);
    }
    let mut lines = table(&rows, "  ");
    lines.extend(extra);
    lines
}

/// `lane new`: the created lane. The action that ends without starting it adds
/// the `next:` command ([`crate::Report::next`]).
pub(super) fn lane_new(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let Ok(lane) = serde_json::from_value::<LaneSummary>(data["lane"].clone()) else {
        return tree(data);
    };
    let mut line = format!("created {}", clean(&lane.reference));
    // Another lane for an existing folder answers to its name too.
    if let Some(name) = data.get("name").and_then(Value::as_str) {
        line.push_str(&format!(" named {}", clean(name)));
    }
    if let Some(branch) = &lane.branch {
        line.push_str(&format!(" ({})", clean(branch)));
    }
    // The project's folder; daemons before it existed send only the worktree root.
    let folder = data
        .get("folder")
        .and_then(Value::as_str)
        .map_or_else(|| lane.path.display().to_string(), str::to_owned);
    line.push_str(&format!(" at {}", clean(&folder)));
    let mut lines = vec![line];
    for note in lane_notes(&lane) {
        lines.push(format!("  {note}"));
    }
    lines.extend(lane_warning_lines(&lane, cx));
    lines
}

/// `lane clean`: what was stopped and run, with failures spelled out.
pub(super) fn lane_clean(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let lane = text(data, "lane");
    let stopped = list(data, "stopped").len();
    let tasks = list(data, "tasks");
    let teardown = list(data, "teardown");
    let mut summary = format!("cleaned {lane}: stopped {}", plural(stopped, "unit"));
    let names = |entries: &[Value], key: &str| -> String {
        entries
            .iter()
            .map(|entry| text(entry, key))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !tasks.is_empty() {
        summary.push_str(&format!(", ran {}", names(tasks, "task")));
    }
    if !teardown.is_empty() {
        summary.push_str(&format!(", teardown {}", names(teardown, "entry")));
    }
    let mut lines = vec![summary];
    for (entry, key) in tasks
        .iter()
        .map(|t| (t, "task"))
        .chain(teardown.iter().map(|t| (t, "entry")))
    {
        let ignored = entry.get("ignored").and_then(Value::as_bool) == Some(true);
        let note = if ignored { " (ignored)" } else { "" };
        match hook_task_end(entry) {
            HookTaskEnd::Exited => continue,
            HookTaskEnd::Error(code) => {
                lines.push(format!(
                    "  {} {}: {code}",
                    cx.state("failed"),
                    text(entry, key)
                ));
                continue;
            }
            HookTaskEnd::Ended(state, detail) => {
                let detail = detail.map(|detail| format!(": {detail}"));
                lines.push(format!(
                    "  {} {}{}{note}",
                    cx.state(&state),
                    text(entry, key),
                    detail.unwrap_or_default()
                ));
                continue;
            }
            // Daemons before `state` sent the exit code alone.
            HookTaskEnd::Unnamed => {}
        }
        if let Some(code) = int(entry, "exit_code").filter(|code| *code != 0) {
            lines.push(format!(
                "  {} {} exit={code}{note}",
                cx.state("failed"),
                text(entry, key)
            ));
        }
    }
    if let Some(error) = data.get("infra").and_then(|infra| infra.get("error")) {
        lines.push(format!("  infra: {}", text(error, "message")));
    }
    if let Some(shared) = data.get("shared_infra") {
        lines.push(format!("  {}", shared_infra_line(shared)));
    }
    lines.extend(data_left_line(data));
    lines
}

/// What the clean of a project's last lane did to its shared containers, from
/// its `shared_infra` field (`lane clean`, and per lane in `lane gc`).
fn shared_infra_line(shared: &Value) -> String {
    let infra_down = Hint::command(["infra", "down"]).0;
    if let Some(error) = shared.get("error") {
        format!(
            "could not stop the shared containers: {}; {infra_down} in the project's folder stops them",
            clean(&text(error, "message"))
        )
    } else if shared.get("skipped").is_some() {
        let way_out = match text(shared, "skipped").as_str() {
            "docker_unavailable" => format!("{infra_down} stops them once it is"),
            "no_config" => {
                format!("{infra_down} in a worktree whose project file loads stops them")
            }
            _ => format!("{infra_down} stops them once the file loads"),
        };
        format!(
            "shared containers not stopped: {}; {way_out}",
            shared_skipped(shared)
        )
    } else {
        "stopped shared containers (data kept)".into()
    }
}

/// Why `lane clean` would not or did not stop the shared containers, from a
/// `shared_infra: {skipped, message}` field, worded by its code.
fn shared_skipped(shared: &Value) -> String {
    match (text(shared, "skipped").as_str(), text(shared, "message")) {
        ("docker_unavailable", _) => "Docker is not available".into(),
        ("no_config", _) => "the primary worktree has no devlanes.yaml for this project".into(),
        (_, message) if message.is_empty() => "the project file does not load".into(),
        (_, message) => clean(&message),
    }
}

/// `lane clean --dry-run`: one row per thing the clean would stop, run, remove,
/// delete or free, then the command that cleans.
pub(super) fn lane_clean_plan(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let lane = text(data, "lane");
    let size = |value: &Value| value.as_u64().map_or_else(|| "size unknown".into(), bytes);
    let mut rows: Vec<Vec<String>> = Vec::new();
    for unit in list(data, "running") {
        let agent = unit.pointer("/actor/agent_id").and_then(Value::as_str);
        rows.push(vec![
            "stop".into(),
            match (agent, cx.agent()) {
                (Some(agent), true) => format!("{} actor={}", text(unit, "unit"), clean(agent)),
                (Some(agent), false) => {
                    format!("{} (started by {})", text(unit, "unit"), clean(agent))
                }
                (None, _) => text(unit, "unit"),
            },
        ]);
    }
    for (verb, entry) in list(data, "tasks").iter().map(|task| ("run", task)).chain(
        list(data, "teardown")
            .iter()
            .map(|entry| ("teardown", entry)),
    ) {
        let mut what = text(entry, "name");
        let container = text(entry, "container");
        if !container.is_empty() {
            what.push_str(&format!(" (in {container})"));
        }
        let run = text(entry, "run");
        if !run.is_empty() {
            what.push_str(&format!(": {}", super::cap_line(&run, 120)));
        }
        rows.push(vec![verb.into(), what]);
    }
    for container in list(data, "containers") {
        let kind = match text(container, "kind").as_str() {
            "compose" => "compose container",
            _ => "container",
        };
        rows.push(vec![
            "remove".into(),
            format!("{kind} {}", text(container, "name")),
        ]);
    }
    let compose = text(data, "compose_project");
    if !compose.is_empty() {
        rows.push(vec!["remove".into(), format!("compose project {compose}")]);
    }
    for volume in list(data, "volumes") {
        rows.push(vec![
            "remove".into(),
            format!(
                "volume {} ({})",
                text(volume, "name"),
                size(&volume["bytes"])
            ),
        ]);
    }
    if let Some(dir) = data.get("data_dir").filter(|dir| dir.is_object()) {
        rows.push(vec![
            "delete".into(),
            format!("data {} ({})", text(dir, "path"), size(&dir["bytes"])),
        ]);
        rows.push(vec![
            "delete".into(),
            format!("logs ({})", size(&data["logs_bytes"])),
        ]);
    }
    if data.get("history").and_then(Value::as_bool) == Some(true) {
        rows.push(vec!["delete".into(), "run and task history".into()]);
    }
    let shared = data.get("shared_infra");
    if shared.and_then(Value::as_str) == Some("stop") {
        rows.push(vec!["stop".into(), "shared containers (data kept)".into()]);
    }
    if let (Some(start), Some(count)) = (
        data.pointer("/ports/start").and_then(Value::as_u64),
        data.pointer("/ports/size").and_then(Value::as_u64),
    ) {
        let end = (start + count).saturating_sub(1);
        rows.push(vec!["free".into(), format!("ports {start}-{end}")]);
    }
    let branch = text(data, "branch");
    let mut lines = vec![if branch.is_empty() {
        format!("would clean {lane}:")
    } else {
        format!("would clean {lane} ({branch}):")
    }];
    if rows.is_empty() {
        lines.push("  nothing to stop, run or delete".into());
    } else if cx.agent() {
        lines.extend(rows.iter().map(|row| format!("  {}", row.join(" "))));
    } else {
        lines.extend(table(&rows, "  "));
    }
    let skipped = text(data, "hooks_skipped");
    if !skipped.is_empty() {
        let reason = match skipped.as_str() {
            "worktree_missing" => "the worktree is gone".to_owned(),
            "needs_env" => "the lane needs a start from a shell first".to_owned(),
            "unassigned" => "the worktree has no lane".to_owned(),
            other => other.replace('_', " "),
        };
        lines.push(cx.skipped("lane.clean tasks and teardown", Some(&reason)));
    }
    if let Some(error) = data.get("infra_error").and_then(Value::as_str) {
        lines.push(cx.warning(&format!("containers unknown: {}", clean(error))));
    }
    if let Some(shared) = shared.filter(|shared| shared.get("skipped").is_some()) {
        lines.push(cx.warning(&format!(
            "shared containers: not stopped, {}",
            shared_skipped(shared)
        )));
    }
    lines.push(format!(
        "next: {}",
        Hint::command(["lane", "clean", lane.as_str(), "--yes"]).0
    ));
    lines
}

/// The note for a lane data folder `lane clean` could not delete.
fn data_left_line(data: &Value) -> Option<String> {
    let path = text(data, "data_left");
    (!path.is_empty()).then(|| format!("  {}", data_left_note(&path)))
}

/// What to do about a lane data folder a clean could not delete.
fn data_left_note(path: &str) -> String {
    format!(
        "could not delete the lane data folder {}; once no program has a file in it open, {} deletes it",
        clean(path),
        Hint::command(["lane", "gc"]).0
    )
}

/// `debug freeze`: `frozen acme@2`, and what thaws it.
pub(super) fn freeze(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let lane = text(data, "lane");
    let level = match text(data, "level") {
        level if level.is_empty() => "frozen".to_owned(),
        level => level,
    };
    vec![
        format!("{} {lane}", cx.state(&level)),
        format!(
            "  a request, a connection or a command thaws it, or run {}",
            Hint::command(["debug", "thaw", lane.as_str()]).0
        ),
    ]
}

/// `debug thaw`: `thawed acme@2`, or that the lane was already running normally.
pub(super) fn thaw(data: &Value) -> Vec<String> {
    let lane = text(data, "lane");
    if data.get("thawed").and_then(Value::as_bool) == Some(true) {
        vec![format!("thawed {lane}")]
    } else {
        vec![format!("{lane} was not throttled or frozen")]
    }
}

/// `lane gc`: removed lanes and port offsets.
pub(super) fn lane_gc(data: &Value) -> Vec<String> {
    let cleaned: Vec<String> = list(data, "cleaned").iter().map(display_value).collect();
    let offsets = int(data, "offsets_removed").unwrap_or(0);
    let lanes = if cleaned.is_empty() {
        "no lanes to clean".into()
    } else {
        format!("cleaned {}", cleaned.join(", "))
    };
    let mut lines = vec![format!("{lanes}; removed {offsets} unused port offsets")];
    // Lanes whose worktree is gone but whose units still run: gc never stops anything.
    for lane in list(data, "kept_running").iter().map(display_value) {
        lines.push(format!(
            "kept {lane}: its worktree is gone but units still run; stop them with {}, then run {} again",
            Hint::command(["stop", "--lane", lane.as_str()]).0,
            Hint::command(["lane", "gc"]).0
        ));
    }
    if let Some(shared) = data.get("shared_infra").and_then(Value::as_object) {
        for (lane, stop) in shared {
            lines.push(format!("{}: {}", clean(lane), shared_infra_line(stop)));
        }
    }
    for path in list(data, "data_left").iter().map(display_value) {
        lines.push(data_left_note(&path));
    }
    lines
}

/// `exec`: the adopted unit, the lane variables it went without, and how to
/// follow or stop it.
pub(super) fn exec(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let Ok(unit) = serde_json::from_value::<UnitSummary>(data.clone()) else {
        return tree(data);
    };
    let mut line = unit_line(&unit, cx);
    if let Some(pid) = unit.pid {
        line.push_str(&format!(" pid={pid}"));
    }
    let target = format!("{}:{}", unit.lane, unit.name);
    // Agents cannot follow without --timeout; they read the latest lines instead.
    let logs = if cx.mode == OutputMode::Agent {
        Hint::command(["logs", target.as_str(), "--tail", "100"])
    } else {
        Hint::command(["logs", target.as_str(), "-f"])
    };
    let mut lines = vec![line];
    lines.extend(
        words::left_out(data)
            .into_iter()
            .map(|note| format!("  {note}")),
    );
    lines.push(format!("  logs: {}", logs.0));
    lines.push(format!(
        "  stop: {}",
        Hint::command(["stop", target.as_str()]).0
    ));
    lines
}

/// `wait`: the target's final state, with the failure tail when it failed.
pub(super) fn wait(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let lane = text(data, "lane");
    let unit = text(data, "unit");
    let target = if unit.is_empty() {
        lane.clone()
    } else {
        format!("{lane}:{unit}")
    };
    let state = text(data, "state");
    let word = match state.as_str() {
        "stopping" => "stopped",
        other => other,
    };
    let mut line = format!("{} {target}", cx.state(word));
    if let Some(code) = int(data, "exit_code") {
        line.push_str(&format!(" exit={code}"));
    }
    let mut lines = vec![line];
    match word {
        "failed" => {
            let failed: Vec<String> = list(data, "failed").iter().map(display_value).collect();
            if unit.is_empty() && !failed.is_empty() {
                lines.push(format!("  failed units: {}", failed.join(", ")));
            }
            if let Some(reason) = data
                .get("reason")
                .and_then(|r| serde_json::from_value::<RpcError>(r.clone()).ok())
            {
                lines.push(format!("  {}", words::error_message(&reason).0));
            }
            lines.extend(super::tail_lines_in(
                list(data, "log_tail"),
                list(data, "log_tail_styled"),
                cx,
            ));
            let first = failed.first().cloned().unwrap_or(unit);
            if !first.is_empty() {
                lines.push(format!("  more: {}", Hint::logs(&lane, &first, 200).0));
            }
        }
        "idle" => lines.push(format!(
            "  not started; {}",
            if unit.is_empty() {
                Hint::command(["start", "--lane", lane.as_str()])
            } else {
                Hint::command(["start", target.as_str()])
            }
            .0
        )),
        // Never ready: nothing supervises it, so its readiness cannot be checked.
        "orphaned" if !unit.is_empty() => {
            let pid = int(data, "pid")
                .map(|pid| format!(" (pid {pid})"))
                .unwrap_or_default();
            lines.push(format!(
                "  left running by a previous daemon{pid} and not supervised; stop it, then start it: {}",
                Hint::command(["stop", unit.as_str(), "--lane", lane.as_str()]).0
            ));
        }
        _ => {}
    }
    lines
}

/// `errors`: crashes, error lines and port conflicts per unit.
pub(super) fn errors(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let mut items: Vec<&Value> = list(data, "items").iter().collect();
    if items.is_empty() {
        return vec!["no errors".into()];
    }
    if cx.agent() {
        items.sort_by_key(|item| text(item, "state") != "failed");
    }
    let mut lines = Vec::new();
    for item in items {
        let (lane, unit) = (text(item, "lane"), text(item, "unit"));
        let mut line = format!("{} {lane}:{unit}", cx.state(&text(item, "state")));
        if let Some(code) = int(item, "exit_code") {
            line.push_str(&format!(" exit={code}"));
        }
        if let Some(crashes) = int(item, "crashes").filter(|n| *n > 0) {
            line.push_str(&format!(" crashes={crashes}"));
        }
        lines.push(line);
        if let Some(reason) = item
            .get("reason")
            .and_then(|r| serde_json::from_value::<RpcError>(r.clone()).ok())
        {
            lines.push(format!("  {}", words::error_message(&reason).0));
        }
        for conflict in list(item, "port_conflicts") {
            lines.push(match conflict.get("pid").filter(|pid| !pid.is_null()) {
                Some(pid) => format!(
                    "  port {} is held by PID {}",
                    display_value(&conflict["port"]),
                    display_value(pid)
                ),
                None => format!(
                    "  port {} is held by another process",
                    display_value(&conflict["port"])
                ),
            });
        }
        lines.extend(super::tail_lines_in(
            list(item, "error_lines"),
            list(item, "error_lines_styled"),
            cx,
        ));
        if cx.agent() {
            lines.push(format!("  more: {}", Hint::logs(&lane, &unit, 200).0));
        }
    }
    lines
}

/// `why`: the unit's state and each reason with the command that addresses it.
pub(super) fn why(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let (lane, unit) = (text(data, "lane"), text(data, "unit"));
    let mut lines = vec![format!("{} {lane}:{unit}", cx.state(&text(data, "state")))];
    let leftovers = leftover_notes_of("  ", data);
    let reasons = list(data, "reasons");
    if reasons.is_empty() {
        lines.extend(leftovers);
        lines.push(format!(
            "  no blocking reason found; {}",
            Hint::logs(&lane, &unit, 200).0
        ));
        return lines;
    }
    for reason in reasons {
        let code = text(reason, "code");
        let (message, hint) = words::reason(
            &code,
            reason.get("data").unwrap_or(&Value::Null),
            &lane,
            &unit,
        );
        lines.push(match hint {
            Some(hint) => format!("  {message} ({})", hint.0),
            None => format!("  {message}"),
        });
    }
    lines.extend(leftovers);
    lines
}

/// The scheme and `:port` (none for the default port) a browser reaches the
/// proxy on, from the `hosts` listener facts: HTTPS when bound, else HTTP.
fn listener_origin(data: &Value) -> Option<(&'static str, String)> {
    let proxy = data.get("proxy")?;
    [("https", 443), ("http", 80)]
        .into_iter()
        .find_map(|(scheme, default)| {
            let entry = proxy.get(scheme)?;
            if entry.get("bound").and_then(Value::as_bool) != Some(true) {
                return None;
            }
            let port = entry.get("port").and_then(Value::as_u64)?;
            Some((
                scheme,
                if port == default {
                    String::new()
                } else {
                    format!(":{port}")
                },
            ))
        })
}

/// `hosts`: every route as `host -> lane:unit port state`, then listener facts.
pub(super) fn hosts(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let items = list(data, "items");
    let mut lines = Vec::new();
    if items.is_empty() {
        lines.push("no routes; start a lane to add its hostnames".into());
    } else if cx.agent() {
        for item in items {
            let mut line = format!(
                "{} {} -> {}:{} port={}",
                text(item, "state"),
                text(item, "host"),
                text(item, "lane"),
                text(item, "unit"),
                display_value(&item["port"])
            );
            if item.get("fallback").and_then(Value::as_bool) == Some(true) {
                line.push_str(" fallback");
            }
            lines.push(line);
        }
    } else {
        let mut rows = vec![
            ["HOST", "", "TARGET", "PORT", "STATE"]
                .map(str::to_owned)
                .to_vec(),
        ];
        let origin = listener_origin(data);
        for item in items {
            let name = text(item, "host");
            let mut host = match &origin {
                Some((scheme, port)) => cx.link(&name, &format!("{scheme}://{name}{port}")),
                None => name,
            };
            if item.get("fallback").and_then(Value::as_bool) == Some(true) {
                host.push_str(" (fallback)");
            }
            rows.push(vec![
                host,
                "->".into(),
                format!("{}:{}", text(item, "lane"), text(item, "unit")),
                display_value(&item["port"]),
                cx.state(&text(item, "state")),
            ]);
        }
        lines.extend(table(&rows, ""));
    }
    lines.extend(client_route_lines(items));
    if let Some(proxy) = data.get("proxy").filter(|proxy| proxy.is_object()) {
        let listener = |name: &str| -> Option<String> {
            let entry = proxy.get(name)?;
            Some(
                if entry.get("bound").and_then(Value::as_bool) == Some(true) {
                    let mut text = format!("{name} :{}", display_value(&entry["port"]));
                    if let Some(reason) = entry.get("fallback_reason").and_then(Value::as_str) {
                        text.push_str(&format!(" ({})", clean(reason)));
                    }
                    text
                } else {
                    let why = entry
                        .get("error")
                        .or_else(|| entry.get("reason"))
                        .map(display_value)
                        .unwrap_or_else(|| "not bound".into());
                    format!("{name} off ({})", why.replace('_', " "))
                },
            )
        };
        let parts: Vec<String> = ["http", "https"].into_iter().filter_map(listener).collect();
        if !parts.is_empty() {
            lines.push(format!("proxy: {}", parts.join(", ")));
        }
    }
    lines.extend(route_warnings(data).iter().map(|line| cx.warning(line)));
    lines
}

/// On a box, one line per connected client that reports its mirror: how
/// many of the routes open there, and on which HTTPS port when it is not the
/// default: `on laptop: 3 of 4 hostnames reachable (port 8443)`.
fn client_route_lines(items: &[Value]) -> Vec<String> {
    // (client, reachable, total, port of a reachable URL), in first-seen order.
    let mut clients: Vec<(String, usize, usize, Option<String>)> = Vec::new();
    for client in items.iter().flat_map(|item| list(item, "clients")) {
        let name = text(client, "client");
        let index = match clients.iter().position(|(known, ..)| *known == name) {
            Some(index) => index,
            None => {
                clients.push((name, 0, 0, None));
                clients.len() - 1
            }
        };
        let entry = &mut clients[index];
        entry.2 += 1;
        if client.get("reachable").and_then(Value::as_bool) == Some(true) {
            entry.1 += 1;
            if entry.3.is_none() {
                entry.3 = client
                    .get("url")
                    .and_then(Value::as_str)
                    .and_then(|url| url.strip_prefix("https://"))
                    .and_then(|rest| rest.split('/').next())
                    .and_then(|authority| authority.rsplit_once(':'))
                    .map(|(_, port)| clean(port));
            }
        }
    }
    clients
        .into_iter()
        .map(|(name, reachable, total, port)| {
            let port = port
                .map(|port| format!(" (port {port})"))
                .unwrap_or_default();
            format!("on {name}: {reachable} of {total} hostnames reachable{port}")
        })
        .collect()
}

/// `host_conflict` and `host_rejected` warnings, then the entries the proxy
/// dropped, one line each without a marker (`hosts` and `doctor` add their own).
pub(super) fn route_warnings(data: &Value) -> Vec<String> {
    let mut lines: Vec<String> = list(data, "warnings")
        .iter()
        .chain(list(data, "route_warnings").iter())
        .map(|warning| words::lane_warning(&text(warning, "code"), &warning["data"]))
        .collect();
    for rejected in list(&data["proxy"], "rejected") {
        lines.push(format!(
            "proxy dropped {} ({}:{}): {}",
            text(rejected, "host"),
            text(rejected, "lane"),
            text(rejected, "unit"),
            text(rejected, "reason")
        ));
    }
    lines
}
