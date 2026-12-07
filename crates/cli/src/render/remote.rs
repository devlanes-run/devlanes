//! `remote ls`, `remote connect` and `remote sync`: one row per box or synced
//! folder, and under the table only what needs attention, counted rather than
//! listed. `remote ls BOX` shows one box's ports, URLs and syncs.

use std::collections::{BTreeMap, BTreeSet};

use devlanes_proto::Event;
use serde_json::Value;

use super::{Ctx, age, clean, display_value, list, other::ago, table, text};

/// `remote ls`: a table of boxes, or the detail of one box when `data` is a
/// single item, as `devlanes remote ls BOX` passes it.
pub(super) fn host_list(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    if data.get("items").is_none() && data.get("host").is_some() {
        return detail(data, cx);
    }
    let items = list(data, "items");
    let mut lines = Vec::new();
    if items.is_empty() {
        lines.push("no boxes".into());
        lines.push("to connect one, run: devlanes remote connect <box>".into());
    } else if cx.agent() {
        lines.extend(items.iter().map(agent_row));
    } else {
        lines.extend(box_table(items, cx));
    }
    for item in items {
        lines.extend(attention(item, true, cx));
    }
    for yielded in list(data, "yielded_local_lanes") {
        let lane = text(yielded, "lane");
        lines.push(cx.warning(&format!(
            "{}'s lane {lane} is in use instead of this machine's. Run devlanes remote use \
             --local {} to switch back.",
            text(yielded, "winner"),
            crate::shell_quote(&lane)
        )));
    }
    lines
}

/// `devlanes remote ls BOX`: the item of box `name` in a `host.list` answer.
/// A name that differs only in case matches when exactly one box has it:
/// names of boxes paired peer to peer are unique without regard to case, and
/// other boxes' names may not be. An unknown name fails with `box_unknown`.
pub fn box_of(data: &Value, name: &str) -> Result<Value, devlanes_proto::RpcError> {
    let items = list(data, "items");
    let host = |item: &Value| item.get("host").and_then(Value::as_str).map(str::to_owned);
    let exact = items
        .iter()
        .find(|item| host(item).as_deref() == Some(name));
    let found = exact.or_else(|| {
        let mut folded = items
            .iter()
            .filter(|item| host(item).is_some_and(|host| host.eq_ignore_ascii_case(name)));
        match (folded.next(), folded.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    });
    found.cloned().ok_or_else(|| {
        devlanes_proto::RpcError::new(
            "box_unknown",
            serde_json::json!({"host": name}),
            crate::exit::NOT_FOUND,
        )
    })
}

/// Whether the link is down while the box's ports stay bound here and its
/// hostnames routed: connecting again, reconnecting, or waiting for a
/// sign-in or pairing. A first connect has no ports yet, so it changes
/// nothing there.
fn away(item: &Value) -> bool {
    matches!(
        text(item, "state").as_str(),
        "connecting" | "reconnecting" | "needs_auth" | "needs_pairing"
    )
}

/// Whether the link of `item` stopped. Its ports are released then, but the
/// answer of the `remote connect` it ends still lists them, from the mirror
/// as it last was.
fn stopped(item: &Value) -> bool {
    text(item, "state") == "stopped"
}

/// Whether `item` says how its connection runs: a `path`, or a `ping_ms`.
fn has_path(item: &Value) -> bool {
    item.get("path").is_some_and(Value::is_object)
        || item.get("ping_ms").and_then(Value::as_u64).is_some()
}

/// The table of `items`: `BOX VIA STATE LANES PORTS HOSTNAMES [PATH]`. `PATH`
/// shows only when a box has a `path` or a `ping_ms`, which only daemons that
/// measure them send. It is last, since only its cells grow long.
fn box_table(items: &[Value], cx: &Ctx<'_>) -> Vec<String> {
    let with_path = items.iter().any(has_path);
    let mut header = vec!["BOX", "VIA", "STATE", "LANES", "PORTS", "HOSTNAMES"];
    if with_path {
        header.push("PATH");
    }
    let mut rows = vec![header.into_iter().map(str::to_owned).collect::<Vec<_>>()];
    for item in items {
        let mut name = text(item, "host");
        if item.get("ephemeral").and_then(Value::as_bool) == Some(true) {
            name.push_str(" (throwaway)");
        }
        let (color, state) = state_words(item);
        let counts = Counts::of(item);
        let mut row = vec![
            name,
            or_dash(text(item, "transport")),
            cx.state_text(color, &state),
            count_cell(counts.lanes),
            counts.ports_cell(away(item)),
            count_cell(counts.hostnames),
        ];
        if with_path {
            row.push(path_cell(item).unwrap_or_else(|| "–".into()));
        }
        rows.push(row);
    }
    table(&rows, "")
}

/// `count`, or `–` for none.
fn count_cell(count: usize) -> String {
    if count == 0 {
        "–".into()
    } else {
        count.to_string()
    }
}

/// Whole milliseconds as `3 ms`, and below one as `<1 ms`.
fn millis(ms: u64) -> String {
    if ms == 0 {
        "<1 ms".into()
    } else {
        format!("{ms} ms")
    }
}

/// `box NAME transport=p2p state=connected since=14m lanes=1 ports=73/73
/// hostnames=56 version=0.18.0`, for agents.
fn agent_row(item: &Value) -> String {
    let mut line = format!(
        "box {} transport={}",
        text(item, "host"),
        or_dash(text(item, "transport"))
    );
    if item.get("ephemeral").and_then(Value::as_bool) == Some(true) {
        line.push_str(" throwaway=true");
    }
    line.push_str(&format!(" state={}", or_dash(text(item, "state"))));
    if let Some(attempt) = item.get("attempt").and_then(Value::as_u64) {
        line.push_str(&format!(" attempt={attempt}"));
    }
    if let Some(ms) = item.get("connected_since_ms").and_then(Value::as_u64) {
        line.push_str(&format!(" since={}", age(ms)));
    } else if let Some(ms) = item.get("last_connected_ms").and_then(Value::as_u64) {
        line.push_str(&format!(" last_connected={}", age(ms)));
    }
    let path = &item["path"];
    if path.is_object() {
        // The address stays out: agent output goes to the model's provider.
        line.push_str(&format!(" path={}", or_dash(text(path, "kind"))));
        if let Some(scope) = path.get("scope").and_then(Value::as_str) {
            line.push_str(&format!(" scope={}", clean(scope)));
        }
        if let Some(rtt) = path.get("rtt_ms").and_then(Value::as_u64) {
            line.push_str(&format!(" rtt_ms={rtt}"));
        }
    }
    if let Some(ping) = item.get("ping_ms").and_then(Value::as_u64) {
        line.push_str(&format!(" ping_ms={ping}"));
    }
    let counts = Counts::of(item);
    if counts.any() && !stopped(item) {
        line.push_str(&format!(" lanes={}", counts.lanes));
        if away(item) {
            line.push_str(&format!(" ports_kept={}", counts.bound));
        } else {
            line.push_str(&format!(" ports={}/{}", counts.bound, counts.ports));
        }
        line.push_str(&format!(" hostnames={}", counts.hostnames));
    }
    if let Some(version) = version(item) {
        line.push_str(&format!(" version={version}"));
    }
    line
}

/// The box's devlanes release, `0.18.0`: from its handshake, else from the
/// stored label `devlanes 0.18.0`.
fn version(item: &Value) -> Option<String> {
    let version = item
        .get("box")
        .and_then(|about| about.get("version"))
        .and_then(Value::as_str)
        .map(clean)
        .unwrap_or_else(|| text(item, "daemon_version"));
    let version = version.strip_prefix("devlanes ").unwrap_or(&version);
    version.split_whitespace().next().map(str::to_owned)
}

/// The box's ports in port order.
fn sorted_ports(item: &Value) -> Vec<&Value> {
    let mut ports: Vec<&Value> = list(item, "ports").iter().collect();
    ports.sort_by_key(|port| port["port"].as_u64());
    ports
}

/// `remote ls BOX`: the box's row, then its ports, URLs and syncs as
/// tables, then what needs attention.
fn detail(item: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let mut lines = if cx.agent() {
        vec![agent_row(item)]
    } else {
        box_table(std::slice::from_ref(item), cx)
    };
    let ports = sorted_ports(item);
    let routes = list(item, "routes");
    let syncs = list(item, "syncs");
    if cx.agent() {
        for port in &ports {
            let mut line = format!(
                "port {} lane={} unit={} state={}",
                display_value(&port["port"]),
                text(port, "lane"),
                text(port, "unit"),
                text(port, "state")
            );
            if let Some((key, value)) = port_cause(port) {
                line.push_str(&format!(" {key}={value:?}"));
            }
            lines.push(line);
        }
        for route in routes {
            lines.push(format!(
                "url {} lane={} unit={} state={}",
                route_url(route),
                text(route, "lane"),
                text(route, "unit"),
                text(route, "state")
            ));
        }
        for sync in syncs {
            lines.push(SyncRow::remote(sync).agent_line());
        }
    } else {
        if !ports.is_empty() {
            let mut rows = vec![
                ["PORT", "LANE", "UNIT", "STATE"]
                    .map(str::to_owned)
                    .to_vec(),
            ];
            for port in &ports {
                let (color, state) = port_words(port);
                rows.push(vec![
                    display_value(&port["port"]),
                    text(port, "lane"),
                    text(port, "unit"),
                    cx.state_text(color, &state),
                ]);
            }
            lines.push(String::new());
            lines.extend(table(&rows, ""));
        }
        if !routes.is_empty() {
            let mut rows = vec![["LANE", "UNIT", "STATE", "URL"].map(str::to_owned).to_vec()];
            for route in routes {
                let url = route_url(route);
                let state = text(route, "state");
                rows.push(vec![
                    text(route, "lane"),
                    text(route, "unit"),
                    cx.state_text(&state, &route_state_words(&state)),
                    if url.contains("://") {
                        cx.link(&url, &url)
                    } else {
                        url
                    },
                ]);
            }
            lines.push(String::new());
            lines.extend(table(&rows, ""));
        }
        if !syncs.is_empty() {
            let rows: Vec<SyncRow> = syncs.iter().map(SyncRow::remote).collect();
            lines.push(String::new());
            lines.extend(sync_table(&rows, cx));
        }
    }
    let mut notes = attention(item, false, cx);
    let name = text(item, "host");
    for port in &ports {
        let error = &port["last_error"];
        if !error.is_object() {
            continue;
        }
        let when = error
            .get("at_ms")
            .and_then(Value::as_u64)
            .map(|ms| format!(" {}", ago(ms)))
            .unwrap_or_default();
        notes.push(cx.warning(&sentence(&format!(
            "{name}: a connection to port {} failed{when} because {}",
            display_value(&port["port"]),
            text(error, "message")
        ))));
    }
    for sync in syncs {
        notes.extend(sync_problems(&SyncRow::remote(sync), cx));
    }
    // The tables are about ports, URLs and syncs; the notes about the box.
    let tables = !cx.agent() && !(ports.is_empty() && routes.is_empty() && syncs.is_empty());
    if tables && !notes.is_empty() {
        lines.push(String::new());
    }
    lines.extend(notes);
    lines
}

/// A route's URL to open here, or its hostname when it has none (a wildcard).
fn route_url(route: &Value) -> String {
    match route.get("url").and_then(Value::as_str) {
        Some(url) => clean(url),
        None => text(route, "host"),
    }
}

/// A route's state as the box row words the same state.
fn route_state_words(state: &str) -> String {
    match state {
        "sign_in_needed" => "needs sign-in".into(),
        "pairing_needed" => "needs pairing".into(),
        "" => "–".into(),
        other => other.replace('_', " "),
    }
}

/// The rest of a link's error that starts with the box as its subject,
/// `the box ...` or `box NAME ...`.
fn about_the_box<'a>(name: &str, error: &'a str) -> Option<&'a str> {
    error
        .strip_prefix("the box ")
        .or_else(|| error.strip_prefix(&format!("box {name} ")))
}

/// The link's error with the box named once. The daemon's errors start
/// with the box (`the box ...`, `box NAME ...`), which reads as `NAME ...`,
/// or with what reached it (`ssh to NAME ...`, `the command for NAME ...`),
/// which names it already. Any other error follows `NAME: `.
fn error_line(name: &str, error: &str) -> String {
    let named = [
        format!("ssh to {name} "),
        format!("the command for {name} "),
    ];
    match about_the_box(name, error) {
        Some(rest) => format!("{name} {rest}"),
        None if named.iter().any(|start| error.starts_with(start.as_str())) => error.to_owned(),
        None => format!("{name}: {error}"),
    }
}

/// Whether `error` gives `command` whole: a match followed by more of a
/// longer word (`hetz` in `hetzner`) does not count.
fn gives(error: &str, command: &str) -> bool {
    !command.is_empty()
        && error.match_indices(command).any(|(at, _)| {
            error[at + command.len()..]
                .chars()
                .next()
                .is_none_or(|next| !(next.is_alphanumeric() || next == '-' || next == '_'))
        })
}

/// The steps of the daemon's `fix` (`A, then B`) that `error` does not
/// give, as ` Run A.`, ` Then run B.` after an earlier step the error gave,
/// or nothing. A step counts as given when the error holds its command,
/// the step up to ` on `.
fn run_fix(error: &str, fix: &str) -> String {
    let steps: Vec<&str> = fix
        .trim_end_matches('.')
        .split(", then ")
        .map(str::trim)
        .filter(|step| !step.is_empty())
        .collect();
    let command = |step: &str| step.split(" on ").next().unwrap_or(step).trim().to_owned();
    let Some(first) = steps.iter().position(|step| !gives(error, &command(step))) else {
        return String::new();
    };
    let missing: Vec<&str> = steps[first..]
        .iter()
        .copied()
        .filter(|step| !gives(error, &command(step)))
        .collect();
    let verb = if first == 0 { "Run" } else { "Then run" };
    format!(" {verb} {}.", missing.join(", then "))
}

/// The lines about `item` that need someone to act, one each: the link's
/// error with the command that fixes it, a paused pairing, the box's
/// warnings, skipped lanes and hostnames, and with `ports` the ports this
/// machine does not mirror, counted by why.
fn attention(item: &Value, ports: bool, cx: &Ctx<'_>) -> Vec<String> {
    let name = text(item, "host");
    let mut lines = Vec::new();
    let error = bare(&text(item, "error"));
    if !error.is_empty() && text(item, "state") != "connected" {
        let mut line = sentence(&error_line(&name, &error));
        line.push_str(&run_fix(&error, &text(item, "fix")));
        lines.push(cx.warning(&line));
    }
    if let Some(wait) = item
        .get("pairing_retry_at_ms")
        .and_then(super::other::until)
    {
        lines.push(cx.warning(&format!("{name} takes pairing codes again in {wait}.")));
    }
    // The daemon also lists each port it cannot bind as a warning. A port
    // whose cause the port lines below or the detail table name is said
    // there; the others keep their warning.
    let counted: BTreeSet<String> = list(item, "ports")
        .iter()
        .filter(|port| why_not(port).is_some())
        .flat_map(|port| list(port, "conflicts"))
        .map(|conflict| text(conflict, "message"))
        .collect();
    for warning in list(item, "warnings") {
        let warning = display_value(warning);
        if !counted.contains(&warning) {
            lines.push(cx.warning(&sentence(&format!("{name}: {}", bare(&warning)))));
        }
    }
    if ports {
        for (why, numbers) in unmirrored(item) {
            let mut line = match numbers.as_slice() {
                [one] => format!("{name}: port {one} is not mirrored because {}.", why.one),
                many => {
                    let shown: Vec<String> = many.iter().take(2).map(u64::to_string).collect();
                    let rest = match many.len().saturating_sub(2) {
                        0 => String::new(),
                        rest => format!(", +{rest}"),
                    };
                    format!(
                        "{name}: {} ports are not mirrored because {} ({}{rest}).",
                        many.len(),
                        why.many,
                        shown.join(", ")
                    )
                }
            };
            // The OS's reason is long, so it waits in the detail view.
            if why == CANNOT_LISTEN {
                line.push_str(&format!(
                    " Run devlanes remote ls {} to see why.",
                    crate::shell_quote(&name)
                ));
            }
            lines.push(cx.warning(&line));
        }
    }
    for skipped in list(item, "skipped_lanes") {
        lines.push(cx.warning(&format!("{name}: {}", skipped_note(&name, skipped))));
    }
    let refused = list(item, "skipped_hosts");
    if !refused.is_empty() {
        // `remote connect` answers without `suffixes`.
        let suffixes: Vec<String> = list(item, "suffixes")
            .iter()
            .map(|suffix| format!(".{}", display_value(suffix)))
            .collect();
        let routes = |them: &str| {
            if suffixes.is_empty() {
                format!("this machine does not route {them}")
            } else {
                format!(
                    "this machine routes only valid hostnames that end in {}",
                    suffixes.join(" or ")
                )
            }
        };
        let first = text(&refused[0], "host");
        let line = match refused.len() {
            1 => format!(
                "{name}: hostname {first} is not mirrored because {}.",
                routes("it")
            ),
            n => format!(
                "{name}: {n} hostnames are not mirrored because {} ({first}, +{}).",
                routes("them"),
                n - 1
            ),
        };
        lines.push(cx.warning(&line));
    }
    lines
}

/// A daemon's text without the backticks it puts around commands, so a
/// line that ends in a command of its own (` Run devlanes ...`) prints both
/// the same way, as the TUI does.
fn bare(text: &str) -> String {
    text.replace('`', "")
}

/// `text` ending in a full stop.
fn sentence(text: &str) -> String {
    let text = text.trim_end();
    if text.ends_with(['.', '!', '?']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

/// Why box ports are not mirrored here, for one port and for several.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Why {
    one: &'static str,
    many: &'static str,
}

// The causes the detail view's cells name for one port (`used here by ...`,
// `cannot listen here: ...`), as sentences about one port or several.
const USED: Why = Why {
    one: "it is used here by a program",
    many: "they are used here by programs",
};
const OTHER_BOX: Why = Why {
    one: "it is used here by another box",
    many: "they are used here by other boxes",
};
const LOCAL_LANE: Why = Why {
    one: "it is used here by a lane",
    many: "they are used here by lanes",
};
const CANNOT_LISTEN: Why = Why {
    one: "this machine cannot listen on it",
    many: "this machine cannot listen on them",
};

/// Why `port` is not mirrored, from its `state` and conflicts; `None` for a
/// port that is mirrored or still waiting for its listener.
fn why_not(port: &Value) -> Option<Why> {
    match text(port, "state").as_str() {
        "local_lane" => Some(LOCAL_LANE),
        "in_use" if box_conflict(port).is_some() => Some(OTHER_BOX),
        "in_use" => Some(USED),
        "failed" => Some(CANNOT_LISTEN),
        _ => None,
    }
}

/// The conflict of `port` with another box's lane, if it has one.
fn box_conflict(port: &Value) -> Option<&Value> {
    list(port, "conflicts")
        .iter()
        .find(|conflict| conflict.get("box").is_some_and(|b| !b.is_null()))
}

/// What keeps `port` from being mirrored, as the agent key and its value:
/// `holder` (what uses it), `owner` (the local lane it belongs to) or
/// `error` (why binding failed).
fn port_cause(port: &Value) -> Option<(&'static str, String)> {
    let conflicts = list(port, "conflicts");
    match text(port, "state").as_str() {
        "in_use" => conflicts
            .iter()
            .map(|conflict| text(conflict, "holder"))
            .find(|holder| !holder.is_empty())
            .map(|holder| ("holder", holder)),
        "local_lane" => conflicts
            .iter()
            .map(|conflict| text(conflict, "local"))
            .find(|owner| !owner.is_empty())
            .map(|owner| ("owner", owner)),
        "failed" => conflicts.first().map(|conflict| {
            let message = text(conflict, "message");
            let error = message
                .split_once(" failed: ")
                .map_or(message.clone(), |(_, error)| error.to_owned());
            ("error", error)
        }),
        _ => None,
    }
}

/// The ports of `item` this machine does not mirror, grouped by why, in
/// port order.
fn unmirrored(item: &Value) -> Vec<(Why, Vec<u64>)> {
    let mut groups: BTreeMap<Why, Vec<u64>> = BTreeMap::new();
    for port in sorted_ports(item) {
        if let (Some(why), Some(number)) = (why_not(port), port["port"].as_u64()) {
            groups.entry(why).or_default().push(number);
        }
    }
    groups.into_iter().collect()
}

/// A port's state in the detail table, with the state word that colors it:
/// `mirrored`, or what keeps it from being mirrored.
fn port_words(port: &Value) -> (&'static str, String) {
    match (text(port, "state").as_str(), port_cause(port)) {
        ("bound", _) => ("ready", "mirrored".into()),
        ("in_use", Some((_, holder))) => ("warn", format!("used here by {holder}")),
        // `local lane acme@2`: every lane in this view is used here.
        ("local_lane", Some((_, owner))) => (
            "warn",
            format!("used here by {}", owner.replacen("local ", "", 1)),
        ),
        ("failed", Some((_, error))) => ("warn", format!("cannot listen here: {error}")),
        ("in_use", None) => ("warn", "used here".into()),
        ("local_lane", None) => ("warn", "used here by a lane".into()),
        ("failed", None) => ("warn", "cannot listen here".into()),
        _ => ("idle", "waiting".into()),
    }
}

/// The line about a lane box `host` skips: why, from the daemon's `reason`,
/// and the command that switches to it, or what to do first while a lane
/// running here keeps the hostnames.
fn skipped_note(host: &str, skipped: &Value) -> String {
    let lane = text(skipped, "lane");
    let reference = crate::shell_quote(&lane);
    let host = crate::shell_quote(host);
    let reason = text(skipped, "reason");
    let switch = format!("devlanes remote use {host} {reference} to switch.");
    match skipped.get("can_use").and_then(Value::as_bool) {
        Some(true) => format!("lane {lane} is not mirrored because {reason}. Run {switch}"),
        Some(false) => {
            let (_, stop) = super::words::local_hold(skipped, &text(skipped, "winner_lane"));
            format!("lane {lane} is not mirrored because {reason}. {stop} Then run {switch}")
        }
        // A daemon from before lane choices.
        None => format!("lane {lane} is not mirrored because {reason}."),
    }
}

/// What a box gives this machine, counted.
struct Counts {
    lanes: usize,
    ports: usize,
    bound: usize,
    hostnames: usize,
}

impl Counts {
    /// The mirrored lanes, ports and hostnames of `item`.
    fn of(item: &Value) -> Self {
        let ports = list(item, "ports");
        let routes = list(item, "routes");
        let lanes: BTreeSet<String> = ports
            .iter()
            .chain(routes)
            .map(|entry| text(entry, "lane"))
            .filter(|lane| !lane.is_empty())
            .collect();
        let hostnames: BTreeSet<String> = routes.iter().map(|route| text(route, "host")).collect();
        Self {
            lanes: lanes.len(),
            ports: ports.len(),
            bound: ports
                .iter()
                .filter(|port| text(port, "state") == "bound")
                .count(),
            hostnames: hostnames.len(),
        }
    }

    /// Whether the box gives anything.
    fn any(&self) -> bool {
        self.lanes + self.ports + self.hostnames > 0
    }

    /// The `PORTS` cell: `71/73` mirrored of listed, or `73 kept` while the
    /// link is `away` and the ports stay bound without a box behind them.
    fn ports_cell(&self, away: bool) -> String {
        match (self.ports, away) {
            (0, _) => "–".into(),
            (_, true) if self.bound == 0 => "–".into(),
            (_, true) => format!("{} kept", self.bound),
            (ports, false) => format!("{}/{ports}", self.bound),
        }
    }

    /// `1 lane · 71 of 73 ports · 56 hostnames`, or `73 ports kept` for the
    /// ports while the link is `away`, without the parts that are zero;
    /// `None` when the box gives nothing.
    fn sentence(&self, away: bool) -> Option<String> {
        let mut parts = Vec::new();
        if self.lanes > 0 {
            parts.push(super::plural(self.lanes, "lane"));
        }
        let word = |count: usize| if count == 1 { "port" } else { "ports" };
        match (self.ports, away) {
            (0, _) => {}
            (_, true) if self.bound > 0 => {
                parts.push(format!("{} {} kept", self.bound, word(self.bound)));
            }
            (_, true) => {}
            (ports, false) => parts.push(format!("{} of {ports} {}", self.bound, word(ports))),
        }
        if self.hostnames > 0 {
            parts.push(super::plural(self.hostnames, "hostname"));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// The link's state in words, with the state word that colors it:
/// `connected for 14m`, `needs sign-in`, `disconnected (last connected 2d ago)`.
fn state_words(item: &Value) -> (&'static str, String) {
    let state = text(item, "state");
    match state.as_str() {
        "connected" => (
            "ready",
            match item.get("connected_since_ms").and_then(Value::as_u64) {
                Some(ms) => format!("connected for {}", age(ms)),
                None => "connected".into(),
            },
        ),
        "connecting" => (
            "starting",
            match item.get("attempt").and_then(Value::as_u64) {
                Some(attempt) if attempt > 1 => format!("connecting (attempt {attempt})"),
                _ => "connecting".into(),
            },
        ),
        "reconnecting" => ("reconnecting", "reconnecting".into()),
        "needs_auth" => ("needs_auth", "needs sign-in".into()),
        "needs_pairing" if revoked(item) => ("needs_pairing", "revoked".into()),
        "needs_pairing" => ("needs_pairing", "needs pairing".into()),
        "failed" if revoked(item) => ("failed", "revoked".into()),
        "failed" => ("failed", "failed".into()),
        "disconnected" | "stopped" => (
            "stopped",
            match item.get("last_connected_ms").and_then(Value::as_u64) {
                Some(ms) => format!("disconnected (last connected {})", ago(ms)),
                None => "disconnected".into(),
            },
        ),
        _ => ("stopped", or_dash(state.replace('_', " "))),
    }
}

/// How the connection runs: the daemon's `path`, as
/// `direct · local network · 3 ms` or `relay · finding a direct path`, else
/// `ping 12 ms` from `ping_ms`.
fn path_cell(item: &Value) -> Option<String> {
    let path = &item["path"];
    match text(path, "kind").as_str() {
        "direct" => {
            let mut parts = vec!["direct".to_owned()];
            let scope = match text(path, "scope").as_str() {
                "same_machine" => Some("this machine"),
                "local_network" => Some("local network"),
                "cgnat" => Some("VPN or carrier NAT"),
                "public" => Some("internet"),
                _ => None,
            };
            parts.extend(scope.map(str::to_owned));
            // Before its first round trip a path has no RTT; the session's
            // ping stands in.
            parts.extend(
                path.get("rtt_ms")
                    .and_then(Value::as_u64)
                    .or_else(|| item.get("ping_ms").and_then(Value::as_u64))
                    .map(millis),
            );
            Some(parts.join(" · "))
        }
        "relay" => Some("relay · finding a direct path".into()),
        _ => item
            .get("ping_ms")
            .and_then(Value::as_u64)
            .map(|ping| format!("ping {}", millis(ping))),
    }
}

/// Whether the box revoked this machine, so nothing of it is mirrored here.
fn revoked(item: &Value) -> bool {
    item.get("revoked").and_then(Value::as_bool) == Some(true)
}

/// `value`, or `–` when it is empty.
fn or_dash(value: String) -> String {
    if value.is_empty() {
        "–".into()
    } else {
        value
    }
}

/// The link of box `name` in `state` as a sentence's start, with the state
/// word that colors it: `connected to studio`, `hetzner needs sign-in`.
/// `None` for a state without words.
fn state_phrase(name: &str, data: &Value) -> Option<(&'static str, String)> {
    Some(match text(data, "state").as_str() {
        "connecting" => (
            "starting",
            match data.get("attempt").and_then(Value::as_u64) {
                Some(attempt) if attempt > 1 => format!("connecting to {name} (attempt {attempt})"),
                _ => format!("connecting to {name}"),
            },
        ),
        "connected" => ("ready", format!("connected to {name}")),
        "reconnecting" => ("reconnecting", format!("reconnecting to {name}")),
        "needs_auth" => ("needs_auth", format!("{name} needs sign-in")),
        "needs_pairing" if revoked(data) => {
            ("needs_pairing", format!("{name} revoked this machine"))
        }
        "needs_pairing" => ("needs_pairing", format!("{name} needs pairing")),
        "failed" if revoked(data) => ("failed", format!("{name} revoked this machine")),
        "failed" => ("failed", format!("connecting to {name} failed")),
        "stopped" | "disconnected" => ("stopped", format!("disconnected from {name}")),
        _ => return None,
    })
}

/// `remote connect`, after the pairing lines: the box in one line and what
/// needs attention. `stopped_shown` is true when an event line already said
/// the link stopped; the daemon sends none when `remote disconnect` ends an
/// attached connect, so the result says it then. A stopped link gives
/// nothing any more, so it gets no counts and no port or warning lines.
pub(super) fn connect_summary(data: &Value, stopped_shown: bool, cx: &Ctx<'_>) -> Vec<String> {
    let name = text(data, "host");
    let mut lines = Vec::new();
    if cx.agent() {
        lines.push(agent_row(data));
    } else if !(stopped(data) && stopped_shown) {
        let (color, phrase) = state_phrase(&name, data).unwrap_or_else(|| {
            let (color, words) = state_words(data);
            (color, format!("{name}: {words}"))
        });
        let mut line = cx.state_text(color, &phrase);
        // A box that is away: the counts are no answer to its state.
        match Counts::of(data).sentence(away(data)) {
            _ if stopped(data) => {}
            Some(counts) if away(data) => line.push_str(&format!(". {counts}.")),
            Some(counts) => line.push_str(&format!(": {counts}")),
            None => {}
        }
        lines.push(line);
    }
    if !stopped(data) {
        lines.extend(attention(data, true, cx));
    }
    lines
}

/// A `remote.state` event of an attached `remote connect`, in words: the
/// state first, then the error and the command that fixes it as sentences
/// of their own. `None` for a state without words.
pub(super) fn state_event(event: &Event, cx: &Ctx<'_>) -> Option<String> {
    let data = &event.data;
    let name = text(data, "host");
    let (color, mut phrase) = state_phrase(&name, data)?;
    if text(data, "state") == "reconnecting"
        && let Some(ms) = data.get("retry_in_ms").and_then(Value::as_u64)
    {
        phrase.push_str(&format!(" in {}", super::duration(ms)));
    }
    let mut line = cx.state_text(color, &phrase);
    let mut error = bare(&text(data, "error"));
    // `NAME revoked this machine` already says the error's first sentence.
    if revoked(data)
        && let Some(rest) = error.strip_prefix("the box revoked this machine's pairing. ")
    {
        error = rest.to_owned();
    }
    if !error.is_empty() {
        let shown = match about_the_box(&name, &error) {
            Some(rest) => format!("The box {rest}"),
            // `the command for NAME ...` starts a sentence here.
            None => match error.strip_prefix("the ") {
                Some(rest) => format!("The {rest}"),
                None => error.clone(),
            },
        };
        line.push_str(&format!(". {}", sentence(&shown)));
        line.push_str(&run_fix(&error, &text(data, "fix")));
    }
    Some(line)
}

/// One synced folder for the sync tables.
struct SyncRow {
    lane: String,
    unit: String,
    from: String,
    to: String,
    /// The syncer's state, `failed` when it stopped on an error.
    state: String,
    /// Why it failed or did not start.
    error: String,
    /// How many problems the sync ran into, in words, and the last one.
    problems: Option<(String, String)>,
    /// Received from a box, in a list that also has this machine's syncs.
    from_box: bool,
}

/// The most problems a box's sync keeps (`remote/sync.rs`); a full list may
/// stand for more.
const KEPT_PROBLEMS: usize = 16;

impl SyncRow {
    /// A sync this machine receives from a box: `remote ls`'s `syncs` and
    /// `remote sync`'s `remote`.
    fn remote(sync: &Value) -> Self {
        let errors = list(sync, "errors");
        let problems = errors.last().map(|last| {
            let count = if errors.len() >= KEPT_PROBLEMS {
                format!("{KEPT_PROBLEMS} or more problems")
            } else {
                super::plural(errors.len(), "problem")
            };
            (count, display_value(last))
        });
        Self {
            lane: text(sync, "lane"),
            unit: text(sync, "unit"),
            from: text(sync, "from"),
            to: text(sync, "to"),
            state: text(sync, "state"),
            error: text(sync, "error"),
            problems,
            from_box: false,
        }
    }

    /// A sync of a lane running here, from `remote sync`'s `items`.
    fn local(item: &Value) -> Self {
        let local = &item["local"];
        let status = &local["status"];
        let error = text(local, "error");
        let errors = list(status, "errors");
        let problems = errors.last().map(|last| {
            let count = status
                .get("error_count")
                .and_then(Value::as_u64)
                .and_then(|count| usize::try_from(count).ok())
                .unwrap_or(errors.len());
            (super::plural(count, "problem"), text(last, "message"))
        });
        Self {
            lane: text(item, "lane"),
            unit: text(item, "unit"),
            from: text(item, "from"),
            to: text(local, "to"),
            state: if error.is_empty() {
                text(status, "state")
            } else {
                "failed".into()
            },
            error,
            problems,
            from_box: false,
        }
    }

    /// The state in words, with the state word that colors it.
    fn state_words(&self) -> (&'static str, String) {
        match self.state.as_str() {
            "watching" => ("ready", "up to date".into()),
            "syncing" | "comparing" => ("starting", self.state.clone()),
            "waiting_for_source" => ("warn", "waiting for the folder".into()),
            "failed" => ("failed", "failed".into()),
            "" => ("idle", "starting".into()),
            other => ("idle", other.replace('_', " ")),
        }
    }

    /// `sync LANE:UNIT FROM -> TO state=STATE`, with `box=true` for a sync
    /// received from a box in `remote sync`.
    fn agent_line(&self) -> String {
        let mut line = format!(
            "sync {}:{} {} -> {} state={}",
            self.lane,
            self.unit,
            self.from,
            or_dash(self.to.clone()),
            or_dash(self.state.clone())
        );
        if self.from_box {
            line.push_str(" box=true");
        }
        line
    }
}

/// `LANE UNIT STATE FROM -> TO`.
fn sync_table(rows: &[SyncRow], cx: &Ctx<'_>) -> Vec<String> {
    let mut table_rows = vec![
        ["LANE", "UNIT", "STATE", "FROM -> TO"]
            .map(str::to_owned)
            .to_vec(),
    ];
    for row in rows {
        let (color, state) = row.state_words();
        table_rows.push(vec![
            if row.from_box {
                format!("{} (from a box)", row.lane)
            } else {
                row.lane.clone()
            },
            row.unit.clone(),
            cx.state_text(color, &state),
            format!("{} -> {}", row.from, or_dash(row.to.clone())),
        ]);
    }
    table(&table_rows, "")
}

/// A failed sync and the problems a sync ran into, one line each.
fn sync_problems(row: &SyncRow, cx: &Ctx<'_>) -> Vec<String> {
    let mut lines = Vec::new();
    let subject = format!("{}:{}", row.lane, row.unit);
    if !row.error.is_empty() {
        lines.push(cx.warning(&sentence(&format!(
            "{subject}: syncing {} failed: {}",
            row.from, row.error
        ))));
    }
    if let Some((count, last)) = &row.problems {
        lines.push(cx.warning(&format!(
            "{subject}: syncing {} ran into {count}. The last was \"{last}\".",
            row.from
        )));
    }
    lines
}

/// `remote sync`: the synced folders of lanes running here, then those this
/// machine receives from boxes.
pub(super) fn sync_status(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let mut rows: Vec<SyncRow> = list(data, "items").iter().map(SyncRow::local).collect();
    rows.extend(list(data, "remote").iter().map(|sync| SyncRow {
        from_box: true,
        ..SyncRow::remote(sync)
    }));
    if rows.is_empty() {
        return vec!["no synced folders".into()];
    }
    let mut lines = if cx.agent() {
        rows.iter().map(SyncRow::agent_line).collect()
    } else {
        sync_table(&rows, cx)
    };
    for row in &rows {
        lines.extend(sync_problems(row, cx));
    }
    lines
}
