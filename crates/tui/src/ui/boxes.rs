//! Boxes on screen: the pane of a box lane, which shows a unit's details
//! (state, ports with their mirror state, hostnames with the URL that opens
//! here, syncs) where a local unit has its terminal, above a service's or
//! task's log when this machine's daemon reads it, and the boxes view (`B`)
//! with a table of the boxes, how each connection runs and what it mirrors,
//! the selected box's detail, then this machine as a box with the clients
//! that connect to it.

use devlanes_proto::LaneSummary;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::list::{container_look, lane_summary};
use super::pane::{
    LABEL, banner, details, field, highlight_copy, render_box, render_terminal, sentence, title,
    unit_facts_title,
};
use super::{draw_box, fit, unit_look};
use crate::app::{App, AttachState, Attached, BoxPart, Grey, PaneMode};
use crate::boxes::{BoxHost, RegistryUnit, containers_run};
use crate::clients::{Client, short_id};
use crate::text::{self, clean, clip};
use crate::theme::{Glyph, Theme, Tone};
use crate::tree::{self, Role, RowId};

/// The pane for the selected row of box lane `box_lane` (`acme@1`) of `host`.
pub(super) fn pane(
    app: &App,
    host: &BoxHost,
    box_lane: &str,
    lane: &LaneSummary,
    frame: &mut Frame,
    boxed: Rect,
    area: Rect,
) {
    let theme = &app.theme;
    let width = usize::from(area.width).max(1);
    // Said once, where the box is named: nothing here changes the lane.
    let right = vec![
        Span::styled("read-only", theme.tone(Tone::Attention)),
        Span::styled(format!(" on {}", clean(&host.host)), theme.quiet()),
    ];
    let mut lines = notes(app, host, box_lane, &lane.reference, width);
    // The refusal banner names a command on the box already.
    let refused = app
        .refusal
        .as_ref()
        .is_some_and(|(selected, _)| app.selected.as_ref() == Some(selected));
    let elsewhere = |what: &str, command: &str| {
        if refused {
            Vec::new()
        } else {
            read_only(host, what, command, width)
        }
    };
    match app.selected_id().cloned() {
        Some(RowId::Unit(name)) => {
            let unit = lane.units.iter().find(|u| u.name == name);
            // A box port is no address here unless the unit's URLs list it.
            let (label, facts) = match unit {
                Some(unit) if unit.urls.is_empty() => {
                    let look = unit_look(theme, unit, app.spin);
                    let facts = vec![Span::styled(look.word, theme.tone(look.tone))];
                    (tree::short_name(unit).to_owned(), facts)
                }
                Some(unit) => (
                    tree::short_name(unit).to_owned(),
                    unit_facts_title(app, unit),
                ),
                None => (name.clone(), Vec::new()),
            };
            let log = app
                .attached
                .as_ref()
                .filter(|a| a.remote.is_some() && a.lane == lane.reference && a.unit == name);
            let streaming = log.filter(|a| !matches!(a.state, AttachState::Failed(_)));
            render_box(app, frame, boxed, title(&label, &name, app), facts, right);
            let unit_lines = unit_lines(app, host, box_lane, lane, &name, width);
            if let Some(attached) = streaming {
                lines.extend(unit_lines);
                render_log(app, host, attached, lines, frame, boxed, area);
                return;
            }
            // The log could not be read here: why, then the details and the
            // command that reads it on the box.
            if let Some(AttachState::Failed(reason)) = log.map(|a| &a.state) {
                let tone = if reason.code.as_deref() == Some("box_logs_unsupported") {
                    Tone::Attention
                } else {
                    Tone::Failure
                };
                lines.extend(field(
                    theme,
                    "logs",
                    &reason.summary,
                    width,
                    theme.tone(tone),
                ));
            }
            lines.extend(unit_lines);
            let command = format!("devlanes logs {box_lane}:{name}");
            lines.extend(elsewhere("Logs", &command));
        }
        Some(RowId::Container(name)) => {
            let container = lane.containers.iter().find(|c| c.name == name);
            let facts = container
                .map(|c| {
                    let (_, tone, word) = container_look(app, Some(lane), c);
                    vec![Span::styled(word, theme.tone(tone))]
                })
                .unwrap_or_default();
            render_box(app, frame, boxed, title(&name, "", app), facts, right);
            if let Some(registered) = host.unit(box_lane, &name) {
                lines.extend(endpoint_lines(app, host, box_lane, registered, width));
            }
            let command = format!("devlanes status {box_lane}");
            lines.extend(elsewhere("Status", &command));
        }
        Some(RowId::Section(_) | RowId::Group(..)) => {
            let label = match app.selected_id() {
                Some(RowId::Section(section)) => section.name().to_owned(),
                Some(RowId::Group(_, group)) => clean(group),
                _ => String::new(),
            };
            render_box(app, frame, boxed, title(&label, "", app), Vec::new(), right);
            let members = app
                .rows()
                .into_iter()
                .find(|row| Some(&row.id) == app.selected_id())
                .map(|row| row.members)
                .unwrap_or_default();
            lines.extend(members_table(app, lane, &members, width));
        }
        _ => {
            render_box(
                app,
                frame,
                boxed,
                title(box_lane, "", app),
                lane_summary(app, lane),
                right,
            );
            lines.extend(lane_lines(app, host, box_lane, lane, width));
            let command = format!("devlanes status {box_lane}");
            lines.extend(elsewhere("Status", &command));
        }
    }
    details(frame, lines, area, app);
}

/// Box unit `name`'s state on the box, then its ports, hostnames and syncs.
fn unit_lines(
    app: &App,
    host: &BoxHost,
    box_lane: &str,
    lane: &LaneSummary,
    name: &str,
    width: usize,
) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let mut lines = Vec::new();
    let unit = lane.units.iter().find(|u| u.name == name);
    if let (Some(unit), Some(registered)) = (unit, host.unit(box_lane, name)) {
        let look = unit_look(theme, unit, app.spin);
        lines.extend(field(
            theme,
            "state",
            &format!("{} on the box", look.word),
            width,
            theme.tone(look.word_tone),
        ));
        if tree::role(unit) == Role::Task {
            lines.extend(sentence(
                "The box reports a task's state only.",
                width,
                Vec::new(),
                theme.quiet(),
            ));
        }
        lines.extend(endpoint_lines(app, host, box_lane, registered, width));
    }
    lines
}

/// The details above the selected box unit's log: the pane's banners, then
/// [`unit_lines`]. Empty when no box unit is selected.
fn log_header(app: &App, width: usize) -> Vec<Line<'static>> {
    let Some(lane) = app.selected_lane() else {
        return Vec::new();
    };
    let Some((host, box_lane)) = app.box_lane(&lane.reference) else {
        return Vec::new();
    };
    let Some(RowId::Unit(name)) = app.selected_id() else {
        return Vec::new();
    };
    let mut lines = notes(app, host, &box_lane, &lane.reference, width);
    lines.extend(unit_lines(app, host, &box_lane, lane, name, width));
    lines
}

/// Rows of a pane `height` rows high that `lines` of details take above a
/// log, with the rule under them: a third of the pane at most, so the log
/// keeps the most room. Zero when the pane has no room for them.
fn header_rows(lines: usize, height: u16) -> u16 {
    let rows = u16::try_from(lines).unwrap_or(u16::MAX).min(height / 3);
    if rows == 0 { 0 } else { rows + 1 }
}

/// The rows the details of the selected box unit take above its log in a
/// pane of `width` x `height`, the rule under them included.
pub(crate) fn log_header_rows(app: &App, width: u16, height: u16) -> u16 {
    let lines = log_header(app, usize::from(width).max(1)).len();
    header_rows(lines, height)
}

/// A box unit's pane while its log shows: `lines` of details on top, cut to
/// [`header_rows`], a rule that says where the log comes from, then the log.
fn render_log(
    app: &App,
    host: &BoxHost,
    attached: &Attached,
    lines: Vec<Line<'static>>,
    frame: &mut Frame,
    boxed: Rect,
    area: Rect,
) {
    let header = header_rows(lines.len(), area.height);
    if header > 0 {
        let rect = Rect::new(area.x, area.y, area.width, header - 1);
        if app.zoom {
            // `z` would unzoom here: what did not fit ends in `…` alone.
            let mut lines = lines;
            if lines.len() > usize::from(rect.height) {
                lines.truncate(usize::from(rect.height).saturating_sub(1));
                lines.push(Line::styled("…", app.theme.quiet()));
            }
            frame.render_widget(Paragraph::new(lines), rect);
        } else {
            details(frame, lines, rect, app);
        }
        let label = log_mode(host, attached);
        super::pane::divider(app, frame, boxed, area.y + header - 1, &label);
    }
    let grid = Rect::new(
        area.x,
        area.y + header,
        area.width,
        area.height.saturating_sub(header),
    );
    render_terminal(app, attached, frame, grid, false);
    if let PaneMode::Copy(state) = &attached.mode {
        highlight_copy(&app.theme, *state, frame, grid);
    }
}

/// The label of the rule above a box unit's log: where the log comes from,
/// and whether it is still loading, ended or scrolled, or the copy keys, as
/// a container's pane words them. The title's right keeps `read-only`,
/// which a narrow pane cuts its other words from, so the log's state goes
/// here.
fn log_mode(host: &BoxHost, attached: &Attached) -> String {
    let from = format!("logs from {}", clean(&host.host));
    match (&attached.mode, &attached.state) {
        (PaneMode::Copy(_), _) => "selecting · v mark · y copy · esc cancel".to_owned(),
        (_, AttachState::Opening) => format!("{from} · loading…"),
        (_, AttachState::Closed) => format!("{from} · ended"),
        _ if attached.screen.scroll_offset() > 0 => {
            format!("{from} · {} lines up", attached.screen.scroll_offset())
        }
        _ => from,
    }
}

/// Banners above a box lane's details: a key that just did nothing here and
/// what to run on the box instead, a link that is down, so what shows is the
/// last known state, and a lane this machine does not mirror. `reference`
/// is the lane's in the TUI, `acme@1 @hetzner`.
fn notes(
    app: &App,
    host: &BoxHost,
    box_lane: &str,
    reference: &str,
    width: usize,
) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let attention = |text: &str, rest: &[String]| {
        let mut lines = banner(theme, Glyph::Attention, Tone::Attention, text, rest, width);
        lines.push(Line::from(""));
        lines
    };
    let mut lines = Vec::new();
    if let Some((selected, text)) = &app.refusal
        && app.selected.as_ref() == Some(selected)
    {
        lines.extend(attention(text, &[]));
    }
    let name = clean(&host.host);
    let down = match host.state.as_str() {
        "connected" => None,
        "needs_auth" => Some((
            format!("{name} needs you to sign in again, so this is its last known state."),
            vec![format!("Press B, then enter on {name} to sign in.")],
        )),
        "needs_pairing" if host.is_p2p() => Some((
            format!("{name} needs a new pairing code, so this is its last known state."),
            vec![format!(
                "On {name}, press p in its Boxes view or run devlanes daemon pair. Then press B, \
                 enter on {name} and paste the pairing code."
            )],
        )),
        "needs_pairing" => Some((
            format!("{name} needs a new short pairing code, so this is its last known state."),
            vec![format!(
                "Run devlanes daemon pair --short on {name}. Then press B and enter on {name}."
            )],
        )),
        "reconnecting" | "connecting" => Some((
            format!("{name} is reconnecting, so this is its last known state."),
            Vec::new(),
        )),
        state => Some((
            format!(
                "{name} is {}, so this is its last known state.",
                clean(state)
            ),
            Vec::new(),
        )),
    };
    if let Some((down, rest)) = down {
        lines.extend(attention(&down, &rest));
    }
    if let Some(grey) = app.grey(reference) {
        match grey_note(&grey) {
            Some((note, commands)) => lines.extend(attention(&note, &commands)),
            // A daemon without `remote.use` says why, and nothing switches it.
            None => {
                let reason = host
                    .skipped(box_lane)
                    .map_or_else(|| clean(&grey.reason), |skipped| skip_reason(app, skipped));
                lines.extend(attention(
                    &format!("Not mirrored here because {reason}."),
                    &["Its ports and hostnames are mirrored once that changes.".to_owned()],
                ));
            }
        }
    }
    lines
}

/// The first line of a grey lane's pane, what serves its hostnames instead
/// and how to use this one, and the commands to run first, each on a line
/// of its own so it copies whole. `None` from daemons without `remote.use`.
pub(super) fn grey_note(grey: &Grey) -> Option<(String, Vec<String>)> {
    let serving = clean(&grey.serving);
    let note = match (grey.cause.as_deref()?, &grey.winner) {
        // Only its own containers are up, which no devlanes command stops.
        ("local_running", _) if grey.held_by_containers() => {
            let note = format!("Not mirrored. {}", containers_run(&serving, &[]));
            return Some((note, grey.containers.clone()));
        }
        ("local_running", _) => format!(
            "Not mirrored. {serving} runs on this machine. Press m to stop it and use this one."
        ),
        // This machine's own lane, which a chosen box lane took over.
        (_, Some(winner)) if grey.host.is_none() => format!(
            "{}'s {serving} is in use instead. Press m to use this one.",
            clean(winner)
        ),
        (_, Some(winner)) if grey.can_use => format!(
            "Not mirrored. {}'s {serving} is in use. Press m to use this one.",
            clean(winner)
        ),
        (_, None) if grey.can_use => {
            format!("Not mirrored. This machine's {serving} is in use. Press m to use this one.")
        }
        _ => return None,
    };
    Some((note, Vec::new()))
}

/// A skipped lane's row in the boxes view, what serves its hostnames and
/// what `m` on the row does, and the commands to run first, one per line.
/// `None` from daemons without `remote.use`.
fn skipped_words(skipped: &crate::boxes::SkippedLane) -> Option<(String, Vec<String>)> {
    let cause = skipped.cause.as_deref()?;
    let lane = clean(&skipped.lane);
    let serving = clean(skipped.serving());
    let containers = skipped.holds.as_deref() == Some("containers");
    let commands = skipped.containers_commands();
    let words = match (cause, skipped.served_by()) {
        ("local_running", _) if containers && serving == lane => {
            return Some((containers_run(&lane, &[]), commands));
        }
        ("local_running", _) if containers => {
            return Some((
                format!("{lane}: {}", containers_run(&serving, &[])),
                commands,
            ));
        }
        // `acme@0: acme@0 runs on this machine` would name the lane twice.
        ("local_running", _) if serving == lane => {
            format!("{lane} also runs on this machine. Press m to stop it and use this one.")
        }
        ("local_running", _) => {
            format!("{lane}: {serving} runs on this machine. Press m to stop it and use this one.")
        }
        (_, Some(winner)) if skipped.can_use => format!(
            "{lane}: {}'s {serving} is in use. Press m to use this one.",
            clean(winner)
        ),
        (_, None) if skipped.can_use => {
            format!("{lane}: this machine's {serving} is in use. Press m to use this one.")
        }
        _ => return None,
    };
    Some((words, Vec::new()))
}

/// Why a box lane is skipped, naming the local lane that serves its
/// hostnames when one does: local lanes win over every box, so that lane is
/// the one to stop.
fn skip_reason(app: &App, skipped: &crate::boxes::SkippedLane) -> String {
    match app.local_lane_serving(&skipped.hosts) {
        Some(local) if skipped.other.is_none() => {
            format!("this machine's {} is in use", clean(&local))
        }
        _ => clean(&skipped.reason),
    }
}

/// The last lines of a box pane: what `command` on the box gives and how to
/// run it there, `Logs on hetzner: ssh hetzner, then devlanes logs
/// acme@4:web`. The pane's title says the lane is read-only.
fn read_only(host: &BoxHost, what: &str, command: &str, width: usize) -> Vec<Line<'static>> {
    let text = format!("{what} on {}: {}", host.host, host.there(command));
    let mut lines = vec![Line::from("")];
    lines.extend(sentence(&text, width, Vec::new(), Style::new()));
    lines
}

/// One row of a details table: `label`, then `lead` (a fixed column such as
/// a port), then `value` wrapped under itself.
fn row(
    theme: &Theme,
    label: &str,
    lead: &str,
    value: &str,
    style: Style,
    width: usize,
) -> Vec<Line<'static>> {
    let indent = LABEL + text::width(lead);
    let value_width = width.saturating_sub(indent).max(8);
    text::wrap(&clean(value), value_width)
        .into_iter()
        .enumerate()
        .map(|(index, part)| {
            let (label, lead) = if index == 0 {
                (label.to_owned(), lead.to_owned())
            } else {
                (String::new(), " ".repeat(text::width(lead)))
            };
            fit(
                vec![
                    Span::styled(format!("{label:<LABEL$}"), theme.quiet()),
                    Span::raw(lead),
                    Span::styled(part, style),
                ],
                width,
            )
        })
        .collect()
}

/// One entry of a group under a label: its text, style and whether the text
/// is a URL, which never wraps so it stays one link.
type Entry = (String, Style, bool);

/// `entries` under `label`, one per line, all in the same column: beside the
/// label when every URL fits there, else each on a line of its own from
/// column 2. A URL wider than even that is cut with `…`; other text wraps.
fn group(theme: &Theme, label: &str, entries: &[Entry], width: usize) -> Vec<Line<'static>> {
    let beside = entries
        .iter()
        .all(|(text, _, url)| !url || LABEL + text::width(text) <= width);
    let mut lines = Vec::new();
    if !beside && !entries.is_empty() {
        lines.push(Line::styled(label.to_owned(), theme.quiet()));
    }
    for (index, (text, style, url)) in entries.iter().enumerate() {
        if beside {
            let label = if index == 0 { label } else { "" };
            if *url {
                lines.push(fit(
                    vec![
                        Span::styled(format!("{label:<LABEL$}"), theme.quiet()),
                        Span::styled(clean(text), *style),
                    ],
                    width,
                ));
            } else {
                lines.extend(row(theme, label, "", text, *style, width));
            }
        } else if *url {
            lines.push(fit(
                vec![Span::raw("  "), Span::styled(clean(text), *style)],
                width,
            ));
        } else {
            lines.extend(sentence(text, width, vec![Span::raw("  ")], *style));
        }
    }
    lines
}

/// Ports with their mirror state, hostnames with the URL that opens them
/// here, the unit's syncs and whether it is hidden.
fn endpoint_lines(
    app: &App,
    host: &BoxHost,
    box_lane: &str,
    unit: &RegistryUnit,
    width: usize,
) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let mut lines = Vec::new();
    let names = unit
        .ports
        .iter()
        .map(|port| text::width(&port.name))
        .max()
        .unwrap_or(0)
        .clamp(4, 12);
    for (index, port) in unit.ports.iter().enumerate() {
        let label = if index == 0 { "ports" } else { "" };
        let lead = format!(
            "{:<names$} {:>5}  ",
            clip(&clean(&port.name), names),
            port.port
        );
        let (status, tone) = port_status(host, box_lane, unit, port.port);
        lines.extend(row(theme, label, &lead, &status, theme.tone(tone), width));
        let error = host
            .port(box_lane, &unit.key.name, port.port)
            .and_then(|p| p.last_error.as_ref());
        if let Some(error) = error {
            let pad = " ".repeat(text::width(&lead));
            // `the link to the box was lost: reset` reads
            // `last try: the link to the box was lost (reset)`.
            let message = clean(&error.message);
            let text = match message.split_once(": ") {
                Some((what, detail)) => format!("last try: {what} ({detail})"),
                None => format!("last try: {message}"),
            };
            lines.extend(row(
                theme,
                "",
                &pad,
                &text,
                theme.tone(Tone::Failure),
                width,
            ));
        }
    }
    let hosts: Vec<Entry> = unit
        .hosts
        .iter()
        .map(|entry| host_status(theme, host, box_lane, &entry.host))
        .collect();
    lines.extend(group(theme, "hosts", &hosts, width));
    for (index, sync) in host.syncs_of(box_lane, &unit.key.name).enumerate() {
        let label = if index == 0 { "syncs" } else { "" };
        let leaf = sync
            .from
            .rsplit(['/', '\\'])
            .find(|part| !part.is_empty())
            .unwrap_or("sync")
            .to_owned();
        let (state, tone) = sync_state(&sync.state);
        let lead = format!("{}  ", clip(&clean(&leaf), 16));
        lines.extend(row(theme, label, &lead, state, theme.tone(tone), width));
        if let Some(error) = &sync.error {
            let pad = " ".repeat(text::width(&lead));
            lines.extend(row(
                theme,
                "",
                &pad,
                error,
                theme.tone(Tone::Failure),
                width,
            ));
        }
        let to = super::daemon::home_short(app, &sync.to);
        lines.extend(row(theme, "into", "", &to, theme.quiet(), width));
    }
    if unit.hidden {
        lines.extend(field(
            theme,
            "hidden",
            "yes, so it is never mirrored",
            width,
            theme.quiet(),
        ));
    }
    lines
}

/// What happens to box port `port` of `unit` on this machine.
fn port_status(host: &BoxHost, box_lane: &str, unit: &RegistryUnit, port: u16) -> (String, Tone) {
    if let Some(mirrored) = host.port(box_lane, &unit.key.name, port) {
        let local = mirrored.conflicts.iter().find_map(|c| c.local.as_deref());
        let holder = mirrored.conflicts.iter().find_map(|c| c.holder.as_deref());
        let state = mirrored
            .state
            .as_deref()
            .unwrap_or(if mirrored.addresses.is_empty() {
                "in_use"
            } else {
                "bound"
            });
        let relayed = if mirrored.relay.is_some() {
            ", but its hostnames still open it"
        } else {
            ""
        };
        return match (state, local) {
            ("local_lane", Some(local)) => (
                format!("not mirrored, kept for {}", clean(local)),
                Tone::Attention,
            ),
            ("bound", _) => {
                if mirrored.bound_v4() {
                    ("mirrored here".into(), Tone::Ok)
                } else {
                    ("mirrored here (IPv6 only)".into(), Tone::Ok)
                }
            }
            ("in_use", _) => {
                let text = match holder {
                    Some(holder) => format!("in use here by {}", clean(holder)),
                    None => "in use here".to_owned(),
                };
                (format!("{text}{relayed}"), Tone::Attention)
            }
            // The bind failed for another reason: the daemon's words say which.
            ("failed", _) => {
                let text = mirrored
                    .conflicts
                    .first()
                    .map_or_else(|| "cannot be bound here".to_owned(), |c| clean(&c.message));
                (format!("{text}{relayed}"), Tone::Attention)
            }
            _ => ("not bound here".into(), Tone::Quiet),
        };
    }
    if unit.hidden {
        return ("hidden on the box".into(), Tone::Quiet);
    }
    if host.skipped(box_lane).is_some() {
        return ("lane not mirrored".into(), Tone::Attention);
    }
    if !matches!(unit.state.as_str(), "ready" | "running") {
        return ("mirrored once it runs".into(), Tone::Quiet);
    }
    ("not mirrored".into(), Tone::Quiet)
}

/// A box hostname: the URL that opens it here, or why there is none; true
/// when the text is the URL alone.
fn host_status(theme: &Theme, host: &BoxHost, box_lane: &str, name: &str) -> (String, Style, bool) {
    let name = clean(name);
    if let Some(route) = host.route(&name) {
        // While the link is down the proxy answers with a page, not the box.
        let state = route
            .state
            .as_deref()
            .filter(|state| matches!(*state, "reconnecting" | "sign_in_needed" | "pairing_needed"))
            .map(|state| format!(" ({})", clean(&state.replace('_', " "))))
            .unwrap_or_default();
        return match &route.url {
            Some(url) if state.is_empty() => (clean(url), Style::new(), true),
            Some(url) => (format!("{}{state}", clean(url)), Style::new(), false),
            None => (format!("{name}{state}"), Style::new(), false),
        };
    }
    let why = if host.refused(&name) {
        suffixes(host).map_or_else(
            || "outside the names this machine routes".to_owned(),
            |names| format!("not routed here (not under {names})"),
        )
    } else if host.skipped(box_lane).is_some() {
        "not routed here (lane not mirrored)".to_owned()
    } else {
        "not routed here".to_owned()
    };
    (format!("{name}  {why}"), theme.tone(Tone::Attention), false)
}

/// The names this machine routes for the box, `.localhost, .test`; `None`
/// from daemons that do not say.
fn suffixes(host: &BoxHost) -> Option<String> {
    let names: Vec<String> = host
        .suffixes
        .iter()
        .map(|suffix| format!(".{}", clean(suffix)))
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// A sync's state in words, with its tone.
fn sync_state(state: &str) -> (&'static str, Tone) {
    match state {
        "watching" => ("up to date, following changes", Tone::Ok),
        "comparing" => ("comparing with the box", Tone::Busy),
        "syncing" => ("copying", Tone::Busy),
        "failed" => ("failed", Tone::Failure),
        "interrupted" => ("interrupted", Tone::Attention),
        _ => ("waiting", Tone::Quiet),
    }
}

/// A box lane's overview: the box, its services, tasks and infra, what is
/// mirrored and the URLs that open here.
fn lane_lines(
    app: &App,
    host: &BoxHost,
    box_lane: &str,
    lane: &LaneSummary,
    width: usize,
) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let plain = Style::new();
    let mut lines = Vec::new();
    let mut about = vec![clean(&host.host)];
    about.extend(host.transport.as_deref().map(clean));
    about.extend(host.version().map(|v| format!("devlanes {}", clean(&v))));
    lines.extend(field(theme, "box", &about.join(" · "), width, plain));
    if let Some(domain) = &lane.domain {
        lines.extend(field(theme, "domain", domain, width, plain));
    }
    let services: Vec<_> = lane
        .units
        .iter()
        .filter(|u| tree::role(u) == Role::Service)
        .collect();
    if !services.is_empty() {
        let up = services
            .iter()
            .filter(|u| matches!(u.state.as_str(), "ready" | "running"))
            .count();
        lines.extend(field(
            theme,
            "services",
            &format!("{up} of {} up", services.len()),
            width,
            plain,
        ));
        for unit in services
            .iter()
            .filter(|u| !matches!(u.state.as_str(), "ready" | "running"))
            .take(8)
        {
            let look = unit_look(theme, unit, app.spin);
            lines.push(fit(
                vec![
                    Span::raw(" ".repeat(LABEL)),
                    Span::styled(format!("{} ", look.glyph), theme.tone(look.tone)),
                    Span::raw(format!("{:<16} ", clip(&clean(unit.label()), 16))),
                    Span::styled(look.word, theme.tone(look.word_tone)),
                ],
                width,
            ));
        }
    }
    let tasks: Vec<_> = lane
        .units
        .iter()
        .filter(|u| tree::role(u) == Role::Task)
        .collect();
    if !tasks.is_empty() {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for task in &tasks {
            let word = unit_look(theme, task, 0).word;
            match counts.iter_mut().find(|(w, _)| *w == word) {
                Some(entry) => entry.1 += 1,
                None => counts.push((word, 1)),
            }
        }
        let parts: Vec<String> = counts
            .into_iter()
            .map(|(word, count)| format!("{count} {word}"))
            .collect();
        lines.extend(field(theme, "tasks", &parts.join(", "), width, plain));
    }
    let infra: Vec<String> = lane
        .containers
        .iter()
        .filter(|c| !c.hidden)
        .map(|c| {
            let port = c
                .ports
                .values()
                .next()
                .map(|p| format!(" :{p}"))
                .unwrap_or_default();
            format!("{}{port}", clean(&c.name))
        })
        .collect();
    if !infra.is_empty() {
        lines.extend(field(theme, "infra", &infra.join(", "), width, plain));
    }
    let ports: Vec<_> = host.ports.iter().filter(|p| p.lane == box_lane).collect();
    let bound = ports
        .iter()
        .filter(|p| p.state.as_deref() == Some("bound"))
        .count();
    if host.skipped(box_lane).is_none() && !ports.is_empty() {
        let mirrored = format!("{bound} of {} mirrored here", ports.len());
        lines.extend(field(theme, "ports", &mirrored, width, plain));
    }
    if let Some(proxy) = proxy_line(host) {
        lines.extend(field(theme, "proxy", &proxy, width, plain));
    }
    let urls: Vec<Entry> = host
        .routes
        .iter()
        .filter(|route| route.lane == box_lane)
        .filter_map(|route| route.url.as_deref().map(|url| (clean(url), plain, true)))
        .collect();
    lines.extend(group(theme, "urls", &urls, width));
    for (index, sync) in host.syncs.iter().filter(|s| s.lane == box_lane).enumerate() {
        let label = if index == 0 { "syncs" } else { "" };
        let (state, tone) = sync_state(&sync.state);
        let lead = format!("{}  ", clean(&sync.unit));
        lines.extend(row(theme, label, &lead, state, theme.tone(tone), width));
    }
    lines
}

/// How this machine serves the box's hostnames when the box's proxy uses
/// another HTTPS port: `proxy.https_port` is this machine's, `box_port` the
/// box's. `None` when both use the same port.
fn proxy_line(host: &BoxHost) -> Option<String> {
    let proxy = host.proxy.as_ref()?;
    let theirs = proxy.box_port?;
    let own = proxy.https_port?;
    Some(if proxy.open {
        format!("this machine serves its hostnames on {own} and on {theirs}, which its URLs use")
    } else {
        format!("this machine serves its hostnames on {own}, but its URLs use {theirs}")
    })
}

/// A section or group of a box lane: one line per unit with its state and
/// the URL that opens it here.
fn members_table(
    app: &App,
    lane: &LaneSummary,
    members: &[RowId],
    width: usize,
) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let name_width = members
        .iter()
        .filter_map(|m| match m {
            RowId::Unit(name) | RowId::Container(name) => Some(text::width(name)),
            _ => None,
        })
        .max()
        .unwrap_or(4)
        .clamp(4, 24);
    let mut lines = vec![fit(
        vec![Span::styled(
            format!("  {:<name_width$}  {:<9} url", "name", "state"),
            theme.quiet(),
        )],
        width,
    )];
    for member in members {
        let (glyph, tone, name, word, url, hidden) = match member {
            RowId::Unit(name) => {
                let Some(unit) = lane.units.iter().find(|u| u.name == *name) else {
                    continue;
                };
                let look = unit_look(theme, unit, app.spin);
                (
                    look.glyph,
                    look.tone,
                    clean(tree::short_name(unit)),
                    look.word,
                    unit.urls.first().cloned().unwrap_or_default(),
                    unit.hidden,
                )
            }
            RowId::Container(name) => {
                let Some(container) = lane.containers.iter().find(|c| c.name == *name) else {
                    continue;
                };
                let (glyph, tone, word) = container_look(app, Some(lane), container);
                (
                    glyph,
                    tone,
                    clean(name),
                    word,
                    container.urls.first().cloned().unwrap_or_default(),
                    container.hidden,
                )
            }
            _ => continue,
        };
        let name_style = if hidden { theme.quiet() } else { Style::new() };
        lines.push(fit(
            vec![
                Span::styled(format!("{glyph} "), theme.tone(tone)),
                Span::styled(
                    format!("{:<name_width$}  ", clip(&name, name_width)),
                    name_style,
                ),
                Span::styled(
                    format!("{word:<9} "),
                    theme.tone(if tone == Tone::Ok { Tone::Quiet } else { tone }),
                ),
                Span::styled(clean(&url), theme.quiet()),
            ],
            width,
        ));
    }
    lines
}

// ---- the boxes view ---------------------------------------------------------

/// The boxes view: the boxes this machine connects to on top, one row
/// each, and this machine as a box below, with the clients that connect to
/// it. One selection moves through both.
pub(super) fn render(app: &App, frame: &mut Frame, area: Rect) {
    let clients = clients_content(app, usize::from(area.width.saturating_sub(2)));
    let bottom = if app.boxes.hosts.is_empty() && !clients.rows.is_empty() {
        // Without a box, the boxes keep the lines that say so and this
        // machine's clients get the rest.
        let empty = empty_lines(&app.theme, usize::from(area.width.saturating_sub(4)).max(1));
        let top = u16::try_from(empty.len() + 2)
            .unwrap_or(u16::MAX)
            .min(area.height.saturating_sub(3))
            .max(3)
            .min(area.height);
        area.height - top
    } else {
        // This machine takes what it needs, up to half of the page; the
        // boxes get the rest.
        let needs = (clients.note.len()
            + usize::from(clients.header.is_some())
            + clients.rows.len().max(clients.empty.len()))
        .max(1);
        u16::try_from(needs + 2)
            .unwrap_or(u16::MAX)
            .min((area.height / 2).max(4))
            .min(area.height)
    };
    let top = Rect::new(area.x, area.y, area.width, area.height - bottom);
    render_hosts(app, frame, top);
    let below = Rect::new(area.x, top.bottom(), area.width, bottom);
    render_clients(app, frame, below, clients);
}

/// The boxes this machine connects to: a table with one row per box, and
/// under it the selected box's detail. The table gets the rows it needs
/// while the detail fits under it, and at least half of the box otherwise.
/// Rows past its room scroll to keep the selected box in view.
fn render_hosts(app: &App, frame: &mut Frame, area: Rect) {
    let theme = &app.theme;
    let hosts = &app.boxes.hosts;
    app.boxes.hosts_box.set(area);
    app.boxes.host_blocks.borrow_mut().clear();
    if area.height < 3 {
        return;
    }
    let left = vec![Span::styled(
        " boxes ",
        Style::new().add_modifier(Modifier::BOLD),
    )];
    if hosts.is_empty() {
        draw_box(app, frame, area, left, Vec::new(), false);
        let inner = Rect::new(
            area.x + 2,
            area.y + 1,
            area.width.saturating_sub(4),
            area.height.saturating_sub(2),
        );
        let lines = empty_lines(theme, usize::from(inner.width).max(1));
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    }
    let inner = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    let width = usize::from(inner.width).max(1);
    let height = usize::from(inner.height);
    let focused = app.boxes.part == BoxPart::Hosts;
    let selected = app.boxes.host.min(hosts.len() - 1);
    let now = daemon_now(app);
    // One cell before the right border, as the detail keeps.
    let (header, mut rows) = table(app, now, width.saturating_sub(1).max(1));
    if focused {
        let marker = Span::styled(theme.glyph(Glyph::Marker), theme.focus());
        if let Some(row) = rows.get_mut(selected) {
            let mut spans = std::mem::take(&mut row.spans);
            if let Some(first) = spans.first_mut() {
                *first = marker;
            }
            *row = if app.boxes.lane.is_none() {
                highlight(theme, Line::from(spans), width)
            } else {
                Line::from(spans)
            };
        }
    }
    // One cell of margin on each side, as the table's lead column has.
    let detail_width = width.saturating_sub(2).max(1);
    let (mut detail, skipped_rows) = detail_lines(app, &hosts[selected], detail_width, now);
    if focused && let Some(range) = app.boxes.lane.and_then(|lane| skipped_rows.get(lane)) {
        for line in detail.iter_mut().take(range.end).skip(range.start) {
            *line = highlight(theme, std::mem::take(line), detail_width);
        }
    }
    let divider = divider(app, &hosts[selected], detail_width);
    let table_need = 1 + rows.len();
    let detail_need = 1 + detail.len();
    // A blank line between them only when everything fits.
    let (table_room, gap) = if table_need + 1 + detail_need <= height {
        (table_need, 1)
    } else {
        let room = height.saturating_sub(detail_need).max(height.div_ceil(2));
        (table_need.min(room).min(height), 0)
    };
    // Without room for both, the selected row shows without the header.
    let with_header = table_room >= 2;
    let row_room = table_room - usize::from(with_header);
    let first = if rows.len() <= row_room {
        0
    } else {
        (selected + 1)
            .saturating_sub(row_room)
            .min(rows.len() - row_room)
    };
    let mut lines = Vec::new();
    if with_header {
        lines.push(header);
    }
    let mut blocks = app.boxes.host_blocks.borrow_mut();
    for (index, row) in rows.into_iter().enumerate().skip(first).take(row_room) {
        let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        blocks.push((Rect::new(inner.x, y, inner.width, 1), index));
        lines.push(row);
    }
    drop(blocks);
    let detail_room = height.saturating_sub(table_room + gap);
    if detail_room > 0 {
        lines.extend(std::iter::repeat_n(Line::from(""), gap));
        lines.push(indent(divider));
        let room = detail_room - 1;
        // The selected skipped lane stays in view.
        let offset = app
            .boxes
            .lane
            .and_then(|lane| skipped_rows.get(lane))
            .map_or(0, |range| range.end.saturating_sub(room).min(range.start));
        let cut = detail.len() > offset + room;
        let mut shown: Vec<Line> = detail.into_iter().skip(offset).take(room).collect();
        // What does not fit is cut, and says so.
        if cut && let Some(last) = shown.last_mut() {
            *last = Line::styled("…", theme.quiet());
        }
        lines.extend(shown.into_iter().map(indent));
    }
    let connected = hosts.iter().filter(|h| h.connected()).count();
    let more = if hosts.len() > row_room {
        " · j k for more"
    } else {
        ""
    };
    let right = vec![Span::styled(
        format!(" {connected} of {} connected{more} ", hosts.len()),
        theme.quiet(),
    )];
    draw_box(app, frame, area, left, right, focused);
    frame.render_widget(Paragraph::new(lines), inner);
}

/// `line` after one cell of margin.
fn indent(line: Line<'static>) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    spans.extend(line.spans);
    Line::from(spans)
}

/// The daemon's clock now, which the boxes' times count from: what
/// `remote.clients` last said it was, plus the seconds since. `None`
/// before it answered, and then times show as dates.
fn daemon_now(app: &App) -> Option<u64> {
    app.boxes.clients.now_ms()
}

/// `── studio · p2p · devlanes 1.0.0 ───`: the rule over the selected box's
/// detail, with the version in the attention tone when it differs from
/// this machine's.
fn divider(app: &App, host: &BoxHost, width: usize) -> Line<'static> {
    let theme = &app.theme;
    let mut spans = vec![
        Span::styled("── ", theme.rule()),
        Span::styled(clean(&host.host), Style::new().add_modifier(Modifier::BOLD)),
    ];
    if let Some(via) = &host.transport {
        spans.push(Span::styled(format!(" · {}", clean(via)), theme.quiet()));
    }
    if let Some(version) = host.version().map(|v| clean(&v)) {
        let style = if version == app.version {
            theme.quiet()
        } else {
            theme.tone(Tone::Attention)
        };
        spans.push(Span::styled(" · ", theme.quiet()));
        spans.push(Span::styled(format!("devlanes {version}"), style));
    }
    let rest = width.saturating_sub(super::spans_width(&spans) + 1);
    if rest > 0 {
        spans.push(Span::styled(format!(" {}", "─".repeat(rest)), theme.rule()));
    }
    fit(spans, width)
}

// ---- the boxes table --------------------------------------------------------

/// What follows a throwaway box's name.
const THROWAWAY: &str = " (throwaway)";

/// `name` and its `mark` in `width` cells: a name too long is cut before
/// the mark, so a throwaway box still says so. A width too narrow for the
/// mark and a few characters of the name cuts the whole cell.
fn name_cell(name: &str, mark: &str, width: usize) -> String {
    let whole = format!("{name}{mark}");
    let room = width.saturating_sub(text::width(mark));
    if mark.is_empty() || text::width(&whole) <= width || room < 4 {
        return whole;
    }
    format!("{}{mark}", clip(name, room))
}

/// One box's cells, each with its style.
struct BoxRow {
    glyph: (&'static str, Tone),
    /// The name and what follows it, ` (throwaway)` or nothing.
    name: (String, &'static str),
    /// Its `now` cell holds the counts of what it mirrors.
    connected: bool,
    via: String,
    /// The state with its time, `connected for 2h 14m`, and without it.
    state: (String, String, Tone),
    path: String,
    now: (String, Style),
}

/// Which columns of the table show in its width, and how wide each is.
#[derive(Debug, PartialEq, Eq)]
struct Columns {
    name: usize,
    via: Option<usize>,
    /// The state with its time, or the state word alone.
    long_state: bool,
    state: usize,
    path: Option<usize>,
    now: Option<usize>,
}

/// The marker or a blank, the glyph and a space before each row's cells.
const LEAD: usize = 3;
/// Cells between two columns.
const GAP: usize = 2;
/// The `now` column shows when it gets this many cells, or all it needs.
const NOW_LEAST: usize = 20;
/// The path keeps this many cells before `via` drops.
const PATH_LEAST: usize = 14;
/// The narrowest a name gets to leave the path whole.
const NAME_LEAST: usize = 12;
/// The widest a name gets: the 63 characters a box can have would take the
/// row.
const NAME_MOST: usize = 32;

/// The table's columns in `width` cells. With the other columns at their
/// natural widths, `now` shows when the counts of every connected box fit
/// whole in it, and it gets [`NOW_LEAST`] cells at least; a reason or a
/// countdown longer than that is cut with `…`. When it fits only once the
/// state drops its time, the state does. Without it, the path is last. When the whole path does not fit, the state drops its time, then
/// the name gives up the cells the path lacks, down to [`NAME_LEAST`].
/// Only then is the path cut with `…`, to [`PATH_LEAST`] cells at least,
/// then `via` drops, and last the path drops.
fn columns(rows: &[BoxRow], width: usize) -> Columns {
    let most = |cell: &dyn Fn(&BoxRow) -> usize, header: &str| {
        rows.iter()
            .map(cell)
            .max()
            .unwrap_or(0)
            .max(text::width(header))
    };
    let name = most(
        &|row| text::width(&row.name.0) + text::width(row.name.1),
        "box",
    )
    .min(NAME_MOST);
    let via = most(&|row| text::width(&row.via), "via");
    let long = most(&|row| text::width(&row.state.0), "state");
    let short = most(&|row| text::width(&row.state.1), "state");
    let any_path = rows.iter().any(|row| !row.path.is_empty());
    let path = most(&|row| text::width(&row.path), "path");
    let now = most(&|row| text::width(&row.now.0), "now");
    let mut columns = Columns {
        name,
        via: Some(via),
        long_state: true,
        state: long,
        path: any_path.then_some(path),
        now: None,
    };
    let used = |columns: &Columns| {
        LEAD + columns.name
            + columns.via.map_or(0, |via| via + GAP)
            + GAP
            + columns.state
            + columns.path.map_or(0, |path| path + GAP)
    };
    // The detail has the counts too, so a cut count drops the column. The
    // state's time, which the detail has as well, goes first to keep it.
    let counts = rows
        .iter()
        .filter(|row| row.connected)
        .map(|row| text::width(&row.now.0))
        .max()
        .unwrap_or(0);
    for long_state in [true, false] {
        let mut tried = Columns {
            long_state,
            state: if long_state { long } else { short },
            ..columns
        };
        let rest = width.saturating_sub(used(&tried) + GAP);
        if rest >= counts.max(now.min(NOW_LEAST)) {
            tried.now = Some(now.min(rest));
            return tried;
        }
    }
    // The path is last now and takes what is left.
    let before = |columns: &Columns| {
        LEAD + columns.name + columns.via.map_or(0, |via| via + GAP) + GAP + columns.state
    };
    let whole = if any_path { GAP + path } else { 0 };
    // The state's time, which the detail repeats, goes first.
    if before(&columns) + whole > width {
        columns.long_state = false;
        columns.state = short;
    }
    // Then a long name gives up what the path lacks, so the latency at its
    // end stays.
    let lacks = (before(&columns) + whole).saturating_sub(width);
    columns.name = columns
        .name
        .saturating_sub(lacks)
        .max(columns.name.min(NAME_LEAST));
    let least = if any_path {
        GAP + path.min(PATH_LEAST)
    } else {
        0
    };
    if before(&columns) + least > width {
        columns.via = None;
    }
    let room = width.saturating_sub(before(&columns) + GAP);
    columns.path = (any_path && room >= path.min(6)).then_some(path.min(room));
    columns
}

/// The table's header and one row per box in `width` cells.
fn table(app: &App, now: Option<u64>, width: usize) -> (Line<'static>, Vec<Line<'static>>) {
    let theme = &app.theme;
    let rows: Vec<BoxRow> = app
        .boxes
        .hosts
        .iter()
        .map(|host| box_row(app, host, now))
        .collect();
    let columns = columns(&rows, width);
    let cell = |text: &str, width: usize, last: bool| {
        if last {
            clip(text, width)
        } else {
            format!("{:<width$}", clip(text, width))
        }
    };
    let quiet = theme.quiet();
    // Which column is last, so it is not padded.
    let last = if columns.now.is_some() {
        4
    } else if columns.path.is_some() {
        3
    } else {
        2
    };
    let line = |lead: Vec<Span<'static>>, cells: [(String, Style); 5]| {
        let [name, via, state, path, now] = cells;
        let mut spans = lead;
        spans.push(Span::styled(cell(&name.0, columns.name, false), name.1));
        if let Some(width) = columns.via {
            spans.push(Span::raw(" ".repeat(GAP)));
            spans.push(Span::styled(cell(&via.0, width, false), via.1));
        }
        spans.push(Span::raw(" ".repeat(GAP)));
        spans.push(Span::styled(
            cell(&state.0, columns.state, last == 2),
            state.1,
        ));
        if let Some(width) = columns.path {
            spans.push(Span::raw(" ".repeat(GAP)));
            spans.push(Span::styled(cell(&path.0, width, last == 3), path.1));
        }
        if let Some(width) = columns.now {
            spans.push(Span::raw(" ".repeat(GAP)));
            spans.push(Span::styled(cell(&now.0, width, true), now.1));
        }
        fit(spans, width)
    };
    let header = line(
        vec![Span::raw(" ".repeat(LEAD))],
        ["box", "via", "state", "path", "now"].map(|word| (word.to_owned(), quiet)),
    );
    let lines = rows
        .into_iter()
        .map(|row| {
            let (glyph, tone) = row.glyph;
            let state = if columns.long_state {
                row.state.0
            } else {
                row.state.1
            };
            line(
                vec![
                    Span::raw(" "),
                    Span::styled(format!("{glyph} "), theme.tone(tone)),
                ],
                [
                    (
                        name_cell(&row.name.0, row.name.1, columns.name),
                        Style::new().add_modifier(Modifier::BOLD),
                    ),
                    (row.via, quiet),
                    (state, theme.tone(row.state.2)),
                    (row.path, Style::new()),
                    row.now,
                ],
            )
        })
        .collect();
    (header, lines)
}

/// The cells of `host`'s row.
fn box_row(app: &App, host: &BoxHost, now: Option<u64>) -> BoxRow {
    let (glyph, tone) = link_look(&app.theme, host, app.spin);
    let short = state_word(host);
    let long = match (host.state.as_str(), host.connected_since_ms, now) {
        ("connected", Some(since), Some(now)) => {
            format!("connected for {}", connected_for(now.saturating_sub(since)))
        }
        _ => short.clone(),
    };
    // As `devlanes remote ls` marks it.
    let mark = if host.ephemeral { THROWAWAY } else { "" };
    BoxRow {
        glyph: (glyph, tone),
        name: (clean(&host.host), mark),
        connected: host.connected(),
        via: host.transport.as_deref().map(clean).unwrap_or_default(),
        state: (long, short, tone),
        path: path_column(host),
        now: now_cell(app, host, now),
    }
}

/// A box's state in `devlanes remote ls`'s words, without its time.
fn state_word(host: &BoxHost) -> String {
    if host.revoked && matches!(host.state.as_str(), "needs_pairing" | "failed") {
        return "revoked".to_owned();
    }
    match host.state.as_str() {
        "connected" => "connected".to_owned(),
        "connecting" => match host.attempt {
            Some(attempt) if attempt > 1 => format!("connecting (attempt {attempt})"),
            _ => "connecting".to_owned(),
        },
        "needs_auth" => "needs sign-in".to_owned(),
        "needs_pairing" => "needs pairing".to_owned(),
        "disconnected" | "stopped" => "disconnected".to_owned(),
        state => clean(&state.replace('_', " ")),
    }
}

/// The column whose meaning follows the kind: the SSH name when it is not
/// the box's name, then how the connection runs ([`path_words`]).
fn path_column(host: &BoxHost) -> String {
    let mut parts = Vec::new();
    if host.transport.as_deref() == Some("ssh")
        && let Some(address) = host.address.as_deref().filter(|a| *a != host.host)
    {
        parts.push(clean(address));
    }
    if host.connected() {
        parts.extend(path_words(host.path.as_ref(), host.ping_ms));
    }
    parts.join(" · ")
}

/// Whole milliseconds as `3 ms`, and below one as `<1 ms`.
fn millis(ms: u64) -> String {
    if ms == 0 {
        "<1 ms".into()
    } else {
        format!("{ms} ms")
    }
}

/// A direct path's scope as a table cell: `local network`, `internet`.
fn scope_cell(scope: &str) -> Option<&'static str> {
    Some(match scope {
        "same_machine" => "this machine",
        "local_network" => "local network",
        "cgnat" => "VPN or carrier NAT",
        "public" => "internet",
        _ => return None,
    })
}

/// A direct path's scope in a sentence: `on your local network`.
fn scope_words(scope: &str) -> Option<&'static str> {
    Some(match scope {
        "same_machine" => "on this machine",
        "local_network" => "on your local network",
        "cgnat" => "through a VPN or carrier NAT",
        "public" => "over the public internet",
        _ => return None,
    })
}

/// How a connection runs, in `devlanes remote ls`'s words:
/// `direct · local network · 3 ms`, `relay · finding a direct path`, or
/// `ping 12 ms` without a path. Before its first round trip a direct path
/// has no RTT, and the session's ping stands in.
fn path_words(path: Option<&crate::boxes::ConnPath>, ping: Option<u64>) -> Option<String> {
    match path.map(|path| path.kind.as_str()) {
        Some("direct") => {
            let path = path?;
            let mut parts = vec!["direct".to_owned()];
            parts.extend(
                path.scope
                    .as_deref()
                    .and_then(scope_cell)
                    .map(str::to_owned),
            );
            parts.extend(path.rtt_ms.or(ping).map(millis));
            Some(parts.join(" · "))
        }
        Some("relay") => Some("relay · finding a direct path".to_owned()),
        _ => ping.map(|ping| format!("ping {}", millis(ping))),
    }
}

/// A direct path in a sentence, `direct to 192.168.0.12:41641 on your local
/// network`, or a relay path, `through relay1.example.invalid until devlanes
/// finds a direct path`.
fn path_sentence(path: Option<&crate::boxes::ConnPath>) -> Option<String> {
    let path = path?;
    match path.kind.as_str() {
        "direct" => {
            let mut text = "direct".to_owned();
            if let Some(address) = &path.address {
                text.push_str(&format!(" to {}", clean(address)));
            }
            if let Some(words) = path.scope.as_deref().and_then(scope_words) {
                text.push(' ');
                text.push_str(words);
            }
            Some(text)
        }
        "relay" => Some(match &path.relay {
            Some(relay) => format!(
                "through the relay {} until devlanes finds a direct path",
                clean(relay)
            ),
            None => "through a relay until devlanes finds a direct path".to_owned(),
        }),
        _ => None,
    }
}

/// Why `port` is not mirrored here, in `devlanes remote ls BOX`'s words:
/// `used here by node (pid 9131)`, `cannot listen here: access denied`.
/// `None` for a port that is mirrored or waits for its listener.
fn port_problem(port: &crate::boxes::MirrorPort) -> Option<String> {
    let holder = port.conflicts.iter().find_map(|c| c.holder.as_deref());
    let local = port.conflicts.iter().find_map(|c| c.local.as_deref());
    Some(match port.state.as_deref()? {
        "in_use" => match holder {
            Some(holder) => format!("used here by {}", clean(holder)),
            None => "used here".to_owned(),
        },
        "local_lane" => match local {
            Some(local) => format!("used here by {}", clean(local.trim_start_matches("local "))),
            None => "used here by a lane".to_owned(),
        },
        "failed" => match port.conflicts.first() {
            Some(conflict) => {
                let error = conflict
                    .message
                    .split_once(" failed: ")
                    .map_or(conflict.message.as_str(), |(_, error)| error);
                format!("cannot listen here: {}", clean(error))
            }
            None => "cannot listen here".to_owned(),
        },
        _ => return None,
    })
}

/// The box's ports this machine does not mirror, in port order: `24101
/// web-app` and why.
fn port_problems(host: &BoxHost) -> Vec<(String, String)> {
    let mut ports: Vec<&crate::boxes::MirrorPort> = host.ports.iter().collect();
    ports.sort_by_key(|port| port.port);
    ports
        .into_iter()
        .filter_map(|port| {
            let words = port_problem(port)?;
            Some((format!("{} {}", port.port, clean(&port.unit)), words))
        })
        .collect()
}

/// Whether the link is down while the box's ports stay bound here and its
/// hostnames routed.
fn away(host: &BoxHost) -> bool {
    matches!(
        host.state.as_str(),
        "connecting" | "reconnecting" | "needs_auth" | "needs_pairing"
    )
}

/// What a box gives this machine, as `devlanes remote ls` counts it:
/// `1 lane · 71 of 73 ports · 56 hostnames`, or `73 ports kept` while the
/// link is away. `None` when it gives nothing.
fn counts(host: &BoxHost) -> Option<String> {
    let lanes: std::collections::BTreeSet<&str> = host
        .ports
        .iter()
        .map(|port| port.lane.as_str())
        .chain(host.routes.iter().map(|route| route.lane.as_str()))
        .filter(|lane| !lane.is_empty())
        .collect();
    let hostnames: std::collections::BTreeSet<&str> = host
        .routes
        .iter()
        .map(|route| route.host.as_str())
        .collect();
    let bound = host
        .ports
        .iter()
        .filter(|port| port.state.as_deref() == Some("bound"))
        .count();
    let word = |count: usize| if count == 1 { "port" } else { "ports" };
    let mut parts = Vec::new();
    match lanes.len() {
        0 => {}
        1 => parts.push("1 lane".to_owned()),
        n => parts.push(format!("{n} lanes")),
    }
    match (host.ports.len(), away(host)) {
        (0, _) => {}
        (_, true) if bound > 0 => parts.push(format!("{bound} {} kept", word(bound))),
        (_, true) => {}
        (ports, false) => parts.push(format!("{bound} of {ports} {}", word(ports))),
    }
    match hostnames.len() {
        0 => {}
        1 => parts.push("1 hostname".to_owned()),
        n => parts.push(format!("{n} hostnames")),
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The `now` cell: what a connected box gives, the next try of one that
/// reconnects, why one is down, or when one was last connected.
fn now_cell(app: &App, host: &BoxHost, now: Option<u64>) -> (String, Style) {
    let theme = &app.theme;
    let quiet = theme.quiet();
    let error = host.error.as_deref().map(|error| {
        // The first sentence; the detail has the rest. The daemon marks
        // commands with backticks, which this page has no style for.
        let error = error.replace('`', "");
        let first = error
            .split_once(". ")
            .map_or(error.as_str(), |(first, _)| first);
        clean(first.trim_end_matches('.'))
    });
    match host.state.as_str() {
        "connected" => (counts(host).unwrap_or_else(|| "–".to_owned()), Style::new()),
        "reconnecting" => (next_try(app, host), theme.tone(Tone::Attention)),
        "connecting" => (counts(host).unwrap_or_default(), quiet),
        "needs_auth" | "needs_pairing" => (
            error.unwrap_or_else(|| counts(host).unwrap_or_default()),
            theme.tone(Tone::Attention),
        ),
        "failed" => (error.unwrap_or_default(), theme.tone(Tone::Failure)),
        _ => {
            let last = match (host.last_connected_ms, now) {
                (Some(ms), Some(now)) => format!("last connected {}", ago(now.saturating_sub(ms))),
                (Some(ms), None) => format!("last connected {}", when(app, ms)),
                (None, _) => String::new(),
            };
            (last, quiet)
        }
    }
}

/// `next try in 1m 40s`, or `trying again now` once the wait is over: the
/// wait of a box that reconnects, counted down since `host.list` answered.
fn next_try(app: &App, host: &BoxHost) -> String {
    let left = host
        .retry_in_ms
        .map(|ms| ms.saturating_sub(app.boxes.age * 1000));
    match left {
        Some(ms) if ms > 0 => format!("next try in {}", crate::connect::countdown(ms)),
        _ => "trying again now".into(),
    }
}

/// `line` in the selection's colors across `width` cells.
fn highlight(theme: &Theme, line: Line<'static>, width: usize) -> Line<'static> {
    let mut spans: Vec<Span> = line
        .spans
        .into_iter()
        .map(|s| Span::styled(s.content, theme.selected(s.style)))
        .collect();
    let pad = width.saturating_sub(super::spans_width(&spans));
    spans.push(Span::styled(" ".repeat(pad), theme.selection()));
    Line::from(spans)
}

/// No box yet: the key that connects one and what a box is.
fn empty_lines(theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::styled("no boxes yet", Style::new().add_modifier(Modifier::BOLD)),
        Line::from(""),
    ];
    lines.extend(sentence(
        "connect to a box with a pairing code, its SSH name or a command",
        width,
        vec![
            Span::raw("  "),
            Span::styled("n", theme.key()),
            Span::raw("   "),
        ],
        theme.quiet(),
    ));
    lines.push(Line::from(""));
    lines.extend(sentence(
        "A box is another machine that runs devlanes. Its projects show up in the top bar. Their ports and hostnames work on this machine.",
        width,
        Vec::new(),
        theme.quiet(),
    ));
    lines
}

// ---- this machine as a box --------------------------------------------------

/// The lines of the clients box: notes on top, then one row per client, or
/// what to do while there is none.
struct ClientLines {
    note: Vec<Line<'static>>,
    /// The column names over the rows, while there are rows.
    header: Option<Line<'static>>,
    rows: Vec<Line<'static>>,
    /// Shown instead of rows while no client is listed.
    empty: Vec<Line<'static>>,
    /// The counts for the box title.
    counts: Vec<Span<'static>>,
}

/// `text` wrapped in `width` cells under a one-cell margin, in `style`.
fn note(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    text::wrap(text, width.saturating_sub(1).max(1))
        .into_iter()
        .map(|part| fit(vec![Span::raw(" "), Span::styled(part, style)], width))
        .collect()
}

/// The clients box's content in `width` cells.
fn clients_content(app: &App, width: usize) -> ClientLines {
    let theme = &app.theme;
    let list = app.boxes.clients.list.as_ref();
    let off = list.and_then(|list| list.allow_connections) == Some(false);
    let mut lines = ClientLines {
        note: Vec::new(),
        header: None,
        rows: Vec::new(),
        empty: Vec::new(),
        counts: Vec::new(),
    };
    let attention = theme.tone(Tone::Attention);
    if off {
        let text = if list.is_some_and(|list| list.remote_invalid) {
            "Connections to this machine are off because config.yaml has invalid remote settings. Run devlanes doctor to see them."
        } else {
            "Connections to this machine are off. Press o to turn them on."
        };
        lines.note.extend(note(text, width, attention));
    } else if list.and_then(|list| list.require_pairing) == Some(false) {
        lines.note.extend(note(
            "remote.require_pairing is false, so clients connect without a code.",
            width,
            attention,
        ));
    }
    match list {
        Some(list) if !list.items.is_empty() => {
            let (header, rows, counts) = clients_rows(app, list, width);
            lines.header = Some(header);
            lines.rows = rows;
            lines.counts = counts;
        }
        _ if off => {}
        _ => lines.empty.extend(note(
            "No other machine connects here yet. Press p for a pairing code.",
            width,
            theme.quiet(),
        )),
    }
    lines
}

/// The clients box: its notes, then the client rows from the one that keeps
/// the selection in view, and where they are for the mouse. Without a box,
/// the selected client's detail follows when it has room.
fn render_clients(app: &App, frame: &mut Frame, area: Rect, content: ClientLines) {
    let theme = &app.theme;
    app.boxes.clients_box.set(area);
    app.boxes.clients_rows.set((Rect::default(), 0));
    if area.height < 3 {
        return;
    }
    let focused = app.boxes.part == BoxPart::Clients;
    let inner = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    let notes = u16::try_from(content.note.len())
        .unwrap_or(u16::MAX)
        .min(inner.height);
    let mut rows = Rect::new(inner.x, inner.y + notes, inner.width, inner.height - notes);
    // The header goes first when there is no room for it and a row.
    let header = content.header.filter(|_| rows.height >= 2);
    let header_at = Rect::new(rows.x, rows.y, rows.width, 1);
    if header.is_some() {
        rows = Rect::new(rows.x, rows.y + 1, rows.width, rows.height - 1);
    }
    let room = usize::from(rows.height);
    let count = content.rows.len();
    let selected = app.boxes.clients.selected.min(count.saturating_sub(1));
    // Without a box, the selected client's detail goes under the rows when
    // every row shows with a blank line, the rule and a line of it.
    let detail_at = Rect::new(
        rows.x,
        rows.y + u16::try_from(count).unwrap_or(u16::MAX).min(rows.height),
        rows.width,
        rows.height
            .saturating_sub(u16::try_from(count).unwrap_or(u16::MAX)),
    );
    let detail = app
        .boxes
        .clients
        .current()
        .filter(|_| app.boxes.hosts.is_empty() && count > 0 && room > count + 2)
        .map(|client| {
            let width = usize::from(rows.width).saturating_sub(2).max(1);
            (
                client_divider(app, client, width),
                client_detail(app, client, width),
            )
        });
    if detail.is_some() {
        rows.height = detail_at.y - rows.y;
    }
    // The fewest rows scrolled off the top that still show the selection.
    let first = if count <= room {
        0
    } else {
        (selected + 1).saturating_sub(room).min(count - room)
    };
    let mut right = Vec::new();
    if !content.counts.is_empty() {
        right.push(Span::raw(" "));
        right.extend(content.counts);
        // Clients past the box's end would go unnoticed without it.
        if count > room && room > 0 {
            right.push(Span::styled(
                format!(" · rows {}-{}/{count}", first + 1, first + room),
                theme.quiet(),
            ));
        }
        right.push(Span::raw(" "));
    }
    let left = vec![Span::styled(
        " this machine ",
        Style::new().add_modifier(Modifier::BOLD),
    )];
    draw_box(app, frame, area, left, right, focused);
    frame.render_widget(
        Paragraph::new(content.note),
        Rect::new(inner.x, inner.y, inner.width, notes),
    );
    if let Some(header) = header {
        frame.render_widget(Paragraph::new(header), header_at);
    }
    let shown: Vec<Line> = if count == 0 {
        content.empty
    } else {
        content
            .rows
            .into_iter()
            .enumerate()
            .skip(first)
            .take(room)
            .map(|(index, line)| {
                if focused && index == selected {
                    let mut spans = line.spans;
                    if let Some(first) = spans.first_mut() {
                        *first = Span::styled(theme.glyph(Glyph::Marker), theme.focus());
                    }
                    highlight(theme, Line::from(spans), usize::from(rows.width))
                } else {
                    line
                }
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(shown), rows);
    if count > 0 {
        app.boxes.clients_rows.set((rows, first));
    }
    if let Some((divider, detail)) = detail {
        // A blank line and the rule take two lines.
        let room = usize::from(detail_at.height) - 2;
        let cut = detail.len() > room;
        let mut shown: Vec<Line> = detail.into_iter().take(room).collect();
        // What does not fit is cut, and says so.
        if cut && let Some(last) = shown.last_mut() {
            *last = Line::styled("…", theme.quiet());
        }
        let mut lines = vec![Line::from(""), indent(divider)];
        lines.extend(shown.into_iter().map(indent));
        frame.render_widget(Paragraph::new(lines), detail_at);
    }
}

/// `● laptop  dl_cid_3f2a9c1e  p2p  192.168.0.20  connected for 2h 14m
/// direct · local network · 3 ms  2 pairings  mirrors 5 of 6 ports`: one
/// aligned row per client in `width` cells under a header row, and the
/// counts for the title.
fn clients_rows(
    app: &App,
    list: &crate::clients::Clients,
    width: usize,
) -> (Line<'static>, Vec<Line<'static>>, Vec<Span<'static>>) {
    let theme = &app.theme;
    let quiet = theme.quiet();
    let mut counts = Vec::new();
    let (connected, paired) = (list.connected(), list.paired());
    if connected > 0 {
        counts.push(Span::styled(
            format!("{connected} connected"),
            theme.tone(Tone::Ok),
        ));
    }
    if paired > 0 {
        if !counts.is_empty() {
            counts.push(Span::styled(" · ", quiet));
        }
        counts.push(Span::styled(format!("{paired} paired"), quiet));
    }
    let now = app.boxes.clients.now_ms();
    // Each client's cells: [name, id, via, address, seen, path, version,
    // pairing, mirror].
    let cells: Vec<[(String, Style); 9]> = list
        .items
        .iter()
        .map(|client| client_cells(app, client, now))
        .collect();
    const HEADERS: [&str; 9] = [
        "machine", "id", "via", "address", "state", "path", "version", "pairing", "mirror",
    ];
    // A column nobody has a value for is left out, header and all.
    let filled: Vec<bool> = (0..9)
        .map(|column| cells.iter().any(|row| !row[column].0.is_empty()))
        .collect();
    let widths: Vec<usize> = (0..9)
        .map(|column| {
            cells
                .iter()
                .map(|row| text::width(&row[column].0))
                .max()
                .unwrap_or(0)
                .max(text::width(HEADERS[column]))
        })
        .collect();
    // A blank column and the glyph take three cells, two spaces follow
    // every cell but the last, and one cell stays before the border:
    // 3 + the cells + 2 per cell - 2 + 1.
    let total = |keep: &[usize]| 2 + keep.iter().map(|c| widths[*c] + 2).sum::<usize>();
    let mut keep: Vec<usize> = (0..9).filter(|c| filled[*c]).collect();
    // A narrow box drops the address, whose kind the path names, then
    // the mirror, version, pairing, id and how it connects. The path stays.
    for drop in [3, 8, 6, 7, 1, 2] {
        if total(&keep) <= width {
            break;
        }
        keep.retain(|c| *c != drop);
    }
    let width = width.saturating_sub(1).max(1);
    let line = |mut spans: Vec<Span<'static>>, row: &[(String, Style)]| {
        for (place, column) in keep.iter().enumerate() {
            let (cell, style) = &row[*column];
            // The last cell needs no padding.
            let shown = if place + 1 == keep.len() {
                cell.clone()
            } else {
                format!("{cell:<pad$}  ", pad = widths[*column])
            };
            spans.push(Span::styled(shown, *style));
        }
        fit(spans, width)
    };
    let header = line(
        vec![Span::raw("   ")],
        &HEADERS.map(|word| (word.to_owned(), quiet)),
    );
    let rows = list
        .items
        .iter()
        .zip(&cells)
        .map(|(client, row)| {
            let (glyph, tone) = if client.connected() {
                (theme.glyph(Glyph::Ready), Tone::Ok)
            } else {
                (theme.glyph(Glyph::Stopped), Tone::Quiet)
            };
            line(
                vec![
                    Span::raw(" "),
                    Span::styled(format!("{glyph} "), theme.tone(tone)),
                ],
                row,
            )
        })
        .collect();
    (header, rows, counts)
}

/// One client's cells, each with its style: name, short id, how it
/// connects, address, when it connected or was last seen, how its
/// connection runs, its devlanes version (in the attention tone when it
/// differs from this machine's), its pairing and what it mirrors.
fn client_cells(app: &App, client: &Client, now: Option<u64>) -> [(String, Style); 9] {
    let theme = &app.theme;
    let quiet = theme.quiet();
    let name = clip(&clean(&client.name), 24);
    let name = if name.is_empty() {
        "unnamed".to_owned()
    } else {
        name
    };
    let address = client.address().map(clean).unwrap_or_default();
    let since = |ms: u64| now.map(|now| now.saturating_sub(ms));
    let seen = match client.connected_since() {
        Some(ms) => match since(ms) {
            Some(elapsed) => format!("connected for {}", connected_for(elapsed)),
            None => "connected".to_owned(),
        },
        None if client.connected() => "connected".to_owned(),
        None => match client.last_seen_ms.and_then(since) {
            Some(elapsed) => format!("last seen {}", ago(elapsed)),
            None => "not seen yet".to_owned(),
        },
    };
    let seen = match client.connections.len() {
        0 | 1 => seen,
        n => format!("{seen} ({n} connections)"),
    };
    let (pairing, pairing_style) = match (client.paired, client.pairings) {
        (false, _) => ("not paired".to_owned(), theme.tone(Tone::Attention)),
        (true, 0 | 1) => ("paired".to_owned(), quiet),
        (true, pairings) => (format!("{pairings} pairings"), quiet),
    };
    let mirror = mirror_words(client).unwrap_or_default();
    let seen_style = if client.connected() {
        Style::new()
    } else {
        quiet
    };
    // Under the `version` header, the release alone.
    let (version, version_style) = match client.version().map(clean) {
        Some(version) if version != app.version => (version, theme.tone(Tone::Attention)),
        Some(version) => (version, quiet),
        None => (String::new(), quiet),
    };
    // `remote.clients` has no ping per connection, so only a path gives one.
    let path = if client.connected() {
        path_words(client.path(), None).unwrap_or_default()
    } else {
        String::new()
    };
    [
        (name, Style::new().add_modifier(Modifier::BOLD)),
        (short_id(&client.id), quiet),
        (client.via().unwrap_or_default().to_owned(), quiet),
        (address, quiet),
        (seen, seen_style),
        (path, Style::new()),
        (version, version_style),
        (pairing, pairing_style),
        (mirror, quiet),
    ]
}

/// `5 of 6 ports · 1 lane skipped`: what `client` last reported mirroring.
fn mirror_words(client: &Client) -> Option<String> {
    let mirror = client.mirror()?;
    let ports = if mirror.ports == 1 { "port" } else { "ports" };
    let mut text = format!("{} of {} {ports}", mirror.bound, mirror.ports);
    match mirror.skipped_lanes {
        0 => {}
        1 => text.push_str(" · 1 lane skipped"),
        n => text.push_str(&format!(" · {n} lanes skipped")),
    }
    Some(text)
}

/// How `connection` of `client` reaches this machine, in a sentence:
/// `peer to peer`, `over SSH from 203.0.113.24` or `through a command`.
fn via_words(client: &Client, connection: &crate::clients::Connection) -> String {
    match (client.via_of(connection), &connection.address) {
        ("p2p", _) => "peer to peer".to_owned(),
        ("ssh", Some(address)) => format!("over SSH from {}", clean(address)),
        ("ssh", None) => "over SSH".to_owned(),
        _ => "through a command".to_owned(),
    }
}

/// `── laptop · p2p · devlanes 1.0.0 ───`: the rule over the selected
/// client's detail, as [`divider`] draws a box's.
fn client_divider(app: &App, client: &Client, width: usize) -> Line<'static> {
    let theme = &app.theme;
    let name = clean(&client.name);
    let name = if name.is_empty() {
        "unnamed".to_owned()
    } else {
        name
    };
    let mut spans = vec![
        Span::styled("── ", theme.rule()),
        Span::styled(name, Style::new().add_modifier(Modifier::BOLD)),
    ];
    if let Some(via) = client.via().or(client.transport.as_deref()) {
        spans.push(Span::styled(format!(" · {}", clean(via)), theme.quiet()));
    }
    if let Some(version) = client.version().map(clean) {
        let style = if version == app.version {
            theme.quiet()
        } else {
            theme.tone(Tone::Attention)
        };
        spans.push(Span::styled(" · ", theme.quiet()));
        spans.push(Span::styled(format!("devlanes {version}"), style));
    }
    let rest = width.saturating_sub(super::spans_width(&spans) + 1);
    if rest > 0 {
        spans.push(Span::styled(format!(" {}", "─".repeat(rest)), theme.rule()));
    }
    fit(spans, width)
}

/// The selected client's detail in `width` cells, as [`detail_lines`]
/// gives a box's: its state, how it connects, its path, what it mirrors,
/// its pairing and its whole id.
fn client_detail(app: &App, client: &Client, width: usize) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let plain = Style::new();
    let quiet = theme.quiet();
    let fact = |label: &str, value: &str, style: Style| field(theme, label, value, width, style);
    let now = app.boxes.clients.now_ms();
    let elapsed = |ms: u64| now.map(|now| now.saturating_sub(ms));
    let mut lines = Vec::new();
    let state = match (client.connected_since(), client.last_seen_ms) {
        (Some(ms), _) => match elapsed(ms) {
            Some(elapsed) => format!(
                "connected for {} (since {})",
                connected_for(elapsed),
                when(app, ms)
            ),
            None => format!("connected since {}", when(app, ms)),
        },
        (None, _) if client.connected() => "connected".to_owned(),
        (None, Some(ms)) => match elapsed(ms) {
            Some(elapsed) => format!("last seen {}", ago(elapsed)),
            None => format!("last seen {}", when(app, ms)),
        },
        (None, None) => "not seen yet".to_owned(),
    };
    let tone = if client.connected() {
        Tone::Ok
    } else {
        Tone::Quiet
    };
    lines.extend(fact("state", &state, theme.tone(tone)));
    // One line per connection, so a client connected twice shows both.
    for (index, connection) in client.connections.iter().enumerate() {
        let label = if index == 0 { "via" } else { "" };
        let mut text = via_words(client, connection);
        if client.connections.len() > 1
            && let Some(elapsed) = connection.since_ms.and_then(elapsed)
        {
            text.push_str(&format!(" · for {}", connected_for(elapsed)));
        }
        lines.extend(fact(label, &text, plain));
    }
    if !client.connected() && client.paired {
        let how = if client.transport.as_deref() == Some("p2p") {
            "paired peer to peer"
        } else {
            "paired with a short pairing code"
        };
        lines.extend(fact("via", how, quiet));
    }
    if client.connected()
        && let Some(path) = path_sentence(client.path())
    {
        lines.extend(fact("path", &path, plain));
    }
    if let Some(mirror) = mirror_words(client) {
        lines.extend(fact("mirror", &mirror, plain));
    }
    if client.paired {
        let mut pairing = match client.paired_at_ms {
            Some(ms) => format!("paired {}", when(app, ms)),
            None => "paired".to_owned(),
        };
        if client.pairings > 1 {
            pairing.push_str(&format!(" · {} pairings", client.pairings));
        }
        lines.extend(fact("pairing", &pairing, plain));
    } else {
        lines.extend(fact("pairing", "not paired", theme.tone(Tone::Attention)));
    }
    if !client.id.is_empty() {
        lines.extend(fact("id", &client.id, quiet));
    }
    lines
}

/// `40s`, `5m`, `1h`, `2h 14m`, `3d` or `3d 2h` for `elapsed` milliseconds:
/// whole minutes under an hour, as `devlanes daemon clients` counts them.
fn connected_for(elapsed: u64) -> String {
    let seconds = elapsed / 1000;
    let (days, hours, minutes) = (seconds / 86_400, seconds / 3600 % 24, seconds / 60 % 60);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{seconds}s"),
        (0, 0, m) => format!("{m}m"),
        (0, h, 0) => format!("{h}h"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, 0, _) => format!("{d}d"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

/// `just now`, `5m ago`, `3h ago` or `2d ago` for `elapsed` milliseconds,
/// as `devlanes daemon clients` words it.
fn ago(elapsed: u64) -> String {
    match elapsed / 1000 {
        0..60 => "just now".into(),
        seconds @ 60..3600 => format!("{}m ago", seconds / 60),
        seconds @ 3600..86_400 => format!("{}h ago", seconds / 3600),
        seconds => format!("{}d ago", seconds / 86_400),
    }
}

/// A box's glyph and tone by link state.
fn link_look(theme: &Theme, host: &BoxHost, spin: u64) -> (&'static str, Tone) {
    match host.state.as_str() {
        "connected" => (theme.glyph(Glyph::Ready), Tone::Ok),
        "connecting" | "reconnecting" => (theme.spinner(spin), Tone::Busy),
        "needs_auth" | "needs_pairing" => (theme.glyph(Glyph::Attention), Tone::Attention),
        "failed" => (theme.glyph(Glyph::Failed), Tone::Failure),
        _ => (theme.glyph(Glyph::Stopped), Tone::Quiet),
    }
}

/// `2026-10-26 10:02` in the TUI's time zone.
fn when(app: &App, ms: u64) -> String {
    let Ok(stamp) = jiff::Timestamp::from_millisecond(i64::try_from(ms).unwrap_or(i64::MAX)) else {
        return String::new();
    };
    stamp
        .to_zoned_datetime(app.time_zone.clone())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

/// The selected box's detail in `width` cells: its state with its time, how
/// its connection runs and its latency, what it mirrors, its lanes this
/// machine skips, its syncs, then what needs doing. Also the lines each
/// skipped lane takes, which the selection can be on.
fn detail_lines(
    app: &App,
    host: &BoxHost,
    width: usize,
    now: Option<u64>,
) -> (Vec<Line<'static>>, Vec<std::ops::Range<usize>>) {
    let theme = &app.theme;
    let plain = Style::new();
    let name = clean(&host.host);
    let mut lines = Vec::new();
    let fact = |label: &str, value: &str, style: Style| field(theme, label, value, width, style);
    let elapsed = |ms: u64| now.map(|now| now.saturating_sub(ms));
    // The table's word for the state, with the time the daemon gives.
    let word = state_word(host);
    let state = match (
        host.state.as_str(),
        host.connected_since_ms,
        host.last_connected_ms,
    ) {
        ("connected", Some(ms), _) => match elapsed(ms) {
            Some(elapsed) => format!(
                "{word} for {} (since {})",
                connected_for(elapsed),
                when(app, ms)
            ),
            None => format!("{word} since {}", when(app, ms)),
        },
        ("reconnecting", _, _) => format!("{word} ({})", next_try(app, host)),
        ("disconnected" | "stopped", _, Some(ms)) => match elapsed(ms) {
            Some(elapsed) => format!("{word} (last connected {})", ago(elapsed)),
            None => format!("{word} (last connected {})", when(app, ms)),
        },
        _ => word,
    };
    let (_, tone) = link_look(theme, host, app.spin);
    lines.extend(fact("state", &state, theme.tone(tone)));
    // Why it is down and what to do come first, so a short terminal shows
    // them.
    if let Some(error) = &host.error {
        let tone = if host.state == "failed" {
            Tone::Failure
        } else {
            Tone::Attention
        };
        // The daemon marks commands with backticks; this page has no code
        // style for them.
        lines.extend(fact("error", &error.replace('`', ""), theme.tone(tone)));
    }
    // What to do beyond the key row's keys, which the daemon's `fix` gives
    // as commands.
    let fix = match host.state.as_str() {
        "needs_pairing" if host.is_p2p() => Some(format!(
            "press p in the Boxes view on {name}, then press enter here and paste the pairing code"
        )),
        "needs_pairing" => Some(format!(
            "run devlanes daemon pair --short on {name}, then press enter here"
        )),
        // A new link would dial a box that stopped listening for this machine.
        "failed" if host.is_p2p() && host.revoked => Some(
            "n pairs with a new pairing code; enter cannot connect while the box refuses this \
             machine"
                .to_owned(),
        ),
        // Back after an absence: the link's own error says since when.
        "failed" if host.is_p2p() => {
            Some("enter connects again, or n pairs with a new pairing code".to_owned())
        }
        _ => None,
    };
    if let Some(fix) = fix {
        lines.extend(fact("fix", &fix, theme.key()));
    }
    // Plain: it warns that a key deletes folders.
    if host.ephemeral {
        lines.extend(fact(
            "throwaway",
            "d forgets it and deletes the folders synced from it",
            plain,
        ));
    }
    if host.transport.as_deref() == Some("ssh")
        && let Some(address) = host.address.as_deref().filter(|a| *a != host.host)
    {
        lines.extend(fact("ssh", address, plain));
    }
    if host.connected() {
        if let Some(path) = path_sentence(host.path.as_ref()) {
            lines.extend(fact("path", &path, plain));
        }
        let latency = host
            .path
            .as_ref()
            .filter(|path| path.kind == "direct")
            .and_then(|path| path.rtt_ms)
            .or(host.ping_ms);
        if let Some(ms) = latency {
            lines.extend(fact("latency", &millis(ms), plain));
        }
    }
    if let Some(counts) = counts(host) {
        lines.extend(fact("mirror", &counts, plain));
    }
    // Lanes `m` or `devlanes remote use` picked this box for.
    if !host.chosen_lanes.is_empty() {
        let chosen: Vec<String> = host.chosen_lanes.iter().map(|lane| clean(lane)).collect();
        lines.extend(fact("chosen", &chosen.join(", "), plain));
    }
    let mut skipped_rows = Vec::new();
    for (index, skipped) in host.skipped_lanes.iter().enumerate() {
        let start = lines.len();
        let label = if index == 0 { "skipped" } else { "" };
        let (text, commands) = skipped_words(skipped).unwrap_or_else(|| {
            let reason = skip_reason(app, skipped);
            (format!("{}: {reason}", clean(&skipped.lane)), Vec::new())
        });
        lines.extend(fact(label, &text, theme.tone(Tone::Attention)));
        // One line each, so a command copies whole.
        for command in &commands {
            lines.extend(fact("", &format!("  {command}"), plain));
        }
        skipped_rows.push(start..lines.len());
    }
    for (index, refused) in host.skipped_hosts.iter().enumerate() {
        let label = if index == 0 && host.skipped_lanes.is_empty() {
            "skipped"
        } else {
            ""
        };
        let under = suffixes(host).map_or_else(
            || "outside the names this machine routes".to_owned(),
            |names| format!("not under {names}"),
        );
        let text = format!(
            "{} ({}:{}): {under}",
            clean(&refused.host),
            clean(&refused.lane),
            clean(&refused.unit)
        );
        lines.extend(fact(label, &text, theme.tone(Tone::Attention)));
    }
    for (index, sync) in host.syncs.iter().enumerate() {
        let label = if index == 0 { "syncs" } else { "" };
        let (state, tone) = sync_state(&sync.state);
        let text = format!("{}:{}  {state}", clean(&sync.lane), clean(&sync.unit));
        lines.extend(fact(label, &text, theme.tone(tone)));
    }
    // `.localhost` is what every machine routes; only a configured TLD is news.
    if host.suffixes.iter().any(|s| s != "localhost")
        && let Some(names) = suffixes(host)
    {
        lines.extend(fact(
            "names",
            &format!("hostnames under {names} are routed here"),
            plain,
        ));
    }
    // A port that cannot be served comes with a `proxy_port_in_use` warning below.
    if let Some(text) = proxy_line(host).filter(|_| host.proxy.as_ref().is_some_and(|p| p.open)) {
        lines.extend(fact("proxy", &text, plain));
    }
    let problems = port_problems(host);
    for (index, (port, words)) in problems.iter().enumerate() {
        let label = if index == 0 { "ports" } else { "" };
        lines.extend(fact(
            label,
            &format!("{port}  {words}"),
            theme.tone(Tone::Attention),
        ));
    }
    // The box's own ports, which help with a port problem only.
    if !problems.is_empty() {
        let mut about = Vec::new();
        let info = host.info.as_ref();
        if let Some(port) = info.and_then(|i| i.https_port) {
            about.push(format!("proxy on {port}"));
        }
        if let Some(range) = info.and_then(|i| i.ports_range.as_deref()) {
            about.push(format!("ports.range {}", clean(range)));
        }
        if !about.is_empty() {
            lines.extend(fact("box", &about.join(" · "), plain));
        }
    }
    // The ports above say what the daemon's warning for each says.
    let counted: Vec<&str> = host
        .ports
        .iter()
        .filter(|port| port_problem(port).is_some())
        .flat_map(|port| port.conflicts.iter().map(|c| c.message.as_str()))
        .collect();
    // The daemon's warnings mark commands with backticks; this page has no
    // code style for them.
    // A port range overlap names this box first, which its block already does.
    let warnings = host
        .warnings
        .iter()
        .filter(|w| !counted.contains(&w.as_str()))
        .map(|w| host.range_overlap(w).unwrap_or(w).replace('`', ""));
    for warning in warnings {
        let first = vec![Span::styled(
            format!("{} ", theme.glyph(Glyph::Attention)),
            theme.tone(Tone::Attention),
        )];
        lines.extend(sentence(
            &warning,
            width,
            first,
            theme.tone(Tone::Attention),
        ));
    }
    (lines, skipped_rows)
}
