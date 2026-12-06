//! Wording for daemon errors in the TUI. The daemon sends a code with data;
//! sentences and hints are written here, following the CLI's wording
//! (`devlanes-cli` `render/words.rs`) so both clients say the same thing.

use devlanes_proto::RpcError;
use serde_json::Value;

use crate::{api::ApiError, text};

/// Lines kept from a long stderr in the details pane: as many as the daemon
/// keeps of a failed unit's log.
pub const STDERR_TAIL: usize = 20;

/// An error ready to show: a one-line summary, further cleaned lines (stderr
/// for failed commands), the failed command and a hint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Worded {
    /// The daemon's code, when the error came from the daemon.
    pub code: Option<String>,
    pub summary: String,
    pub detail: Vec<String>,
    /// The helper command that failed; shown after `detail` because its
    /// output says more than its arguments.
    pub command: Option<String>,
    pub hint: Option<String>,
}

impl Worded {
    /// A local failure (opener, launcher, clipboard) with a plain message.
    pub fn local(message: &str) -> Self {
        let mut lines = text::clean_lines(message).into_iter();
        Self {
            code: None,
            summary: lines.next().unwrap_or_default(),
            detail: lines.collect(),
            command: None,
            hint: None,
        }
    }

    /// Summary and detail as one cleaned line, for the header.
    pub fn one_line(&self) -> String {
        let mut line = self.summary.clone();
        for detail in &self.detail {
            let detail = detail.trim();
            if !detail.is_empty() {
                line.push_str("; ");
                line.push_str(detail);
            }
        }
        text::clean(&line)
    }
}

/// Words any client-side API error; transport failures never show Debug text.
pub fn api(error: &ApiError) -> Worded {
    match error {
        ApiError::Rpc(error) => rpc(error),
        ApiError::Disconnected(message) => Worded {
            code: None,
            summary: "can't reach the daemon".into(),
            detail: text::clean_lines(message),
            command: None,
            hint: Some("devlanes daemon status".into()),
        },
        ApiError::Decode(message) => Worded {
            code: None,
            summary: "the daemon's reply didn't parse; daemon and TUI versions may differ".into(),
            detail: text::clean_lines(message),
            command: None,
            hint: Some("devlanes doctor".into()),
        },
        ApiError::Incompatible { peer } => Worded {
            code: None,
            summary: format!(
                "the daemon runs devlanes {} with another protocol than this TUI",
                text::clean(&peer.version)
            ),
            detail: Vec::new(),
            command: None,
            hint: Some("devlanes update".into()),
        },
    }
}

/// Cells a box name from the daemon takes in a sentence: the daemon's own
/// limit for one.
const NAME_MAX: usize = 63;

/// Cells a folder path from the daemon takes in a sentence, so a long one
/// cannot fill the dialog.
const FOLDER_MAX: usize = 260;

/// A string field, cleaned; empty when absent.
fn field(data: &Value, key: &str) -> String {
    match data.get(key) {
        Some(Value::String(value)) => text::clean(value),
        Some(Value::Null) | None => String::new(),
        Some(other) => text::clean(&other.to_string()),
    }
}

/// A field, `unknown` when absent.
fn known(data: &Value, key: &str) -> String {
    let value = field(data, key);
    if value.is_empty() {
        "unknown".into()
    } else {
        value
    }
}

/// `lane:unit`, or whichever part exists.
fn target(data: &Value) -> String {
    match (field(data, "lane"), field(data, "unit")) {
        (lane, unit) if !lane.is_empty() && !unit.is_empty() => format!("{lane}:{unit}"),
        (lane, unit) if unit.is_empty() => lane,
        (_, unit) => unit,
    }
}

/// Candidate list for `not_found` and `ambiguous`.
fn candidates(data: &Value) -> String {
    let names: Vec<String> = data
        .get("candidates")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|v| v.as_str().map_or_else(|| v.to_string(), text::clean))
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    }
}

/// `key=value` pairs, skipping fields every start error carries.
fn compact_fields(data: &Value) -> String {
    let Some(fields) = data.as_object() else {
        return text::clean(&data.to_string());
    };
    fields
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "lane" | "started" | "message"))
        .map(|(key, value)| match value {
            Value::String(value) => format!("{key}={}", text::clean(value)),
            other => format!("{key}={}", text::clean(&other.to_string())),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `logs` hint for errors that name a unit.
fn logs_hint(data: &Value) -> Option<String> {
    let found = target(data);
    (!field(data, "unit").is_empty()).then(|| format!("devlanes logs {found} --tail 200"))
}

/// `; GET /healthz (Host: 127.0.0.1:3000) answered 302` (`, expected 200` when a
/// status was set) from an http check's timeout data, as the CLI words it; `; last
/// answer 302` from daemons that send no `http_path`; empty when nothing answered.
fn last_answer(data: &Value) -> String {
    let Some(code) = data.get("last_status").and_then(Value::as_u64) else {
        return String::new();
    };
    let path = field(data, "http_path");
    let answer = if path.is_empty() {
        format!("; last answer {code}")
    } else {
        let host = field(data, "http_host");
        format!("; GET {path} (Host: {host}) answered {code}")
    };
    match data.get("expected_status").and_then(Value::as_u64) {
        Some(expected) => format!("{answer}, expected {expected}"),
        None => answer,
    }
}

/// The fix for an http check that timed out on a non-2xx answer without a
/// configured `status`, as the CLI words it.
fn status_hint(data: &Value) -> Option<String> {
    let code = data
        .get("last_status")
        .and_then(Value::as_u64)
        .filter(|code| !(200..300).contains(code))?;
    data.get("expected_status")
        .and_then(Value::as_u64)
        .is_none()
        .then(|| {
            format!(
                "use a `ready.http.path` that answers 2xx, set `ready.http.host` if the app routes by hostname, or set `ready.http.status: {code}`"
            )
        })
}

/// A failed helper command split into its parts. The daemon formats these as
/// "`<command>` failed (<status>): <stderr>"; structured fields win when present.
fn command_failure(data: &Value) -> Option<(String, String, String)> {
    let command = field(data, "command");
    if !command.is_empty() {
        let stderr = data
            .get("stderr")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        return Some((command, field(data, "status"), stderr));
    }
    let message = data.get("message").and_then(Value::as_str)?;
    let rest = message.trim_start().strip_prefix('`')?;
    let (command, rest) = rest.split_once("` failed (")?;
    let (status, stderr) = rest.split_once(')')?;
    let stderr = stderr.strip_prefix(':').unwrap_or(stderr);
    Some((
        text::clean(command),
        text::clean(status),
        stderr.trim().to_owned(),
    ))
}

/// Summary, stderr lines and the command of a failed helper command.
fn command_detail(
    what: &str,
    (command, status, stderr): (String, String, String),
) -> (String, Vec<String>, String) {
    // `exit status: 1` reads as `exit status 1`.
    let status = status.replacen(": ", " ", 1);
    let summary = if status.is_empty() {
        format!("{what} failed")
    } else {
        format!("{what} failed ({status})")
    };
    (summary, text::clean_lines(&stderr), command)
}

/// The `message` field split into a first line and the rest.
fn message_lines(data: &Value) -> (String, Vec<String>) {
    let lines = data
        .get("message")
        .and_then(Value::as_str)
        .map(text::clean_lines)
        .unwrap_or_default();
    let mut lines = lines.into_iter();
    (lines.next().unwrap_or_default(), lines.collect())
}

/// `devlanes.yaml is invalid at line 2, column 1: unknown field`, the CLI's
/// wording of `config_error` (`devlanes-cli` `render/words.rs`). Line 0
/// means the file could not be read, so it is left out.
fn config_invalid(data: &Value, message: &str) -> String {
    let file = field(data, "file");
    let path = field(data, "path");
    let file = match (file.is_empty(), path.is_empty()) {
        (false, _) => file,
        (true, false) => format!("devlanes.yaml in {path}"),
        (true, true) => "devlanes.yaml".into(),
    };
    let number = |key| data.get(key).and_then(Value::as_u64).filter(|n| *n > 0);
    match (number("line"), number("column")) {
        (Some(line), Some(column)) => {
            format!("{file} is invalid at line {line}, column {column}: {message}")
        }
        (Some(line), None) => format!("{file} is invalid at line {line}: {message}"),
        _ => format!("{file} is invalid: {message}"),
    }
}

/// Words a daemon error from its code and data.
pub fn rpc(error: &RpcError) -> Worded {
    let data = &error.data;
    let code = text::clean(&error.code);
    let reference = || {
        let value = field(data, "reference");
        if value.is_empty() {
            target(data)
        } else {
            value
        }
    };
    let (message, rest) = message_lines(data);
    let mut command = None;
    let (summary, detail, hint): (String, Vec<String>, Option<String>) = match code.as_str() {
        "compose_failed" | "docker_failed" => {
            let what = if code == "compose_failed" {
                "docker compose"
            } else {
                "docker"
            };
            match command_failure(data) {
                Some(parts) => {
                    let (summary, detail, failed) = command_detail(what, parts);
                    command = Some(failed);
                    (summary, detail, Some("devlanes infra status".into()))
                }
                None => (
                    if message.is_empty() {
                        format!("{what} failed")
                    } else {
                        format!("{what} failed: {message}")
                    },
                    rest,
                    Some("devlanes infra status".into()),
                ),
            }
        }
        "compose_unsupported" => (message, rest, Some("devlanes doctor".into())),
        "container_name_conflict" => (
            "another container already has this name".into(),
            text::clean_lines(&field_raw(data, "message")),
            None,
        ),
        "docker_unavailable" => (
            "Docker isn't running or can't be reached".into(),
            text::clean_lines(&field_raw(data, "message")),
            Some("devlanes doctor".into()),
        ),
        "not_found" => (
            match candidates(data) {
                list if list == "none" => format!("no lane or unit named {}", reference()),
                list => format!(
                    "no lane or unit named {}; close matches: {list}",
                    reference()
                ),
            },
            Vec::new(),
            Some("devlanes lane ls".into()),
        ),
        "ambiguous" => (
            format!(
                "{} matches more than one lane: {}",
                reference(),
                candidates(data)
            ),
            Vec::new(),
            None,
        ),
        "not_running" => (format!("{} is not running", target(data)), Vec::new(), None),
        // Start refuses a unit a previous daemon left running; stopping it is the way out.
        "unit_orphaned" => {
            command = Some(field(data, "command")).filter(|command| !command.is_empty());
            (
                format!(
                    "{} is already running as pid {}, started by an earlier daemon; x stops it",
                    target(data),
                    known(data, "pid")
                ),
                Vec::new(),
                None,
            )
        }
        "confirmation_required" => (
            "needs a confirmation the TUI can't give; run it from the CLI with --yes".into(),
            vec![compact_fields(data)],
            None,
        ),
        "terminal_required" => {
            command = Some(field(data, "command")).filter(|command| !command.is_empty());
            (
                match field(data, "task") {
                    task if !task.is_empty() => format!("{task} needs an interactive terminal"),
                    _ => "needs an interactive terminal".into(),
                },
                Vec::new(),
                None,
            )
        }
        "config_names_other_project" => (
            match field(data, "lane") {
                lane if lane.is_empty() => format!(
                    "the project file now names project {}",
                    known(data, "project")
                ),
                lane => format!(
                    "{lane}'s project file now names project {}",
                    known(data, "project")
                ),
            },
            Vec::new(),
            Some("devlanes lane gc --yes".into()),
        ),
        "project_name_taken" => (
            format!(
                "project {} is already used by {}; set another project: in this file",
                known(data, "project"),
                known(data, "other")
            ),
            Vec::new(),
            None,
        ),
        "duplicate_project_name" => (
            format!(
                "{} and {} both name project {}; change project: in one of them",
                known(data, "file"),
                known(data, "other"),
                known(data, "project")
            ),
            Vec::new(),
            None,
        ),
        // As `devlanes debug why` words it: the daemon gives up looking for
        // the holder after a while and says so with `holder_unknown`.
        "port_in_use" => (
            match field(data, "pid") {
                pid if !pid.is_empty() => {
                    format!("port {} is taken by pid {pid}", known(data, "port"))
                }
                _ if data.get("holder_unknown").and_then(Value::as_bool) == Some(true) => format!(
                    "port {} is taken; could not find out in time which process holds it",
                    known(data, "port")
                ),
                _ => format!("port {} is taken by another process", known(data, "port")),
            },
            Vec::new(),
            None,
        ),
        "port_in_use_by_lane" => (
            format!(
                "port {} is taken by {}:{}",
                known(data, "port"),
                known(data, "lane"),
                known(data, "unit")
            ),
            Vec::new(),
            None,
        ),
        "needs_env" => (
            "the daemon restarted and lost this lane's shell environment".into(),
            Vec::new(),
            Some(match field(data, "lane") {
                lane if lane.is_empty() => "devlanes lane resume".into(),
                lane => format!("devlanes start --lane {lane}"),
            }),
        ),
        "timeout" => (
            match target(data) {
                found if !found.is_empty() => format!("timed out waiting for {found}"),
                _ => "timed out".into(),
            },
            Vec::new(),
            None,
        ),
        "config_error" => (
            config_invalid(data, &message),
            rest,
            // `config check` reads project files only; doctor also checks the user config.
            Some(
                if known(data, "file").ends_with("/config.yaml") {
                    "devlanes doctor"
                } else {
                    "devlanes config check"
                }
                .into(),
            ),
        ),
        // A value of a file that loads did not evaluate here, such as an unset
        // `${{ env.X }}`: the file is valid, so no `config check`. 0.12.0
        // daemons send `lane_env_unresolved` for the lane env.
        "unresolved_value" | "lane_env_unresolved" => (
            format!(
                "{} has no value in {}: {message}",
                known(data, "path"),
                match field(data, "lane") {
                    lane if lane.is_empty() => "this lane".to_owned(),
                    lane => format!("lane {lane}"),
                }
            ),
            rest,
            None,
        ),
        "no_config" => (
            "no devlanes.yaml in this worktree".into(),
            Vec::new(),
            Some("devlanes config check".into()),
        ),
        "worktree_missing" => (
            format!("worktree {} is gone", known(data, "path")),
            Vec::new(),
            Some("devlanes lane gc".into()),
        ),
        "unassigned" => (
            "lane is unassigned".into(),
            Vec::new(),
            Some("devlanes lane gc".into()),
        ),
        "pool_exhausted" => (
            "no free port blocks left".into(),
            Vec::new(),
            Some("devlanes lane gc".into()),
        ),
        "units_required" => ("name at least one unit".into(), Vec::new(), None),
        "unit_failed" => (format!("{} failed", target(data)), rest, logs_hint(data)),
        "ready_timeout" => (
            format!("{} wasn't ready in time{}", target(data), last_answer(data)),
            rest,
            status_hint(data).or_else(|| logs_hint(data)),
        ),
        "task_timeout" => (devlanes_cli::task_timeout(data), rest, logs_hint(data)),
        "container_not_ready" => (
            format!(
                "container {} didn't pass its {} check in time{}",
                known(data, "container"),
                known(data, "check"),
                last_answer(data)
            ),
            Vec::new(),
            status_hint(data).or_else(|| Some("devlanes infra status".into())),
        ),
        "spawn_failed" => (
            format!("{} couldn't start: {message}", target(data)),
            rest,
            logs_hint(data),
        ),
        "git_failed" => (format!("git failed: {message}"), rest, None),
        "daemon_start_stalled" => {
            let waited = data.get("waited_s").and_then(Value::as_u64).unwrap_or(30);
            (
                match field(data, "step") {
                    step if step.is_empty() => {
                        format!("the daemon reported nothing for {waited}s after it was launched")
                    }
                    step => format!(
                        "the daemon has not finished starting: step \"{step}\" made no progress for {waited}s"
                    ),
                },
                Vec::new(),
                Some("devlanes daemon logs".into()),
            )
        }
        // A pairing that failed before the box had a name here (`p2p:` and
        // its key's start) or marked `pairing`: its text is about the box
        // the pairing code names and says what to do.
        "remote_failed"
            if data.get("pairing").and_then(Value::as_bool) == Some(true)
                || field(data, "host").starts_with("p2p:") =>
        {
            (message.replace('`', ""), rest, None)
        }
        // A name an earlier pairing holds: the daemon's text names the CLI's
        // forget and `--name`, so the TUI says it with `f`. With
        // `p2p_code_used` the box already spent the pairing code, so a new
        // one is needed. Forgetting closes this form and `n` opens an empty
        // one, so the name is said again.
        "box_name_taken" if field(data, "taken_by") == "p2p" && !field(data, "name").is_empty() => {
            let name = field(data, "name");
            let mut detail = rest;
            detail.push(format!(
                "If that was this box before its key changed, select {name} in the Boxes view \
                 and press f to forget it."
            ));
            if data.get("p2p_code_used").and_then(Value::as_bool) == Some(true) {
                detail.push(format!(
                    "Then press p in the box's Boxes view for a new pairing code, and pair again \
                     with the name {name}."
                ));
                detail
                    .push("Otherwise pair again with a new pairing code and another name.".into());
            } else {
                detail.push(format!(
                    "Then pair again with this pairing code and the name {name}."
                ));
                detail.push("Otherwise pair again with another name.".into());
            }
            (
                format!("the box name {name} is taken by another box paired peer to peer here"),
                detail,
                None,
            )
        }
        // Folders synced from an earlier box of the name, in `folder`: the
        // daemon's way out names `--name`, which is the Name row here. With
        // `p2p_code_used` the box spent the pairing code, so a new one is
        // needed first. A path may hold ". ", so the line is built from the
        // field, never cut out of the message.
        "box_name_taken"
            if field(data, "taken_by") == "synced_folder"
                && !field(data, "folder").is_empty()
                && !field(data, "name").is_empty() =>
        {
            let folder = format!(
                "folders synced from an earlier box named {} are in {}",
                text::clip(&field(data, "name"), NAME_MAX),
                text::clip(&field(data, "folder"), FOLDER_MAX)
            );
            let mut detail = rest;
            if data.get("p2p_code_used").and_then(Value::as_bool) == Some(true) {
                detail.push("The box used up the pairing code.".into());
                detail.push("Press p in the box's Boxes view for a new pairing code.".into());
                detail.push(
                    "Then move the folders, or pair with another name in the Name row.".into(),
                );
            } else {
                detail.push("Move the folders, or type another name in the Name row.".into());
            }
            (folder, detail, None)
        }
        // Pairing with a pairing code and boxes paired peer to peer: each
        // text says what to run, so none gets a hint.
        "bad_p2p_code"
        | "box_name_taken"
        | "box_name_ambiguous"
        | "box_pairing_missing"
        | "box_not_p2p"
            if !message.is_empty() =>
        {
            (message.replace('`', ""), rest, None)
        }
        // Some refusals of a pairing code leave it usable, and each says so.
        "pairing_refused" if !message.is_empty() => (message.replace('`', ""), rest, None),
        "not_supported_yet" => (
            match field(data, "feature") {
                feature if feature.is_empty() => "this is not supported yet".to_owned(),
                feature => format!("this devlanes does not support {feature} yet"),
            },
            Vec::new(),
            None,
        ),
        // A box name the daemon refused, in its words.
        "bad_request" if !field(data, "name").is_empty() => (
            format!(
                "{} cannot be a box name: {}",
                field(data, "name"),
                message.replace('`', "")
            ),
            rest,
            None,
        ),
        // A box's reasons mostly start with "the box", which the TUI names.
        "remote_failed" | "remote_needs_pairing" | "remote_needs_auth" => {
            let host = field(data, "host");
            // The daemon marks commands with backticks; the TUI has no code style.
            let message = message.replace('`', "");
            let reason = match message.strip_prefix("the box ") {
                Some(rest) => format!("{host} {rest}"),
                None if message.is_empty() => format!("cannot connect to {host}"),
                None => message.clone(),
            };
            let summary = match code.as_str() {
                "remote_needs_auth" => format!("{host} needs you to sign in again"),
                _ => reason.clone(),
            };
            let detail = if code == "remote_needs_auth" && !message.is_empty() {
                vec![message]
            } else {
                rest
            };
            (summary, detail, None)
        }
        "connections_off" => (
            if message.is_empty() {
                "this machine does not accept connections".into()
            } else {
                message
            },
            rest,
            Some(
                if data.get("invalid").and_then(Value::as_bool) == Some(true) {
                    "devlanes doctor"
                } else {
                    "devlanes config set remote.allow_connections true"
                }
                .into(),
            ),
        ),
        "pairing_paused" => (
            "pairing is paused after 5 wrong codes".into(),
            Vec::new(),
            None,
        ),
        "host_not_connected" => (
            format!("{} is not connected", known(data, "host")),
            Vec::new(),
            None,
        ),
        "box_command_missing" => (message, rest, None),
        "client_identity" => (
            format!(
                "cannot read or save this machine's client id in {}",
                known(data, "path")
            ),
            if message.is_empty() {
                Vec::new()
            } else {
                vec![message]
            },
            None,
        ),
        // The TUI revokes by id, so this is a pairing gone since the list was read.
        "client_not_found" => (
            "the client has no pairing here any more".to_owned(),
            Vec::new(),
            Some("devlanes daemon clients".into()),
        ),
        // `remote.use`: the daemon's message says what is wrong and what to do.
        "box_unknown" | "lane_not_on_box" | "local_lane_running" | "local_lane_unknown" => {
            let fallback = match code.as_str() {
                "box_unknown" => "this machine knows no box by that name",
                "lane_not_on_box" => "the box does not run that lane",
                "local_lane_running" => {
                    "the lane runs on this machine. Stop it first, then switch."
                }
                _ => "this machine has no such lane",
            };
            let summary = if message.is_empty() {
                fallback.to_owned()
            } else if let Some((head, _)) = message.split_once(". Then run devlanes remote use") {
                // The CLI's next step. Here `m` does it.
                format!("{head}. Then press m.")
            } else if let Some((head, _)) = message.split_once(", then run devlanes remote use") {
                // The same, as daemons before one sentence per command put it.
                format!("{head}, then press m.")
            } else {
                message
            };
            (summary, rest, None)
        }
        "unsupported" | "unsupported_method" => (
            format!(
                "the daemon is too old for {}; upgrade and restart it",
                known(data, "method")
            ),
            Vec::new(),
            None,
        ),
        _ => {
            let words = code.replace('_', " ");
            match (message.is_empty(), compact_fields(data)) {
                (false, _) => (format!("{words}: {message}"), rest, None),
                (true, fields) if fields.is_empty() => (words, Vec::new(), None),
                (true, fields) => (format!("{words}: {fields}"), Vec::new(), None),
            }
        }
    };
    Worded {
        code: Some(code),
        summary,
        detail,
        command,
        hint,
    }
}

/// A raw string field, empty when absent; cleaned later line by line.
fn field_raw(data: &Value, key: &str) -> String {
    data.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compose_failure_splits_command_status_and_stderr() {
        let error = RpcError::new(
            "compose_failed",
            json!({
                "message": "`docker compose -p acme -f /work/acme/compose.yaml up -d` failed (exit status: 1): \x1b[31mopen /work/acme/compose.yaml: no such file\x1b[0m\n\tretry later",
                "lane": "acme@1",
                "started": []
            }),
            1,
        );
        let worded = rpc(&error);
        assert_eq!(worded.summary, "docker compose failed (exit status 1)");
        assert_eq!(
            worded.detail,
            [
                "open /work/acme/compose.yaml: no such file",
                "    retry later"
            ]
        );
        assert_eq!(
            worded.command.as_deref(),
            Some("docker compose -p acme -f /work/acme/compose.yaml up -d")
        );
        assert_eq!(worded.code.as_deref(), Some("compose_failed"));
        assert_eq!(
            worded.one_line(),
            "docker compose failed (exit status 1); open /work/acme/compose.yaml: no such file; retry later"
        );
    }

    /// A port's holder by pid, a lookup the daemon gave up, or no holder
    /// found: a given-up lookup never reads as "another process".
    #[test]
    fn a_taken_port_says_whether_its_holder_is_known() {
        for (data, said) in [
            (
                json!({"port": 3000, "pid": 812}),
                "port 3000 is taken by pid 812",
            ),
            (
                json!({"port": 3000, "pid": null, "holder_unknown": true}),
                "port 3000 is taken; could not find out in time which process holds it",
            ),
            (
                json!({"port": 3000, "pid": null}),
                "port 3000 is taken by another process",
            ),
        ] {
            let worded = rpc(&RpcError::new("port_in_use", data, 1));
            assert_eq!(worded.summary, said);
        }
    }

    /// An http check that saw a non-2xx answer without `status` set says what it
    /// requested, which code came back and how to fix it; a configured status keeps
    /// the logs hint, and data without `http_path` (older daemons) names the code alone.
    #[test]
    fn ready_timeout_names_the_last_http_answer() {
        let base = json!({"lane": "acme@0", "unit": "web", "check": "http"});
        let mut redirected = base.clone();
        redirected["http_path"] = json!("/login");
        redirected["http_host"] = json!("127.0.0.1:3000");
        redirected["last_status"] = json!(302);
        redirected["expected_status"] = Value::Null;
        let worded = rpc(&RpcError::new("ready_timeout", redirected, 1));
        assert_eq!(
            worded.summary,
            "acme@0:web wasn't ready in time; GET /login (Host: 127.0.0.1:3000) answered 302"
        );
        assert_eq!(
            worded.hint.as_deref(),
            Some(
                "use a `ready.http.path` that answers 2xx, set `ready.http.host` if the app routes by hostname, or set `ready.http.status: 302`"
            )
        );
        let mut expected = base.clone();
        expected["last_status"] = json!(404);
        expected["expected_status"] = json!(200);
        let worded = rpc(&RpcError::new("ready_timeout", expected, 1));
        assert_eq!(
            worded.summary,
            "acme@0:web wasn't ready in time; last answer 404, expected 200"
        );
        assert_eq!(
            worded.hint.as_deref(),
            Some("devlanes logs acme@0:web --tail 200")
        );
        let worded = rpc(&RpcError::new("ready_timeout", base, 1));
        assert_eq!(worded.summary, "acme@0:web wasn't ready in time");
    }

    /// A container's http check names its last answer like a service's, and a
    /// user config error points at doctor, which checks that file.
    #[test]
    fn container_timeouts_and_user_config_errors_have_their_fix() {
        let data = json!({"container": "minio", "check": "http", "last_status": 403, "expected_status": null});
        let worded = rpc(&RpcError::new("container_not_ready", data, 1));
        assert_eq!(
            worded.summary,
            "container minio didn't pass its http check in time; last answer 403"
        );
        assert_eq!(
            worded.hint.as_deref(),
            Some(
                "use a `ready.http.path` that answers 2xx, set `ready.http.host` if the app routes by hostname, or set `ready.http.status: 403`"
            )
        );
        let user = json!({"message": "tui.theme: unknown variant", "file": "/home/acme/.devlanes/config.yaml", "line": 4, "column": 10});
        let worded = rpc(&RpcError::new("config_error", user, 1));
        assert_eq!(worded.hint.as_deref(), Some("devlanes doctor"));
    }

    #[test]
    fn unknown_codes_use_message_or_fields_without_debug_text() {
        let worded = rpc(&RpcError::new(
            "state_error",
            json!({"message": "disk full"}),
            1,
        ));
        assert_eq!(worded.summary, "state error: disk full");
        let worded = rpc(&RpcError::new(
            "bad_thing",
            json!({"port": 80, "lane": "acme@0"}),
            1,
        ));
        assert_eq!(worded.summary, "bad thing: port=80");
        let worded = api(&ApiError::Disconnected("client I/O: broken pipe".into()));
        assert_eq!(worded.summary, "can't reach the daemon");
        assert_eq!(worded.detail, ["client I/O: broken pipe"]);
    }

    /// A stalled start reads as the CLI words it, from the client error, and
    /// points at the daemon log.
    #[test]
    fn stalled_starts_name_the_step_and_the_log() {
        let log = std::path::PathBuf::from("/home/acme/.devlanes/logs/daemon.log");
        let stalled = |step: Option<&str>| {
            api(&ApiError::from(devlanes_client::Error::StartupStalled {
                step: step.map(str::to_owned),
                log: log.clone(),
            }))
        };
        let worded = stalled(Some("proxy"));
        assert_eq!(
            worded.summary,
            "the daemon has not finished starting: step \"proxy\" made no progress for 30s"
        );
        assert_eq!(worded.hint.as_deref(), Some("devlanes daemon logs"));
        assert_eq!(
            stalled(None).summary,
            "the daemon reported nothing for 30s after it was launched"
        );
    }

    /// A box's reasons name the box instead of saying "the box", lose the
    /// daemon's backticks, and a turned-off pairing says how to turn it on.
    #[test]
    fn remote_errors_name_the_box() {
        let worded = rpc(&RpcError::new(
            "remote_failed",
            json!({"host": "hetzner", "message": "the box does not accept connections. Set remote.allow_connections to true there"}),
            4,
        ));
        assert_eq!(
            worded.summary,
            "hetzner does not accept connections. Set remote.allow_connections to true there"
        );
        let worded = rpc(&RpcError::new(
            "remote_needs_pairing",
            json!({"host": "hetzner", "message": "the short pairing code is wrong, expired or already used. Get a new one with `devlanes daemon pair --short` on the box"}),
            4,
        ));
        assert!(!worded.summary.contains('`'), "{}", worded.summary);
        let worded = rpc(&RpcError::new(
            "remote_needs_auth",
            json!({"host": "gpu", "message": "ssh to gpu failed (255): Permission denied (publickey)."}),
            4,
        ));
        assert_eq!(worded.summary, "gpu needs you to sign in again");
        assert_eq!(
            worded.detail,
            ["ssh to gpu failed (255): Permission denied (publickey)."]
        );
        let worded = rpc(&RpcError::new(
            "connections_off",
            json!({"message": "this machine does not accept connections because remote.allow_connections is false", "invalid": false}),
            4,
        ));
        assert_eq!(
            worded.hint.as_deref(),
            Some("devlanes config set remote.allow_connections true")
        );
    }

    /// Refusals of a pairing with a pairing code keep the daemon's words,
    /// which say what to do, with no hint and no backticks; a name the
    /// daemon refused is named.
    #[test]
    fn p2p_code_errors_keep_the_daemons_words() {
        let worded = |code: &str, data| rpc(&RpcError::new(code, data, 2));
        let bad = worded(
            "bad_p2p_code",
            json!({"message": "the pairing code is damaged; copy it again from `devlanes daemon pair` on the box"}),
        );
        assert_eq!(
            bad.summary,
            "the pairing code is damaged; copy it again from devlanes daemon pair on the box"
        );
        assert_eq!(bad.hint, None);
        let taken = worded(
            "box_name_taken",
            json!({"name": "acme", "taken_by": "user_config",
                   "message": "acme is a box in remote.boxes already; pass another name"}),
        );
        assert_eq!(
            taken.summary,
            "acme is a box in remote.boxes already; pass another name"
        );
        // Held by an earlier pairing: the TUI's way out follows.
        let held = worded(
            "box_name_taken",
            json!({"name": "acme", "taken_by": "p2p",
                   "message": "the box name acme is taken by another box paired peer to peer here. If that was this box before its key changed, run `devlanes remote disconnect acme --forget` and pair again with this pairing code. Otherwise choose another name with `--name`."}),
        );
        assert_eq!(
            held.summary,
            "the box name acme is taken by another box paired peer to peer here"
        );
        assert_eq!(
            held.detail,
            [
                "If that was this box before its key changed, select acme in the Boxes view and \
                 press f to forget it.",
                "Then pair again with this pairing code and the name acme.",
                "Otherwise pair again with another name.",
            ]
        );
        // Taken after the box used the pairing code: a new one is needed.
        let spent = worded(
            "box_name_taken",
            json!({"name": "acme", "taken_by": "p2p", "p2p_code_used": true,
                   "message": "the box name acme is taken by another box paired peer to peer here"}),
        );
        assert_eq!(
            spent.detail[1..],
            [
                "Then press p in the box's Boxes view for a new pairing code, and pair again \
                 with the name acme.",
                "Otherwise pair again with a new pairing code and another name.",
            ]
        );
        // Folders of an earlier box hold the name: the line names the folder
        // from `folder`, whole even with ". " in the path, and the way out is
        // the Name row, not `--name`.
        let folders = worded(
            "box_name_taken",
            json!({"name": "acme", "taken_by": "synced_folder",
                   "folder": "/home/j. doe/.devlanes/sync/acme",
                   "message": "folders synced from an earlier box named acme are in /home/j. doe/.devlanes/sync/acme. Move them, or choose another name with `--name`."}),
        );
        assert_eq!(
            folders.summary,
            "folders synced from an earlier box named acme are in /home/j. doe/.devlanes/sync/acme"
        );
        assert_eq!(
            folders.detail,
            ["Move the folders, or type another name in the Name row."]
        );
        // Without `folder`, from a daemon before it, the message stays whole.
        let whole = "folders synced from an earlier box named acme are in /home/j. doe/.devlanes/sync/acme. Move them, or choose another name with --name.";
        let unnamed = worded(
            "box_name_taken",
            json!({"name": "acme", "taken_by": "synced_folder", "message": whole}),
        );
        assert_eq!(unnamed.summary, whole);
        let spent_folders = worded(
            "box_name_taken",
            json!({"name": "acme", "taken_by": "synced_folder", "p2p_code_used": true,
                   "folder": "/home/me/.devlanes/sync/acme",
                   "message": "folders synced from an earlier box named acme are in /home/me/.devlanes/sync/acme. This machine kept no pairing, and the box used up the pairing code. Get a new pairing code with `devlanes daemon pair` on the box. Then move the folders, or choose another name with `--name`."}),
        );
        assert_eq!(
            spent_folders.detail,
            [
                "The box used up the pairing code.",
                "Press p in the box's Boxes view for a new pairing code.",
                "Then move the folders, or pair with another name in the Name row.",
            ]
        );
        for (feature, said) in [
            (
                "peer-to-peer pairing",
                "this devlanes does not support peer-to-peer pairing yet",
            ),
            (
                "peer-to-peer boxes",
                "this devlanes does not support peer-to-peer boxes yet",
            ),
        ] {
            let worded = worded("not_supported_yet", json!({"feature": feature}));
            assert_eq!(worded.summary, said);
        }
        let refused = worded(
            "bad_request",
            json!({"name": "dlp1x", "message": "a box name cannot start with dlp1"}),
        );
        assert_eq!(
            refused.summary,
            "dlp1x cannot be a box name: a box name cannot start with dlp1"
        );
    }

    #[test]
    fn one_line_collapses_detail() {
        let worded = Worded::local("could not open\nsecond line");
        assert_eq!(worded.one_line(), "could not open; second line");
    }
}
