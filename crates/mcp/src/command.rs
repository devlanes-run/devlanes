//! The command line a tool call names: parsed with the CLI's own parser,
//! checked against the tool, and completed with the flags a call needs.

use std::time::Duration;

use devlanes_cli::{
    Cli, Command, ConfigCommand, DaemonCommand, DebugCommand, LaneCommand, RemoteCommand,
    clap::Parser, clap::error::ErrorKind,
};

/// A command line ready to run.
pub struct Call {
    /// What clap parsed.
    pub cli: Cli,
    /// The subcommand path, such as `lane clean`; `status` for a bare `devlanes`.
    pub path: String,
    /// The arguments to run, without the program name.
    pub args: Vec<String>,
}

/// Why a command line does not run.
pub enum Rejected {
    /// `--help` or `--version`: the text clap prints, not an error.
    Help(String),
    /// Anything else, with the text to show.
    Error(String),
}

/// Which commands a call may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    /// Any command.
    Any,
    /// Only commands that change nothing: every tool of a server started
    /// with `--read-only`.
    ReadOnly,
}

impl Call {
    /// Parses `args` as `devlanes ARGS` for a call that may run `tool`'s
    /// commands. `--output` and `--json` are dropped first, since every call
    /// runs with `--output agent`.
    pub fn parse(args: &[String], tool: Tool) -> Result<Self, Rejected> {
        let args = without_output_flags(args);
        let cli = Cli::try_parse_from(std::iter::once("devlanes".to_owned()).chain(args.clone()))
            .map_err(|error| match error.kind() {
            ErrorKind::DisplayHelp
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            | ErrorKind::DisplayVersion => Rejected::Help(error.render().to_string()),
            _ => Rejected::Error(devlanes_cli::usage_error(
                &error.render().to_string(),
                &args,
            )),
        })?;
        let path = path_of(&args);
        if tool == Tool::ReadOnly && !cli.command.as_ref().is_none_or(Command::is_read_only) {
            return Err(Rejected::Error(format!(
                "devlanes {path} is not allowed while devlanes mcp runs with --read-only, so ask \
                 the user to run it"
            )));
        }
        if let Some(reason) = cli.terminal_only() {
            return Err(Rejected::Error(format!(
                "devlanes {path} does not run here: {reason}"
            )));
        }
        let call = Self { cli, path, args };
        // `with -- devlanes ...` and `debug bundle -- ...` run another devlanes
        // command line, which needs a terminal just as much.
        if let Some((_, inner)) = call.nested()
            && let Some(reason) = inner.cli.terminal_only()
        {
            return Err(Rejected::Error(format!(
                "devlanes {} does not run here: {reason}",
                inner.path
            )));
        }
        Ok(call)
    }

    /// Whether this is `logs` with a query an agent narrows its reading with
    /// (`--around`, `--grep`, `--cursor`, `--since`, `--head`, `--level`,
    /// `--follow`), rather than a plain read of the latest lines.
    pub fn log_query(&self) -> bool {
        matches!(
            &self.cli.command,
            Some(Command::Logs(args)) if args.follow
                || args.head.is_some()
                || [&args.around, &args.grep, &args.cursor, &args.since, &args.level]
                    .iter()
                    .any(|value| value.is_some())
        )
    }

    /// The arguments with `--timeout` set to `timeout` in whole seconds, at
    /// least 1, in place of any the line has.
    pub fn with_timeout(&self, timeout: Duration) -> Vec<String> {
        let end = self.end();
        let mut args = Vec::with_capacity(self.args.len() + 2);
        let mut flags = self.args[..end].iter();
        while let Some(arg) = flags.next() {
            if arg == "--timeout" {
                flags.next();
            } else if !arg.starts_with("--timeout=") {
                args.push(arg.clone());
            }
        }
        args.extend([
            "--timeout".to_owned(),
            format!("{}s", timeout.as_secs().max(1)),
        ]);
        args.extend(self.args[end..].iter().cloned());
        args
    }

    /// Whether the command blocks until units are ready (`start`, `restart`,
    /// `reload`, `wait`, `with`, `lane resume`, `lane new --start`).
    pub fn blocks(&self) -> bool {
        matches!(
            &self.cli.command,
            Some(
                Command::Start(_)
                    | Command::Restart(_)
                    | Command::Reload(_)
                    | Command::Wait { .. }
                    | Command::With(_)
                    | Command::Lane {
                        command: LaneCommand::Resume { .. } | LaneCommand::New { start: true, .. }
                    }
            )
        )
    }

    /// Whether the command, run with a JSON copy, streams its start's events
    /// into it ([`Command::streams_start_events`]). Its `lane.phase` events
    /// are the call's progress, and none of its events are the call's data.
    pub fn starts(&self) -> bool {
        self.cli
            .command
            .as_ref()
            .is_some_and(Command::streams_start_events)
    }

    /// Adds `--timeout` to a blocking command that has none, so it returns
    /// before the host gives up on the call. Returns the timeout in effect.
    pub fn limit(&mut self, default: Duration) -> Option<Duration> {
        if !self.blocks() {
            return self.cli.timeout;
        }
        if self.cli.timeout.is_none() {
            self.add(&["--timeout", &format!("{}s", default.as_secs())]);
            self.cli.timeout = Some(default);
        }
        self.cli.timeout
    }

    /// Adds `--lane REF` unless the command line names a lane already.
    pub fn default_lane(&mut self, lane: &str) {
        if self.cli.lane.is_none() {
            self.add(&["--lane", lane]);
            self.cli.lane = Some(lane.to_owned());
        }
    }

    /// Adds `--yes` (or the flag a refusal named) unless it is there. For
    /// `debug bundle -- ARGS` and `with -- devlanes ARGS` it goes to ARGS,
    /// which is the command that asks.
    pub fn confirm(&mut self, flag: &str) {
        if let Some((start, mut inner)) = self.nested() {
            inner.confirm(flag);
            self.args.splice(start.., inner.args);
            return;
        }
        if flag == "--yes" {
            if self.cli.yes {
                return;
            }
            self.cli.yes = true;
        }
        let end = self.end();
        if !self.args[..end].iter().any(|arg| arg == flag) {
            self.add(&[flag]);
        }
    }

    /// Flags go before a `--`, after which they would reach the wrapped command.
    fn add(&mut self, flags: &[&str]) {
        let end = self.end();
        self.args
            .splice(end..end, flags.iter().map(|flag| (*flag).to_owned()));
    }

    /// The arguments as shown to the user and the client, with
    /// `<pairing-code>` for the box of `remote connect`, `remote disconnect`
    /// or `remote use` when it is a pairing code and nothing else: a secret,
    /// and too long to read in a question. Every other argument, of these
    /// commands and of all others, stays whole, so a question never hides a
    /// lane, a program or a file behind the word.
    pub fn shown_args(&self) -> Vec<&str> {
        let p2p_code = self
            .p2p_code_host()
            .filter(|host| devlanes_proto::remote::is_p2p_code_text(devlanes_cli::pasted(host)));
        self.args
            .iter()
            .map(|arg| match p2p_code {
                Some(host) if arg == host => "<pairing-code>",
                _ => arg.as_str(),
            })
            .collect()
    }

    /// The box `remote disconnect` without `--forget` names, `Some(None)`
    /// for every box. Disconnecting a throwaway box forgets it, which the
    /// question says ([`throwaway_note`]).
    pub fn disconnect_host(&self) -> Option<Option<&str>> {
        match self.cli.command.as_ref()? {
            Command::Remote {
                command:
                    RemoteCommand::Disconnect {
                        host,
                        forget: false,
                    },
            } => Some(host.as_deref()),
            _ => None,
        }
    }

    /// The box positional of `remote connect`, `remote disconnect` and
    /// `remote use`, the only arguments that may be a pairing code.
    fn p2p_code_host(&self) -> Option<&str> {
        match self.cli.command.as_ref()? {
            Command::Remote { command } => match command {
                RemoteCommand::Connect { host, .. } => Some(host),
                RemoteCommand::Disconnect { host, .. } | RemoteCommand::Use { host, .. } => {
                    host.as_deref()
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// [`Call::shown_args`] as one line.
    pub fn shown(&self) -> String {
        self.shown_args().join(" ")
    }

    /// The index of the first `--`, or the length.
    fn end(&self) -> usize {
        self.args
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(self.args.len())
    }

    /// The devlanes command line this one runs, as `debug bundle -- ARGS` and
    /// `with -- devlanes ARGS` do, with the index of its first argument in
    /// [`Call::args`]. `None` for other commands and for lines that do not parse.
    fn nested(&self) -> Option<(usize, Call)> {
        let start = match self.cli.command.as_ref()? {
            Command::Debug {
                command: DebugCommand::Bundle { args, .. },
            } if !args.is_empty() => self.end() + 1,
            Command::With(with) => {
                let program = std::path::Path::new(with.command.first()?).file_stem()?;
                if !program.eq_ignore_ascii_case("devlanes") {
                    return None;
                }
                self.end() + 2
            }
            _ => return None,
        };
        let args = self.args.get(start..)?.to_vec();
        let cli =
            Cli::try_parse_from(std::iter::once("devlanes".to_owned()).chain(args.clone())).ok()?;
        Some((
            start,
            Call {
                cli,
                path: path_of(&args),
                args,
            },
        ))
    }

    /// The question to ask the user before running this command, or `None` when
    /// it needs no consent or already has `--yes`.
    pub fn consent(&self) -> Option<String> {
        if let Some((_, inner)) = self.nested() {
            return inner.consent();
        }
        if self.cli.yes {
            return None;
        }
        let question = match self.cli.command.as_ref()? {
            Command::Lane {
                command:
                    LaneCommand::Clean {
                        lane,
                        dry_run: false,
                    },
            } => match lane.as_deref().or(self.cli.lane.as_deref()) {
                Some(lane) => format!(
                    "Clean lane {lane}? This stops it, runs its clean tasks and teardown, and \
                     deletes its data and logs."
                ),
                None => "Clean this worktree's lane? This stops it, runs its clean tasks and \
                         teardown, and deletes its data and logs."
                    .into(),
            },
            Command::Lane {
                command: LaneCommand::Gc,
            } => "Clean every lane whose worktree or project file is gone, with its data?".into(),
            Command::Daemon { command } => match command {
                DaemonCommand::Pair { short: true, .. } => "Print a one-time short pairing code \
                     that lets another machine connect to this one over SSH or through a command?"
                    .into(),
                DaemonCommand::Pair { .. } => "Print a one-time pairing code that lets another \
                     machine connect to this one? While it is valid, for up to 10 minutes, this \
                     machine takes pairing requests from any machine that reaches it."
                    .into(),
                DaemonCommand::Stop => "Stop the daemon and every process it manages?".into(),
                DaemonCommand::Restart => {
                    "Restart the daemon? Running services stop and start again.".into()
                }
                DaemonCommand::ResetState => "Stop everything and empty the state database? \
                     Lanes get new numbers and ports."
                    .into(),
                DaemonCommand::Revoke { client } => {
                    format!("Disconnect {client} and delete its pairing?")
                }
                _ => return None,
            },
            Command::Remote { command } => match command {
                // The pairing code is a secret, and too long to read in a
                // question. The box it names is shown by its key's start, in
                // the `p2p:` form `remote ls` lists it by, and its first
                // address: hex digits and an IP address, so nothing from the
                // code reads as words.
                RemoteCommand::Connect { host, .. }
                    if devlanes_proto::remote::is_p2p_code_text(devlanes_cli::pasted(host)) =>
                {
                    match devlanes_proto::remote::p2p_code_box(devlanes_cli::pasted(host)) {
                        Some((label, Some(address))) => format!(
                            "Pair with the box {label} at {address} and mirror its lanes here?"
                        ),
                        Some((label, None)) => {
                            format!("Pair with the box {label} and mirror its lanes here?")
                        }
                        None => "Pair with the box in this pairing code and mirror its lanes here?"
                            .into(),
                    }
                }
                RemoteCommand::Connect { host, .. } => {
                    format!("Connect to {host} and mirror its lanes here?")
                }
                RemoteCommand::Disconnect {
                    host: Some(host),
                    forget: true,
                } => format!(
                    "Disconnect from {} and forget its pairing? Connecting it again needs a new \
                     pairing code from the box.",
                    shown_host(host)
                ),
                RemoteCommand::Disconnect { host, .. } => match host {
                    Some(host) => format!("Disconnect from {}?", shown_host(host)),
                    None => "Disconnect from every box?".into(),
                },
                _ => return None,
            },
            Command::Doctor(args) if args.p2p => "Check this network for direct peer-to-peer \
                 connections? This contacts the relays in remote.relays and, with port mapping \
                 on, asks the router to open a port, and creates this machine's peer-to-peer key \
                 the first time."
                .into(),
            Command::Config {
                command: ConfigCommand::Set { key, value },
            } if key.starts_with("remote.") => {
                format!("Set {key} to {value} in the user config?")
            }
            Command::Config {
                command: ConfigCommand::Unset { key },
            } if key.starts_with("remote.") => {
                format!("Remove {key} from the user config?")
            }
            _ => return None,
        };
        Some(question)
    }

    /// The `lane clean --dry-run` arguments for this `lane clean`, whose agent
    /// output shows the user what a clean removes.
    pub fn clean_plan(&self) -> Option<Vec<String>> {
        if let Some((_, inner)) = self.nested() {
            return inner.clean_plan();
        }
        let Some(Command::Lane {
            command: LaneCommand::Clean { dry_run: false, .. },
        }) = &self.cli.command
        else {
            return None;
        };
        let mut plan = self.args.clone();
        plan.push("--dry-run".into());
        Some(plan)
    }
}

/// A box name for a question to the user, `<pairing-code>` when it is a
/// pairing code and nothing else.
fn shown_host(host: &str) -> &str {
    if devlanes_proto::remote::is_p2p_code_text(devlanes_cli::pasted(host)) {
        "<pairing-code>"
    } else {
        host
    }
}

/// What the consent question for `remote disconnect` adds when a box it
/// affects is a throwaway one, read from `list`, the `remote ls --json`
/// answer: disconnecting forgets such a box and deletes its synced folders.
/// `host` is the box named, `None` for every box.
pub fn throwaway_note(list: &serde_json::Value, host: Option<&str>) -> Option<String> {
    let throwaway: Vec<&str> = list
        .get("items")?
        .as_array()?
        .iter()
        .filter(|item| item.get("ephemeral").and_then(serde_json::Value::as_bool) == Some(true))
        .filter_map(|item| item.get("host").and_then(serde_json::Value::as_str))
        .filter(|name| host.is_none_or(|host| host == *name))
        .collect();
    match (host, throwaway.as_slice()) {
        (_, []) => None,
        (Some(host), _) => Some(format!(
            "{host} is a throwaway box, so this machine forgets it and deletes the folders \
             synced from it."
        )),
        (None, names) => Some(format!(
            "Throwaway boxes are forgotten and the folders synced from them are deleted: {}.",
            names.join(", ")
        )),
    }
}

/// What the consent question for `remote disconnect` adds when the list of
/// boxes cannot be read, so the question never leaves out that folders may
/// be deleted. `host` is the box named, `None` for every box.
pub fn throwaway_unknown(host: Option<&str>) -> &'static str {
    match host {
        Some(_) => {
            "If it is a throwaway box, this machine forgets it and deletes the folders synced \
             from it."
        }
        None => {
            "If any of them is a throwaway box, this machine forgets it and deletes the folders \
             synced from it."
        }
    }
}

/// The subcommand path of `args`, such as `lane clean`; `status` for none.
fn path_of(args: &[String]) -> String {
    let path = devlanes_cli::command_path(args);
    if path.is_empty() {
        "status".to_owned()
    } else {
        path.join(" ")
    }
}

/// `args` without `--output MODE`, `--output=MODE` and `--json` before a `--`.
fn without_output_flags(args: &[String]) -> Vec<String> {
    let mut kept = Vec::with_capacity(args.len());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => {
                kept.push(arg.clone());
                kept.extend(args.cloned());
                break;
            }
            "--json" => {}
            "--output" => {
                args.next();
            }
            _ if arg.starts_with("--output=") => {}
            _ => kept.push(arg.clone()),
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `args` as owned strings.
    fn args(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    /// Parses or panics with the rejection.
    fn call(line: &[&str]) -> Call {
        match Call::parse(&args(line), Tool::Any) {
            Ok(call) => call,
            Err(Rejected::Help(text) | Rejected::Error(text)) => panic!("{line:?}: {text}"),
        }
    }

    /// The output mode is the server's; flags after `--` belong to the command.
    #[test]
    fn output_flags_are_dropped() {
        assert_eq!(
            call(&["--json", "status", "--output", "plain"]).args,
            args(&["status"])
        );
        assert_eq!(
            call(&["exec", "--name", "x", "--", "tool", "--json"]).args,
            args(&["exec", "--name", "x", "--", "tool", "--json"])
        );
    }

    /// Blocking commands get the host's timeout before a `--`, unless they set one.
    #[test]
    fn blocking_commands_get_a_timeout() {
        let mut start = call(&["start", "api"]);
        assert_eq!(
            start.limit(Duration::from_secs(25)),
            Some(Duration::from_secs(25))
        );
        assert_eq!(start.args, args(&["start", "api", "--timeout", "25s"]));
        let mut with = call(&["with", "--", "pnpm", "test"]);
        with.limit(Duration::from_secs(50));
        assert_eq!(
            with.args,
            args(&["with", "--timeout", "50s", "--", "pnpm", "test"])
        );
        let mut own = call(&["wait", "api", "--timeout", "5s"]);
        assert_eq!(
            own.limit(Duration::from_secs(25)),
            Some(Duration::from_secs(5))
        );
        assert_eq!(own.args, args(&["wait", "api", "--timeout", "5s"]));
        let mut status = call(&["status"]);
        assert_eq!(status.limit(Duration::from_secs(25)), None);
        assert_eq!(status.args, args(&["status"]));
    }

    /// A second run gets a new `--timeout` in place of the first's, in either
    /// spelling, before a `--`.
    #[test]
    fn a_rerun_gets_the_time_left() {
        let mut start = call(&["start", "api"]);
        start.limit(Duration::from_secs(50));
        assert_eq!(
            start.with_timeout(Duration::from_millis(41_700)),
            args(&["start", "api", "--timeout", "41s"])
        );
        let with = call(&[
            "with",
            "--timeout=30s",
            "--",
            "devlanes",
            "start",
            "--timeout",
            "9s",
        ]);
        assert_eq!(
            with.with_timeout(Duration::ZERO),
            args(&[
                "with",
                "--timeout",
                "1s",
                "--",
                "devlanes",
                "start",
                "--timeout",
                "9s"
            ])
        );
    }

    /// A devlanes command line that `with` or `debug bundle` runs is refused
    /// when it needs a terminal, as it would be on its own.
    #[test]
    fn nested_terminal_commands_are_refused() {
        for line in [
            &["with", "--", "devlanes", "ui"][..],
            &["with", "--", "devlanes", "logs", "api", "-f"],
            &["debug", "bundle", "--", "attach", "api"],
        ] {
            match Call::parse(&args(line), Tool::Any) {
                Err(Rejected::Error(text)) => assert!(text.contains("does not run here"), "{text}"),
                _ => panic!("{line:?} was not refused"),
            }
        }
        assert!(Call::parse(&args(&["with", "--", "devlanes", "status"]), Tool::Any).is_ok());
    }

    /// Terminal-only commands and write commands on the read tool are refused
    /// with what to do instead; `--help` is text, not an error.
    #[test]
    fn refusals() {
        let refused = |line: &[&str], tool| match Call::parse(&args(line), tool) {
            Err(Rejected::Error(text)) => text,
            _ => panic!("{line:?} was not refused"),
        };
        assert!(refused(&["ui"], Tool::Any).contains("TUI"));
        assert!(refused(&["logs", "api", "-f"], Tool::Any).contains("--timeout"));
        assert!(refused(&["env", "shell"], Tool::Any).contains("env show"));
        // Under --read-only the user runs it.
        for line in [
            &["stop"][..],
            &["exec", "--name", "x", "--", "y"],
            &["doctor", "--p2p"],
        ] {
            let read_only = refused(line, Tool::ReadOnly);
            assert!(read_only.contains("ask the user"), "{read_only}");
        }
        assert!(refused(&["nope"], Tool::Any).contains("nope"));
        assert!(Call::parse(&args(&["status"]), Tool::ReadOnly).is_ok());
        assert!(Call::parse(&args(&[]), Tool::ReadOnly).is_ok_and(|call| call.path == "status"));
        assert!(matches!(
            Call::parse(&args(&["logs", "--help"]), Tool::ReadOnly),
            Err(Rejected::Help(text)) if text.contains("--cursor")
        ));
    }

    /// Disconnecting a throwaway box deletes its synced folders, so the
    /// question names the throwaway boxes it affects, from `remote ls`.
    /// `--forget` asks its own question.
    #[test]
    fn a_disconnect_question_names_the_throwaway_boxes() {
        let listed = serde_json::json!({"items": [
            {"host": "preview", "ephemeral": true},
            {"host": "my-vps"},
        ]});
        assert_eq!(
            call(&["remote", "disconnect", "preview"]).disconnect_host(),
            Some(Some("preview"))
        );
        assert_eq!(
            call(&["remote", "disconnect"]).disconnect_host(),
            Some(None)
        );
        assert_eq!(
            call(&["remote", "disconnect", "preview", "--forget"]).disconnect_host(),
            None
        );
        assert_eq!(
            throwaway_note(&listed, Some("preview")).as_deref(),
            Some(
                "preview is a throwaway box, so this machine forgets it and deletes the folders \
                 synced from it."
            )
        );
        assert_eq!(throwaway_note(&listed, Some("my-vps")), None);
        assert_eq!(
            throwaway_note(&listed, None).as_deref(),
            Some(
                "Throwaway boxes are forgotten and the folders synced from them are deleted: preview."
            )
        );
        assert_eq!(throwaway_note(&serde_json::Value::Null, None), None);
    }

    /// The consent list asks; `--yes` from the agent means it asked already.
    #[test]
    fn consent_list() {
        for line in [
            &["lane", "clean", "2"][..],
            &["lane", "gc"],
            &["daemon", "pair"],
            &["daemon", "stop"],
            &["daemon", "restart"],
            &["daemon", "reset-state"],
            &["daemon", "revoke", "laptop"],
            &["remote", "connect", "box"],
            &["remote", "disconnect"],
            &["config", "set", "remote.require_pairing", "false"],
            &["config", "unset", "remote.allow"],
        ] {
            assert!(call(line).consent().is_some(), "{line:?}");
        }
        for line in [
            &["lane", "clean", "2", "--yes"][..],
            &["lane", "clean", "2", "--dry-run"],
            &["config", "set", "tui.theme", "dark"],
            &["stop"],
            &["daemon", "status"],
            // Only the network check contacts anything.
            &["doctor"],
            &["doctor", "--p2p", "--yes"],
        ] {
            assert!(call(line).consent().is_none(), "{line:?}");
        }
        let mut clean = call(&["lane", "clean", "2"]);
        clean.confirm("--yes");
        clean.confirm("--yes");
        assert_eq!(clean.args, args(&["lane", "clean", "2", "--yes"]));
        assert!(clean.consent().is_none());
        assert!(
            call(&["lane", "clean"])
                .consent()
                .is_some_and(|question| question.starts_with("Clean this worktree's lane?"))
        );
    }

    /// A devlanes command that `debug bundle` or `with` runs asks like itself,
    /// and the yes goes to it.
    #[test]
    fn nested_commands_ask() {
        let mut bundle = call(&["debug", "bundle", "--", "lane", "clean", "2"]);
        assert!(bundle.consent().is_some());
        assert_eq!(
            bundle.clean_plan(),
            Some(args(&["lane", "clean", "2", "--dry-run"]))
        );
        bundle.confirm("--yes");
        assert_eq!(
            bundle.args,
            args(&["debug", "bundle", "--", "lane", "clean", "2", "--yes"])
        );
        assert!(bundle.consent().is_none());
        let mut with = call(&["with", "--", "devlanes", "daemon", "stop"]);
        assert!(with.consent().is_some());
        with.limit(Duration::from_secs(50));
        with.confirm("--yes");
        assert_eq!(
            with.args,
            args(&[
                "with",
                "--timeout",
                "50s",
                "--",
                "devlanes",
                "daemon",
                "stop",
                "--yes"
            ])
        );
        assert!(with.consent().is_none());
        for line in [
            &["with", "--", "pnpm", "test"][..],
            &["with", "--", "devlanes", "status"],
            &["debug", "bundle"],
            &["debug", "bundle", "--", "start", "api"],
        ] {
            assert!(call(line).consent().is_none(), "{line:?}");
        }
    }
}
