//! `remote ls`, `remote connect` and `remote sync`: one row per box or synced
//! folder, and under the table only what needs attention, counted rather than
//! listed. `remote ls BOX` shows one box's ports, URLs and syncs.

use std::collections::BTreeSet;

use devlanes_proto::Event;
use serde_json::Value;

use super::{Ctx, age, clean, display_value, list, other::ago, plural, table, text};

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
            "{}'s {lane} is in use instead of this machine's. devlanes remote use --local {} \
             switches back.",
            text(yielded, "winner"),
            crate::shell_quote(&lane)
        )));
    }
    lines
}

/// `devlanes remote ls BOX`: the item of box `name` in a `host.list` answer,
/// matched exactly or else without case, as the daemon compares names. An
/// unknown name fails with `box_unknown`.
pub fn box_of(data: &Value, name: &str) -> Result<Value, devlanes_proto::RpcError> {
    let items = list(data, "items");
    let named = |item: &&Value| item.get("host").and_then(Value::as_str) == Some(name);
    let folded = |item: &&Value| {
        item.get("host")
            .and_then(Value::as_str)
            .is_some_and(|host| host.eq_ignore_ascii_case(name))
    };
    items
        .iter()
        .find(named)
        .or_else(|| items.iter().find(folded))
        .cloned()
        .ok_or_else(|| {
            devlanes_proto::RpcError::new(
                "box_unknown",
                serde_json::json!({"host": name}),
                crate::exit::NOT_FOUND,
            )
        })
}

/// The table of `items`: `BOX VIA [PATH] STATE MIRRORS`. `PATH` shows only
/// when a box has a `path`, which only daemons that measure it send.
fn box_table(items: &[Value], cx: &Ctx<'_>) -> Vec<String> {
    let with_path = items
        .iter()
        .any(|item| item.get("path").is_some_and(Value::is_object));
    let mut header = vec!["BOX", "VIA"];
    if with_path {
        header.push("PATH");
    }
    header.extend(["STATE", "MIRRORS"]);
    let mut rows = vec![header.into_iter().map(str::to_owned).collect::<Vec<_>>()];
    for item in items {
        let mut name = text(item, "host");
        if item.get("ephemeral").and_then(Value::as_bool) == Some(true) {
            name.push_str(" (throwaway)");
        }
        let mut row = vec![name, or_dash(text(item, "transport"))];
        if with_path {
            row.push(path_words(&item["path"]).unwrap_or_else(|| "–".into()));
        }
        let (color, state) = state_words(item);
        row.push(cx.state_text(color, &state));
        row.push(mirrors(item).unwrap_or_else(|| "–".into()));
        rows.push(row);
    }
    table(&rows, "")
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
    let counts = Counts::of(item);
    if counts.any() {
        line.push_str(&format!(
            " lanes={} ports={}/{} hostnames={}",
            counts.lanes, counts.bound, counts.ports, counts.hostnames
        ));
    }
    let version = item
        .get("box")
        .and_then(|about| about.get("version"))
        .and_then(Value::as_str)
        .map(clean)
        .unwrap_or_else(|| text(item, "daemon_version"));
    if !version.is_empty() {
        line.push_str(&format!(" version={}", version.replace(' ', "_")));
    }
    line
}

/// `remote ls BOX`: the box's row, then its ports, URLs and syncs as
/// tables, then what needs attention.
fn detail(item: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let mut lines = if cx.agent() {
        vec![agent_row(item)]
    } else {
        box_table(std::slice::from_ref(item), cx)
    };
    let ports = list(item, "ports");
    let routes = list(item, "routes");
    let syncs = list(item, "syncs");
    if cx.agent() {
        for port in ports {
            lines.push(format!(
                "port {} lane={} unit={} state={}",
                display_value(&port["port"]),
                text(port, "lane"),
                text(port, "unit"),
                text(port, "state")
            ));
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
            lines.push(format!(
                "sync {}:{} {} -> {} state={}",
                text(sync, "lane"),
                text(sync, "unit"),
                text(sync, "from"),
                text(sync, "to"),
                text(sync, "state")
            ));
        }
    } else {
        if !ports.is_empty() {
            let mut rows = vec![
                ["PORT", "LANE", "UNIT", "STATE"]
                    .map(str::to_owned)
                    .to_vec(),
            ];
            for port in ports {
                let (color, state) = port_words(port);
                rows.push(vec![
                    display_value(&port["port"]),
                    text(port, "lane"),
                    text(port, "unit"),
                    cx.state_text(color, state),
                ]);
            }
            lines.push(String::new());
            lines.extend(table(&rows, ""));
        }
        if !routes.is_empty() {
            let mut rows = vec![["URL", "LANE", "UNIT", "STATE"].map(str::to_owned).to_vec()];
            for route in routes {
                let url = route_url(route);
                let state = or_dash(text(route, "state"));
                rows.push(vec![
                    if url.contains("://") {
                        cx.link(&url, &url)
                    } else {
                        url
                    },
                    text(route, "lane"),
                    text(route, "unit"),
                    cx.state(&state),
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
    lines.extend(attention(item, false, cx));
    let name = text(item, "host");
    for port in ports {
        let error = &port["last_error"];
        if !error.is_object() {
            continue;
        }
        let when = error
            .get("at_ms")
            .and_then(Value::as_u64)
            .map(|ms| format!(" {}", ago(ms)))
            .unwrap_or_default();
        lines.push(cx.warning(&format!(
            "{name}: a connection to port {} failed{when} because {}",
            display_value(&port["port"]),
            text(error, "message")
        )));
    }
    for sync in syncs {
        lines.extend(sync_problems(&SyncRow::remote(sync), cx));
    }
    lines
}

/// A route's URL to open here, or its hostname when it has none (a wildcard).
fn route_url(route: &Value) -> String {
    match route.get("url").and_then(Value::as_str) {
        Some(url) => clean(url),
        None => text(route, "host"),
    }
}

/// The lines about `item` that need someone to act, one each: the link's
/// error with the command that fixes it, a paused pairing, the box's
/// warnings, skipped lanes and hostnames, and with `ports` the ports this
/// machine does not mirror, counted by why.
fn attention(item: &Value, ports: bool, cx: &Ctx<'_>) -> Vec<String> {
    let name = text(item, "host");
    let mut lines = Vec::new();
    let error = text(item, "error");
    if !error.is_empty() && text(item, "state") != "connected" {
        let mut line = format!("{name}: {}", sentence(&error));
        let fix = text(item, "fix");
        if !fix.is_empty() {
            line.push_str(&format!(" Run {}.", fix.trim_end_matches('.')));
        }
        lines.push(cx.warning(&line));
    }
    if let Some(wait) = item
        .get("pairing_retry_at_ms")
        .and_then(super::other::until)
    {
        lines.push(cx.warning(&format!("{name} takes pairing codes again in {wait}.")));
    }
    // Each port this machine cannot bind is also a warning; the count below
    // says it once.
    let port_messages: BTreeSet<String> = list(item, "ports")
        .iter()
        .flat_map(|port| list(port, "conflicts"))
        .map(|conflict| text(conflict, "message"))
        .collect();
    for warning in list(item, "warnings") {
        let warning = display_value(warning);
        if !port_messages.contains(&warning) {
            lines.push(cx.warning(&format!("{name}: {warning}")));
        }
    }
    if ports {
        for (why, numbers) in unmirrored(item) {
            let line = match numbers.as_slice() {
                [one] => format!("{name}: port {one} is not mirrored because {}", why.one),
                many => {
                    let shown: Vec<String> = many.iter().take(2).map(u64::to_string).collect();
                    let rest = match many.len().saturating_sub(2) {
                        0 => String::new(),
                        rest => format!(", +{rest}"),
                    };
                    format!(
                        "{name}: {} ports are not mirrored because {} ({}{rest})",
                        many.len(),
                        why.many,
                        shown.join(", ")
                    )
                }
            };
            lines.push(cx.warning(&line));
        }
    }
    for skipped in list(item, "skipped_lanes") {
        lines.push(cx.warning(&format!(
            "{name}: {} is {}",
            text(skipped, "lane"),
            skipped_note(&name, skipped)
        )));
    }
    let refused = list(item, "skipped_hosts");
    if !refused.is_empty() {
        let first = text(&refused[0], "host");
        let line = match refused.len() {
            1 => format!(
                "{name}: {first} is not mirrored because this machine does not route that name"
            ),
            n => format!(
                "{name}: {n} hostnames are not mirrored because this machine does not route \
                 their names ({first}, +{})",
                n - 1
            ),
        };
        lines.push(cx.warning(&line));
    }
    lines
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

const HELD: Why = Why {
    one: "a program here holds it",
    many: "a program here holds them",
};
const OTHER_BOX: Why = Why {
    one: "another box's lane uses it here",
    many: "another box's lane uses them here",
};
const LOCAL_LANE: Why = Why {
    one: "it belongs to a lane here",
    many: "they belong to a lane here",
};
const NOT_BOUND: Why = Why {
    one: "this machine could not bind it",
    many: "this machine could not bind them",
};

/// Why `port` is not mirrored, from its `state` and conflicts; `None` for a
/// port that is mirrored or still waiting for its listener.
fn why_not(port: &Value) -> Option<Why> {
    match text(port, "state").as_str() {
        "local_lane" => Some(LOCAL_LANE),
        "in_use"
            if list(port, "conflicts")
                .iter()
                .any(|conflict| conflict.get("box").is_some_and(|b| !b.is_null())) =>
        {
            Some(OTHER_BOX)
        }
        "in_use" => Some(HELD),
        "failed" => Some(NOT_BOUND),
        _ => None,
    }
}

/// The ports of `item` this machine does not mirror, grouped by why, in
/// port order.
fn unmirrored(item: &Value) -> Vec<(Why, Vec<u64>)> {
    let mut groups: std::collections::BTreeMap<Why, Vec<u64>> = Default::default();
    for port in list(item, "ports") {
        if let (Some(why), Some(number)) = (why_not(port), port["port"].as_u64()) {
            groups.entry(why).or_default().push(number);
        }
    }
    groups
        .into_iter()
        .map(|(why, mut numbers)| {
            numbers.sort_unstable();
            (why, numbers)
        })
        .collect()
}

/// A port's state in the detail table, with the state word that colors it.
fn port_words(port: &Value) -> (&'static str, &'static str) {
    if let Some(why) = why_not(port) {
        return ("warn", why.one);
    }
    match text(port, "state").as_str() {
        "bound" => ("ready", "mirrored"),
        _ => ("idle", "waiting"),
    }
}

/// The note of a lane box `host` skips: why, from the daemon's `reason`,
/// and the command that switches to it, or what to do first while a lane
/// running here keeps the hostnames.
fn skipped_note(host: &str, skipped: &Value) -> String {
    let lane = crate::shell_quote(&text(skipped, "lane"));
    let host = crate::shell_quote(host);
    let reason = text(skipped, "reason");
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
        None => format!("not mirrored because {reason}."),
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
}

/// `1 lane · 73 of 73 ports · 56 hostnames`, without the parts that are
/// zero; `None` when the box gives nothing.
fn mirrors(item: &Value) -> Option<String> {
    let counts = Counts::of(item);
    if !counts.any() {
        return None;
    }
    let mut parts = Vec::new();
    if counts.lanes > 0 {
        parts.push(plural(counts.lanes, "lane"));
    }
    if counts.ports > 0 {
        let word = if counts.ports == 1 { "port" } else { "ports" };
        parts.push(format!("{} of {} {word}", counts.bound, counts.ports));
    }
    if counts.hostnames > 0 {
        parts.push(plural(counts.hostnames, "hostname"));
    }
    Some(parts.join(" · "))
}

/// The link's state in words, with the state word that colors it:
/// `connected for 14m`, `needs sign-in`, `disconnected, last connected 2d ago`.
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
        "needs_pairing" => ("needs_pairing", "needs pairing".into()),
        "failed" => ("failed", "failed".into()),
        "disconnected" | "stopped" => (
            "stopped",
            match item.get("last_connected_ms").and_then(Value::as_u64) {
                Some(ms) => format!("disconnected, last connected {}", ago(ms)),
                None => "disconnected".into(),
            },
        ),
        _ => ("stopped", or_dash(state.replace('_', " "))),
    }
}

/// How the connection runs, from the daemon's `path`:
/// `direct · local network · 3 ms` or `relay · finding a direct path`.
fn path_words(path: &Value) -> Option<String> {
    match text(path, "kind").as_str() {
        "direct" => {
            let mut parts = vec!["direct".to_owned()];
            let scope = match text(path, "scope").as_str() {
                "same_machine" => Some("this machine"),
                "local_network" => Some("local network"),
                "cgnat" => Some("VPN or carrier NAT"),
                "public" => Some("public"),
                _ => None,
            };
            parts.extend(scope.map(str::to_owned));
            parts.extend(
                path.get("rtt_ms")
                    .and_then(Value::as_u64)
                    .map(|rtt| format!("{rtt} ms")),
            );
            Some(parts.join(" · "))
        }
        "relay" => Some("relay · finding a direct path".into()),
        _ => None,
    }
}

/// `value`, or `–` when it is empty.
fn or_dash(value: String) -> String {
    if value.is_empty() {
        "–".into()
    } else {
        value
    }
}

/// `remote connect`, after the pairing lines: the box in one line and what
/// needs attention.
pub(super) fn connect_summary(data: &Value, cx: &Ctx<'_>) -> Vec<String> {
    let mut lines = if cx.agent() {
        vec![agent_row(data)]
    } else {
        let mut name = text(data, "host");
        let via = text(data, "transport");
        if !via.is_empty() {
            name.push_str(&format!(" ({via})"));
        }
        let (color, state) = state_words(data);
        vec![match (text(data, "state").as_str(), mirrors(data)) {
            ("connected", Some(mirrors)) => {
                format!("{} to {name}: {mirrors}", cx.state_text(color, "connected"))
            }
            ("connected", None) => format!("{} to {name}", cx.state_text(color, "connected")),
            _ => format!("{name}: {}", cx.state_text(color, &state)),
        }]
    };
    lines.extend(attention(data, true, cx));
    lines
}

/// A `remote.state` event of an attached `remote connect`, in words; `None`
/// for a state without them.
pub(super) fn state_event(event: &Event, cx: &Ctx<'_>) -> Option<String> {
    let data = &event.data;
    let name = text(data, "host");
    let error = text(data, "error");
    let because = if error.is_empty() {
        String::new()
    } else {
        format!(": {}", error.trim_end_matches('.'))
    };
    let fix = text(data, "fix");
    let run = if fix.is_empty() {
        String::new()
    } else {
        format!(". Run {}.", fix.trim_end_matches('.'))
    };
    Some(match text(data, "state").as_str() {
        "connecting" => match data.get("attempt").and_then(Value::as_u64) {
            Some(attempt) => format!("connecting to {name}, attempt {attempt}"),
            None => format!("connecting to {name}"),
        },
        "connected" => format!("{} to {name}", cx.state_text("ready", "connected")),
        "reconnecting" => {
            let wait = data
                .get("retry_in_ms")
                .and_then(Value::as_u64)
                .map(|ms| format!(". Trying again in {}.", super::duration(ms)))
                .unwrap_or_default();
            format!(
                "{}{because}{wait}",
                cx.state_text("reconnecting", &format!("lost {name}"))
            )
        }
        "needs_auth" => format!(
            "{}{because}{run}",
            cx.state_text("needs_auth", &format!("{name} needs sign-in"))
        ),
        "needs_pairing" => format!(
            "{}{because}{run}",
            cx.state_text("needs_pairing", &format!("{name} needs pairing"))
        ),
        "failed" => format!(
            "{}{because}",
            cx.state_text("failed", &format!("connecting to {name} failed"))
        ),
        "stopped" => format!("disconnected from {name}"),
        _ => return None,
    })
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
    /// Files that did not sync, and the last one's message.
    file_errors: (u64, String),
    /// Received from a box, in a list that also has this machine's syncs.
    from_box: bool,
}

impl SyncRow {
    /// A sync this machine receives from a box: `remote ls`'s `syncs` and
    /// `remote sync`'s `remote`.
    fn remote(sync: &Value) -> Self {
        let errors = list(sync, "errors");
        Self {
            lane: text(sync, "lane"),
            unit: text(sync, "unit"),
            from: text(sync, "from"),
            to: text(sync, "to"),
            state: text(sync, "state"),
            error: text(sync, "error"),
            file_errors: (
                errors.len() as u64,
                errors.last().map(display_value).unwrap_or_default(),
            ),
            from_box: false,
        }
    }

    /// A sync of a lane running here, from `remote sync`'s `items`.
    fn local(item: &Value) -> Self {
        let local = &item["local"];
        let status = &local["status"];
        let error = text(local, "error");
        let errors = list(status, "errors");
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
            file_errors: (
                status
                    .get("error_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(errors.len() as u64),
                errors
                    .last()
                    .map(|issue| text(issue, "message"))
                    .unwrap_or_default(),
            ),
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
}

/// `LANE UNIT FROM -> TO STATE`.
fn sync_table(rows: &[SyncRow], cx: &Ctx<'_>) -> Vec<String> {
    let mut table_rows = vec![
        ["LANE", "UNIT", "FROM -> TO", "STATE"]
            .map(str::to_owned)
            .to_vec(),
    ];
    for row in rows {
        let (color, state) = row.state_words();
        table_rows.push(vec![
            if row.from_box {
                format!("{} (box)", row.lane)
            } else {
                row.lane.clone()
            },
            row.unit.clone(),
            format!("{} -> {}", row.from, or_dash(row.to.clone())),
            cx.state_text(color, &state),
        ]);
    }
    table(&table_rows, "")
}

/// A failed sync and the files that did not sync, one line each.
fn sync_problems(row: &SyncRow, cx: &Ctx<'_>) -> Vec<String> {
    let mut lines = Vec::new();
    let subject = format!("{}:{}", row.lane, row.unit);
    if !row.error.is_empty() {
        lines.push(cx.warning(&format!(
            "{subject}: syncing {} failed because {}",
            row.from, row.error
        )));
    }
    let (count, last) = &row.file_errors;
    if *count > 0 {
        let files = plural(usize::try_from(*count).unwrap_or(usize::MAX), "file");
        lines.push(cx.warning(&format!(
            "{subject}: {files} from {} did not sync. The last error: {last}",
            row.from
        )));
    }
    lines
}

/// `remote sync`: the synced folders of lanes running here, then those this
/// machine receives from boxes, marked `(box)`.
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
        rows.iter()
            .map(|row| {
                format!(
                    "sync {}:{} from_box={} {} -> {} state={}",
                    row.lane,
                    row.unit,
                    row.from_box,
                    row.from,
                    or_dash(row.to.clone()),
                    or_dash(row.state.clone())
                )
            })
            .collect()
    } else {
        sync_table(&rows, cx)
    };
    for row in &rows {
        lines.extend(sync_problems(row, cx));
    }
    lines
}
