use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use clap::{Args, Parser, Subcommand, ValueEnum};
use devlanes_proto::{Context, ExecParams, LogQuery, Method, Request, Selection};
use serde_json::json;

use crate::{Error, OutputMode, Runtime};

/// Heading for flags that every command accepts.
const GLOBAL: &str = "Global options";

const LONG_ABOUT: &str = "\
Run a dev environment per git worktree, side by side.

Every worktree of a project is a lane with its own ports, hostnames such as
web.acme2.localhost and environment, so branches run at the same time. A
per-user daemon owns the processes and containers and keeps them running when
the terminal closes; this command and the TUI are its clients. Without a
command, devlanes opens the TUI on a terminal and prints status otherwise.";

const AFTER_HELP: &str = "\
Examples:
  devlanes start                                bring up this worktree's lane
  devlanes status                               lanes and units of this project
  devlanes logs acme@2:api --tail 200           last 200 lines of api in lane 2
  devlanes with --profile e2e -- pnpm test:e2e  start, run the tests, stop
  devlanes stop --mine                          stop what this agent session started

References:
  A lane is [project@]lane: a lane number (2), a branch (feat/checkout), a
  lane or worktree directory name, or a path. Without project@ the project of
  the current directory is used.
  A unit is [lane:]unit, such as api, 2:api or acme@feat/checkout:web.
  Commands that take several units also accept globs (\"api-*\"), tags (+web)
  and a service's name for all its replicas.";

const START_AFTER: &str = "\
Examples:
  devlanes start                       what this worktree's lane ran before
                                       (its default profile after devlanes stop)
  devlanes start api web               only these services
  devlanes start --profile e2e         the units of the e2e profile
  devlanes start 2:+api --timeout 5m   units tagged api in lane 2";

const LOGS_AFTER: &str = "\
Examples:
  devlanes logs api --tail 200
  devlanes logs acme@2:api --since 5m --grep 'timeout|refused'
  devlanes logs api -f --timeout 30s
  devlanes logs --all --since start
  devlanes logs --box my-vps acme@4:web -f";

const STATUS_AFTER: &str = "\
Examples:
  devlanes status                      lanes of this project
  devlanes status acme@2               one lane with its units
  devlanes status --statusline         one line, such as: acme@1 3/3 ready · web acme1.localhost

Claude Code shows that line under its prompt with this in ~/.claude/settings.json:
  \"statusLine\": {\"type\": \"command\", \"command\": \"devlanes status --statusline\"}";

const WITH_AFTER: &str = "\
Examples:
  devlanes with -- pnpm test
  devlanes with --profile e2e -- pnpm test:e2e
  devlanes with api --logs-dir devlanes-logs -- cargo test --test api";

/// Public parser for the binary and shell completion frontend.
#[derive(Debug, Parser)]
#[command(
    name = "devlanes",
    // A bare `version` would print this crate's own version, which Sampo bumps separately.
    version = devlanes_version::VERSION,
    about = "Run a dev environment per git worktree, side by side",
    long_about = LONG_ABOUT,
    after_help = AFTER_HELP
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
    /// Print JSON: one document, or NDJSON for streams (same as --output json)
    #[arg(long, global = true, help_heading = GLOBAL)]
    pub json: bool,
    /// Output mode [default: agent when an AI agent runs devlanes, plain in CI or without a terminal, else human]
    #[arg(long, global = true, value_enum, value_name = "MODE", help_heading = GLOBAL)]
    pub output: Option<OutputMode>,
    /// Use this project instead of the one containing the current directory [env: DEVLANES_PROJECT]
    #[arg(short = 'p', long, global = true, env = "DEVLANES_PROJECT", hide_env = true, value_name = "PROJECT", help_heading = GLOBAL)]
    pub project: Option<String>,
    /// `DEVLANES_LANE_PROJECT`, which lanes set in the processes they start. Unlike
    /// `DEVLANES_PROJECT` it is only a fallback: it also reaches later CI steps and
    /// `devlanes with` shells, which may run in another project's folder.
    #[arg(skip = std::env::var("DEVLANES_LANE_PROJECT").ok().filter(|name| !name.is_empty()))]
    pub lane_project: Option<String>,
    /// Use this project file instead of the nearest devlanes.yaml (for example devlanes.prod.yaml); after the first use, -p <name> finds its project
    // No `-f`: `logs -f` and the other `--follow` flags already take it.
    #[arg(long, global = true, value_name = "FILE", help_heading = GLOBAL)]
    pub file: Option<PathBuf>,
    /// Use this lane ([project@]lane, such as 2, feat/checkout or acme@2) instead of the current worktree's
    #[arg(long, global = true, value_name = "LANE", help_heading = GLOBAL)]
    pub lane: Option<String>,
    /// Confirm actions that would ask first; needed when no terminal can prompt
    #[arg(long, global = true, help_heading = GLOBAL)]
    pub yes: bool,
    /// Print nothing on success; errors still go to stderr
    #[arg(long, global = true, help_heading = GLOBAL)]
    pub quiet: bool,
    /// Set a variable for started processes (start, restart, run TASK, exec, lane new --start); repeatable
    #[arg(long = "env", global = true, value_parser = parse_env, value_name = "KEY=VALUE", help_heading = GLOBAL)]
    pub env: Vec<(String, String)>,
    /// Limit waits and streams, such as 30s, 5m or 1h [default for start and wait: 180s]
    #[arg(long, global = true, value_parser = parse_duration, value_name = "DURATION", help_heading = GLOBAL)]
    pub timeout: Option<Duration>,
    /// Cap agent-mode output at this many bytes [default: 16384, minimum: 256]
    #[arg(long, global = true, value_parser = parse_budget, value_name = "BYTES", help_heading = GLOBAL)]
    pub budget: Option<usize>,
    /// Print timestamped diagnostics of the client and daemon to stderr; -vv for more. A bare devlanes -v prints the version [env: DEVLANES_VERBOSE=1|2]
    #[arg(short, long, global = true, action = clap::ArgAction::Count, help_heading = GLOBAL)]
    pub verbose: u8,
}

/// Commands resolve references in the daemon, including branch names and globs.
/// Declaration order is help order: daily use, lanes and infra, setup, remote.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Bring up a lane: infra, setup, tasks and services, then wait until ready
    #[command(
        long_about = "Bring up a lane: infra, setup, tasks and services, then wait until ready.\n\n\
Starts the lane of the current worktree, or only the named units. Units that\n\
already run are left alone, so starting twice is safe. Waits\n\
until every started unit is ready or one fails; Ctrl-C detaches and leaves\n\
everything running.\n\n\
Without units or --profile it brings back the services the lane ran before,\n\
such as after a reboot or daemon crash. A lane stopped with devlanes stop has\n\
nothing to bring back and starts its default profile; start.restore: false in\n\
~/.devlanes/config.yaml always does that.",
        after_help = START_AFTER
    )]
    Start(StartArgs),
    /// Stop units, or the whole lane when none are named
    #[command(long_about = "Stop units, or the whole lane when none are named.\n\n\
Stopped services are left out of what a plain devlanes start brings back. A\n\
whole-lane stop also forgets the lane's profiles, so its next plain start uses\n\
the default profile.\n\n\
A failed service or exec command you name, or every one when the whole lane\n\
stops, reads stopped afterwards; failed tasks keep their state.\n\n\
To stop another lane, name it with --lane: devlanes stop --lane 2.")]
    Stop(StopArgs),
    /// Stop and start units again with a fresh environment, or the whole lane when none are named
    #[command(
        long_about = "Stop and start units again with a fresh environment, or the whole lane when none are named.\n\n\
A whole-lane restart stops everything, keeps the lane's saved profiles and\n\
services, and starts it again as a plain devlanes start does: infra, setup,\n\
tasks, services and any port change in the project file. It stops exec units\n\
and does not run them again."
    )]
    Restart(RestartArgs),
    /// Apply project file and .env changes to the running lane
    #[command(
        long_about = "Apply project file and .env changes to the running lane.\n\n\
Stops the units the file removed, restarts the ones it changed and starts the\n\
ones it added. Without units, a change to infra or ports restarts the whole\n\
lane instead. With units, it applies only their changes. devlanes status shows\n\
what changed. A whole-lane restart stops exec units and does not run them again."
    )]
    Reload(ReloadArgs),
    /// Show lanes and units with state, ports, URLs, CPU and memory
    #[command(
        long_about = "Show lanes and units with state, ports, URLs, CPU and memory.\n\n\
Exits 1 while a lane or unit it shows has failed, a task or exec command that\n\
exited non-zero included. devlanes stop NAME clears a failed service or exec\n\
command once you have read why; running a unit again also replaces its failure.",
        after_help = STATUS_AFTER
    )]
    Status(StatusArgs),
    /// Read unit logs; each line carries a cursor to continue from
    #[command(
        long_about = "Read unit logs; each line carries a cursor to continue from.\n\n\
Lines of several units are merged by time. Each line starts with a cursor such\n\
as api#120 that --cursor and --around accept. In agent mode and without a\n\
terminal the output defaults to the last 100 lines within the output budget.\n\n\
With --box it reads one service or task of a connected box, named with the\n\
box's lane as project@lane:unit. The TUI lists a box's units under its lanes,\n\
and so does the registry field of devlanes remote ls BOX --output json.",
        after_help = LOGS_AFTER
    )]
    Logs(LogArgs),
    /// Wait until a unit or lane is ready or failed
    #[command(long_about = "Wait until a unit or lane is ready or failed.\n\n\
Exits 0 when ready, 1 when it failed (with the reason and log tail) and 124\n\
when --timeout passes first [default: 180s]. A task or exec unit is waited on\n\
until its command exits: 0 when it exited 0, 1 when it failed. A server started\n\
with exec never exits; read its logs instead. A lane counts only its services.")]
    Wait {
        /// Unit ([lane:]unit) or lane ([project@]lane) to wait for, such as api, 2:web or acme@2 [default: pick from a list]
        #[arg(value_name = "TARGET")]
        target: Option<String>,
    },
    /// Start the lane, run a command against it, then stop what was started
    #[command(
        long_about = "Start the lane, run a command against it, then stop what was started.\n\n\
Waits for ready first; when a unit fails it prints the failure and exits 1\n\
without running the command. The command gets the lane's environment, including\n\
global_env, the profile's env and DEVLANES_PUBLIC_URL_<SERVICE> for every\n\
service, plus NODE_EXTRA_CA_CERTS, DENO_CERT, SSL_CERT_FILE and\n\
REQUESTS_CA_BUNDLE for the devlanes CA unless the shell sets them. Afterwards\n\
devlanes writes --logs-dir, prints each unit's state, run time and average and\n\
peak CPU and memory when output is not a terminal (CI logs, pipes) and adds\n\
the same table to the GitHub step summary, stops what it started (and the\n\
daemon, if it started it) and exits with the command's exit code.",
        after_help = WITH_AFTER
    )]
    With(WithArgs),
    /// Run a task from devlanes.yaml and exit with its exit code
    #[command(
        long_about = "Run a task from devlanes.yaml and exit with its exit code.\n\n\
The task's output streams to this terminal. Ctrl-C asks before stopping a\n\
foreground task on a terminal and stops it in agent mode. Tasks with confirm:\n\
need --yes when no terminal can prompt."
    )]
    Run(RunArgs),
    /// Run an ad-hoc command as a unit of the lane instead of backgrounding it with &
    #[command(
        long_about = "Run an ad-hoc command as a unit of the lane instead of backgrounding it with &.\n\n\
The daemon owns the process: logs, stop, attach and status work on it by its\n\
--name. It gets the shell's environment, then the lane's: devlanes variables,\n\
DEVLANES_PUBLIC_URL_<SERVICE>, and the global_env and profile env entries that\n\
read neither self nor replica; one that reads infra that is not running is\n\
left out and named. NODE_EXTRA_CA_CERTS, DENO_CERT, SSL_CERT_FILE and\n\
REQUESTS_CA_BUNDLE point at the devlanes CA unless the shell sets them, and\n\
--env wins over all of these."
    )]
    Exec(ExecArgs),
    /// Attach this terminal to a unit's terminal; C-a d detaches
    Attach {
        /// Unit to attach to ([lane:]unit) [default: pick from a list]
        #[arg(value_name = "UNIT")]
        unit: Option<String>,
    },
    /// Open the TUI; closing it never stops anything
    Ui,
    /// Create, list, clean and resume worktree lanes
    Lane {
        #[command(subcommand)]
        command: LaneCommand,
    },
    /// Explain failures: why a unit is not up, errors, events and resource use
    Debug {
        #[command(subcommand)]
        command: DebugCommand,
    },
    /// Show, export or enter the environment of a lane or unit
    Env {
        #[command(subcommand)]
        command: EnvCommand,
    },
    /// Print, open and list service URLs and routed hostnames
    Url {
        #[command(subcommand)]
        command: UrlCommand,
    },
    /// Start, stop and inspect the project's containers
    Infra {
        #[command(subcommand)]
        command: InfraCommand,
    },
    /// Validate devlanes.yaml, or read and change the user config.yaml
    #[command(
        long_about = "Validate devlanes.yaml, or read and change the user config.yaml.\n\n\
`check` validates the project's devlanes.yaml in this worktree. `get`, `set` and\n\
`unset` act on the user config.yaml in the devlanes home (~/.devlanes, or\n\
$DEVLANES_HOME), the settings this machine shares across projects; they work\n\
without the daemon.",
        after_help = CONFIG_AFTER
    )]
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Trust the devlanes CA and set up hostnames for this machine; asks once
    #[command(long_about = SETUP_ABOUT, after_help = SETUP_AFTER)]
    Setup(SetupArgs),
    /// Install the latest devlanes release the way devlanes was installed, then restart the daemon
    #[command(long_about = UPDATE_ABOUT, after_help = UPDATE_AFTER)]
    Update(UpdateArgs),
    /// Remove devlanes from this machine: stop the daemon, then remove its login service, what devlanes setup changed and this install
    #[command(long_about = UNINSTALL_ABOUT, after_help = UNINSTALL_AFTER)]
    Uninstall(UninstallArgs),
    /// Connect to boxes and mirror their lanes here
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
    },
    /// Run, stop and install the background daemon, and pair other machines with it
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    /// Check the daemon, Docker, proxy, CA, hosts file, peer-to-peer connections and output mode, each with a fix; never starts the daemon
    Doctor(DoctorArgs),
    /// Print shell completions; lane and unit names come from the running daemon
    Completions {
        /// Shell to generate completions for
        #[arg(value_name = "SHELL")]
        shell: clap_complete::Shell,
    },
    /// Serve devlanes to an AI agent as an MCP server on stdin and stdout
    #[command(long_about = MCP_ABOUT, after_help = MCP_AFTER)]
    Mcp(McpArgs),
    /// Serve a connecting client over stdin and stdout (run by remote connect over SSH, or by a remote.boxes.<name>.command)
    #[command(hide = true)]
    Tunnel {
        /// Speak the mux protocol on stdin and stdout
        #[arg(long, required = true)]
        stdio: bool,
    },
    /// Answer an ssh prompt through the connected client (SSH_ASKPASS)
    #[command(hide = true)]
    Askpass {
        /// Prompt text from ssh
        #[arg(value_name = "PROMPT")]
        prompt: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct StartArgs {
    /// Units to start ([lane:]unit, a glob or +tag, such as api, 2:web, api-* or +backend) [default: what the lane ran before, else its default profile]
    #[arg(value_name = "UNIT")]
    pub units: Vec<String>,
    /// Start the units of this profile from devlanes.yaml; repeat to combine profiles (later ones win on env)
    #[arg(long = "profile", value_name = "PROFILE")]
    pub profiles: Vec<String>,
    /// Run the start in the TUI even when DEVLANES_NO_UI or tui.open_on_start turn that off [default on a terminal]
    #[arg(long, conflicts_with = "no_ui")]
    pub attach: bool,
    /// Print the start as text instead of running it in the TUI
    #[arg(long)]
    pub no_ui: bool,
    /// Start every selected service immediately, bypassing the machine-wide start gate for this run
    #[arg(long)]
    pub all_at_once: bool,
}

#[derive(Debug, Args)]
pub struct StopArgs {
    /// Units to stop ([lane:]unit, a glob or +tag, such as api, 2:web, api-* or +backend) [default: the whole lane]
    #[arg(value_name = "UNIT")]
    pub units: Vec<String>,
    /// Only stop units this agent session started; with no units, those in the current project, or in every project outside one
    #[arg(long)]
    pub mine: bool,
    /// Write each unit's log of this run to DIR as text files, for CI artifacts; a unit with no output gets no file
    #[arg(long, value_name = "DIR")]
    pub logs_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct WithArgs {
    /// Units to start ([lane:]unit, a glob or +tag, such as api, 2:web, api-* or +backend) [default: what the lane ran before, else its default profile]
    #[arg(value_name = "UNIT")]
    pub units: Vec<String>,
    /// Start the units of this profile from devlanes.yaml; repeat to combine profiles (later ones win on env)
    #[arg(long = "profile", value_name = "PROFILE")]
    pub profiles: Vec<String>,
    /// Write the log of every unit and task the run started to DIR as text files, for CI artifacts; a unit with no output gets no file, and other files in DIR stay
    #[arg(long, value_name = "DIR")]
    pub logs_dir: Option<PathBuf>,
    /// Leave the lane running afterwards, for debugging
    #[arg(long)]
    pub keep: bool,
    /// Start every selected service immediately, bypassing the machine-wide start gate for this run
    #[arg(long)]
    pub all_at_once: bool,
    /// Command and arguments to run once the lane is ready
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
pub struct RestartArgs {
    /// Units to restart ([lane:]unit, a glob or +tag, such as api, 2:web, api-* or +backend) [default: the whole lane]
    #[arg(value_name = "UNIT")]
    pub units: Vec<String>,
    /// Start every selected service immediately, bypassing the machine-wide start gate for this run
    #[arg(long)]
    pub all_at_once: bool,
    /// Print the restart as text instead of running it in the TUI
    #[arg(long)]
    pub no_ui: bool,
}

#[derive(Debug, Args)]
pub struct ReloadArgs {
    /// Apply only these units' changes ([lane:]unit, such as api or 2:web) [default: every change in the lane]
    #[arg(value_name = "UNIT")]
    pub units: Vec<String>,
    /// Start every selected service immediately, bypassing the machine-wide start gate for this run
    #[arg(long)]
    pub all_at_once: bool,
    /// Print the reload as text instead of running it in the TUI
    #[arg(long)]
    pub no_ui: bool,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    // Own id: `lane` would collide with the global `--lane` and reject `status --lane X`.
    /// Lane to show ([project@]lane, such as 2, feat/checkout or acme@2) [default: every lane of the current project]
    #[arg(id = "status_lane", value_name = "LANE")]
    pub lane: Option<String>,
    /// Keep printing lane changes until interrupted
    #[arg(long)]
    pub watch: bool,
    /// Only show units this agent session started
    #[arg(long)]
    pub mine: bool,
    /// Print one line for this directory's lane, for an agent's status line (reads Claude Code's JSON on stdin and never starts the daemon)
    #[arg(long, conflicts_with_all = ["watch", "mine", "status_lane"])]
    pub statusline: bool,
}

#[derive(Debug, Args)]
pub struct LogArgs {
    /// Units to read ([lane:]unit, a glob or +tag, such as api, 2:web, api-* or +backend) [default: pick from a list]
    #[arg(value_name = "UNIT")]
    pub units: Vec<String>,
    /// Read every unit of the lane, grouped by unit
    #[arg(long, conflicts_with_all = ["units", "mine"])]
    pub all: bool,
    /// Show the last N lines [default: 100 in agent mode or without a terminal]
    #[arg(long, value_name = "N")]
    pub tail: Option<usize>,
    /// Show the first N lines of the selected range
    #[arg(long, value_name = "N", conflicts_with_all = ["tail", "follow"])]
    pub head: Option<usize>,
    /// Keep streaming new lines; agent mode requires --timeout
    #[arg(short, long)]
    pub follow: bool,
    /// Only lines newer than a duration (5m), a time in milliseconds, or start (the lane's last start)
    #[arg(long, value_name = "WHEN")]
    pub since: Option<String>,
    /// Only lines matching this regular expression, such as timeout|refused
    #[arg(long, value_name = "REGEX")]
    pub grep: Option<String>,
    /// Only lines at this level or above: debug, info, warn or error
    #[arg(long, value_name = "LEVEL")]
    pub level: Option<String>,
    /// Show the lines around this cursor, such as api#120
    #[arg(long, value_name = "CURSOR")]
    pub around: Option<String>,
    /// Lines before and after --around, or around each --grep or --level match [default: 3 with --around, else 0]
    #[arg(short = 'C', long = "context", value_name = "N")]
    pub context_lines: Option<usize>,
    /// Continue after this cursor, as printed by an earlier logs call. With --box, the before: cursor of a truncated page, for older lines.
    #[arg(long, value_name = "CURSOR")]
    pub cursor: Option<String>,
    /// Only units this agent session started
    #[arg(long)]
    pub mine: bool,
    /// Read a service or task of this connected box, named as project@lane:unit, such as acme@4:web
    #[arg(
        id = "box",
        long = "box",
        value_name = "BOX",
        requires = "units",
        conflicts_with_all = ["all", "mine", "head", "around", "context_lines"]
    )]
    pub box_name: Option<String>,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Task to run, as named under tasks: in devlanes.yaml, or one infra entry as infra.setup.NAME or infra.teardown.NAME [default: pick from a list]
    #[arg(conflicts_with = "list", value_name = "TASK")]
    pub task: Option<String>,
    /// List the tasks and the script sources they use
    #[arg(long)]
    pub list: bool,
    /// Start the task in the background and return
    #[arg(long, conflicts_with = "list")]
    pub detach: bool,
}

#[derive(Debug, Args)]
pub struct ExecArgs {
    /// Unit name for the command, such as web, used by logs, stop and attach
    #[arg(long, value_name = "NAME")]
    pub name: String,
    /// Use pipes instead of a pseudoterminal
    #[arg(long)]
    pub no_pty: bool,
    /// Command and arguments to run
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

const MCP_ABOUT: &str = "\
Serve devlanes to an AI agent as an MCP server on stdin and stdout.

The agent gets a tool per common command, such as start, exec, logs, stop and
debug_why, whose arguments are this command's options, and a devlanes tool that
takes any other command line. Each call runs this binary as a separate process
with --output agent, so the server itself never connects to the daemon or
starts one. Commands that need a terminal, such as ui, attach, env shell and
setup, are refused, and so are follows without --timeout.

A call runs in the cwd it names, else in --path, else in $CLAUDE_PROJECT_DIR,
else in the directory the agent started the server in. --lane adds that lane to
calls that name no cwd.

A lane no shell started gets your login shell's environment on macOS and Linux;
on Windows set DEVLANES_SHELL_ENV=pwsh (or powershell) in the server's env to
read your PowerShell profile. https://devlanes.run/docs/how-to/agents/set-up/ has the details.";

const MCP_AFTER: &str = "\
Register it with your agent:
  Claude Code     claude mcp add devlanes -- devlanes mcp
  Codex           codex mcp add devlanes -- devlanes mcp
  OpenCode        in opencode.json:
                  \"mcp\": {\"servers\": {\"devlanes\": {\"type\": \"local\", \"command\": [\"devlanes\", \"mcp\"]}}}
  Cursor          in ~/.cursor/mcp.json or .cursor/mcp.json:
                  \"mcpServers\": {\"devlanes\": {\"type\": \"stdio\", \"command\": \"devlanes\", \"args\": [\"mcp\"]}}
  VS Code         code --add-mcp '{\"name\":\"devlanes\",\"command\":\"devlanes\",\"args\":[\"mcp\"]}'
  Claude Desktop  in claude_desktop_config.json, with the full path (the app does not read your shell's PATH):
                  \"mcpServers\": {\"devlanes\": {\"command\": \"/path/to/devlanes\", \"args\": [\"mcp\"]}}
  Goose           goose session --with-extension 'devlanes mcp'
                  or in config.yaml under extensions:
                  devlanes: {type: stdio, name: devlanes, cmd: devlanes, args: [mcp], enabled: true}

Examples:
  devlanes mcp --read-only             only commands that change nothing
  devlanes mcp --path /src/acme        calls without a cwd use this worktree's lane";

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Offer only the tools of commands that change nothing; the devlanes tool refuses the others
    #[arg(long)]
    pub read_only: bool,
    /// Run calls that name no cwd in this directory (the global --lane picks a lane instead)
    #[arg(long, value_name = "DIR")]
    pub path: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum DebugCommand {
    /// Explain why a unit is not running or not ready, with a fix for each reason
    Why {
        /// Unit to explain ([lane:]unit, such as api or 2:web) [default: pick from a list]
        #[arg(value_name = "UNIT")]
        unit: Option<String>,
    },
    /// List failed units, crash counts, recent error lines and port conflicts
    Errors {
        /// Count crashes and error lines from this long ago, such as 5m or 2h [default: all recorded runs]
        #[arg(long, value_name = "DURATION")]
        since: Option<String>,
    },
    /// Print the daemon's event stream: lane, unit, task and port events
    Events {
        /// Keep streaming until interrupted [default: print recent events]
        #[arg(short, long)]
        follow: bool,
    },
    /// Show CPU and memory of the running units and containers of the current project, or of every project outside one
    Top,
    /// Freeze this lane's processes and own containers now, as if it had been idle for `lanes.freeze_after`
    Freeze {
        // Own id: `lane` would collide with the global `--lane`.
        /// Lane to freeze ([project@]lane) [default: the current lane]
        #[arg(id = "freeze_lane", value_name = "LANE")]
        lane: Option<String>,
    },
    /// Resume a throttled or frozen lane
    Thaw {
        // Own id: `lane` would collide with the global `--lane`.
        /// Lane to thaw ([project@]lane) [default: the current lane]
        #[arg(id = "thaw_lane", value_name = "LANE")]
        lane: Option<String>,
    },
    /// Print the lane's project config as YAML after merging its files and templates; expressions stay unevaluated
    Config,
    /// Write a redacted archive to attach to a bug report and print its path
    #[command(
        long_about = "Write a redacted archive to attach to a bug report and print its path.\n\n\
The archive holds the client and daemon versions, doctor, config check and status\n\
as JSON, the last lines of the daemon's log and, with -- ARGS, the output of\n\
devlanes -vv ARGS. Values of secret-looking variables, URL passwords and the home\n\
directory are replaced before anything is written; read the files before sending\n\
them anyway.",
        after_help = "Examples:\n  devlanes debug bundle\n  devlanes debug bundle --to bug.tar.gz -- start api"
    )]
    Bundle {
        /// Write the archive here [default: devlanes-debug-<time>.tar.gz in the temporary directory]
        #[arg(long, value_name = "PATH")]
        to: Option<PathBuf>,
        /// Lines of the daemon's log to include
        #[arg(long, value_name = "N", default_value_t = 500)]
        log_lines: usize,
        /// devlanes arguments to run again with -vv and include, such as: -- start api
        #[arg(last = true, value_name = "ARGS")]
        args: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum EnvCommand {
    /// Print the environment of the lane or of one unit as KEY=VALUE lines; agent output hides secret-looking values
    Show {
        /// Unit whose environment to print ([lane:]unit, such as api or 2:api) [default: the lane's variables]
        #[arg(value_name = "UNIT")]
        unit: Option<String>,
        /// Show where each variable comes from; secret-looking values are hidden. With a unit,
        /// also prints the unit's launch notes
        #[arg(long)]
        explain: bool,
    },
    /// Print export KEY=VALUE lines for eval in a shell
    #[command(after_help = EXPORT_AFTER)]
    Export {
        /// Unit whose environment to export ([lane:]unit) [default: the lane's variables]
        #[arg(value_name = "UNIT")]
        unit: Option<String>,
        /// Shell syntax of the printed lines
        #[arg(long, value_enum, default_value_t = ExportShell::Posix)]
        shell: ExportShell,
    },
    /// Open a subshell with the lane's or one unit's environment
    Shell {
        /// Unit whose environment to use ([lane:]unit) [default: the lane's variables]
        #[arg(value_name = "UNIT")]
        unit: Option<String>,
    },
}

const EXPORT_AFTER: &str = "\
Examples:
  eval \"$(devlanes env export api)\"
  devlanes env export api --shell pwsh | Out-String | Invoke-Expression

Windows PowerShell 5.1 and PowerShell before 7.5 remove a variable that is
assigned an empty value, so variables with empty values end up unset there.";

/// Syntax of the lines `env export` prints. POSIX stays the default on every
/// OS, so scripts that run `eval` work unchanged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ExportShell {
    /// `export NAME='value'`, for sh, bash, zsh and Git Bash
    #[default]
    Posix,
    /// `$env:NAME = 'value'`, for Windows PowerShell 5.1 and PowerShell 7; the lines are ASCII and other text is decoded from Base64
    Pwsh,
}

#[derive(Debug, Subcommand)]
pub enum UrlCommand {
    /// Print a service's URL, for scripts
    Print {
        /// Service whose URL to print ([lane:]unit, such as web or 2:web) [default: pick from a list]
        #[arg(value_name = "UNIT")]
        unit: Option<String>,
    },
    /// Open a service's URL in the browser; agent mode only prints it
    Open {
        /// Service to open ([lane:]unit) [default: pick from a list]
        #[arg(value_name = "UNIT")]
        unit: Option<String>,
    },
    /// List the current project's routed hostnames with their lane, unit, port and state; outside a project, every project's
    Ls,
}

const SETUP_ABOUT: &str = "\
Trust the devlanes CA and set up hostnames for this machine; asks once.

Works out what this machine needs and lists each step as ok, todo, info or skip:
  ca        trust the CA in the stores tls.trust names (mkcert's CA with tls.ca: mkcert)
  hosts     install the /etc/hosts helper (macOS and Linux) when *.localhost does not
            resolve to loopback, the user config asks for the hosts file, or the
            daemon needs it for a project
  resolver  send hostnames.tld to the devlanes DNS server (a resolver file, or an
            NRPT rule on Windows) when hostnames.resolver is resolver
  browser   register the browser extension's host for the installed browsers on
            its list, such as Chrome, Edge and Brave, and keep a copy of its
            manifest in ~/.devlanes/browser for other Chromium browsers. It shows
            as info, never todo, and doesn't change --check's exit code

Then it asks once before doing the todo steps, and registers the browser host
with them. With nothing else to do, it registers the host without asking. sudo
asks for your password at most once. Without a terminal, pass --yes. On Linux
without root or sudo, hosts and resolver show as skip, the CA skips the system
store, and setup prints the commands to run as root.";

const SETUP_AFTER: &str = "\
Examples:
  devlanes setup                       set up what is missing, asking once
  devlanes setup --check               exit 1 when something is missing
  devlanes setup --remove --keep-ca    remove the hosts helper, resolver and browser host, keep the CA";

#[derive(Debug, Args)]
pub struct SetupArgs {
    /// Only report each step; exit 0 when nothing is missing, 1 otherwise
    #[arg(long, conflicts_with = "remove")]
    pub check: bool,
    /// Undo everything: the resolver file or NRPT rule, the /etc/hosts helper, this install's browser host registrations and the CA trust
    #[arg(long)]
    pub remove: bool,
    /// With --remove, keep the CA trusted
    #[arg(long, requires = "remove")]
    pub keep_ca: bool,
}

const UPDATE_ABOUT: &str = "\
Install the latest devlanes release the way devlanes was installed, then restart the daemon.

Checks for a newer release, asks once (a minor release before 1.0 may break
what worked, so it lists those changes and defaults to no), installs it, and
restarts the daemon, which starts again the lanes that were running.
install.sh, install.ps1 and standalone binaries download the release archive
and check it against the release's SHA256SUMS; npm, pnpm, Bun, Yarn, uv, pipx
and Homebrew installs run their package manager. Other installs, such as cargo
or a project's own dependency, print the command to run instead. Without a
terminal, pass --yes. A build of main, installed with install.sh --channel
next or install.ps1 -Channel next, updates to the latest build of main.";

const UPDATE_AFTER: &str = "\
Examples:
  devlanes update                      install the latest release, asking first
  devlanes update --yes                install it without asking
  devlanes update --check              show the latest release and what changed";

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Only check: show the install method, the running and latest versions and what changed
    #[arg(long, conflicts_with = "finish")]
    pub check: bool,
    /// Restart the daemon into this binary after an update (run by devlanes update and the install scripts)
    #[arg(long, hide = true)]
    pub finish: bool,
}

/// What `devlanes update` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateAction {
    /// Check now and show the release; installs nothing.
    Check,
    /// Install the latest release when it is newer; `yes` skips the question.
    Install { yes: bool },
    /// Run by the newly installed binary: restart the daemon into it and
    /// print a link to the release notes.
    Finish,
}

const UNINSTALL_ABOUT: &str = "\
Remove devlanes from this machine: stop the daemon, then remove its login service, what devlanes setup changed and this install.

In order, and going on when a step fails:
  1. stop the daemon (asked once up front, naming the processes it stops;
     without a terminal, pass --yes)
  2. remove the login service (daemon install)
  3. undo devlanes setup: the CA trust, the /etc/hosts helper and the resolver
     file or NRPT rule; sudo asks for your password at most once
  4. remove this install: install.sh and install.ps1 files (and the user PATH
     entry on Windows), or the package manager's remove command. A project's
     own dependency and a source build stay.
  5. the devlanes home (~/.devlanes, or $DEVLANES_HOME) and lane data: listed
     with their sizes and deleted only if you answer yes to a second question.
     With --yes and no terminal they stay unless --remove-data is given.";

const UNINSTALL_AFTER: &str = "\
Examples:
  devlanes uninstall --dry-run         show what would be removed
  devlanes uninstall                   remove devlanes, asking first and again before deleting data
  devlanes uninstall --yes --keep-data";

#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Also check whether this network allows direct connections to boxes reached peer to peer. This contacts the relays in remote.relays, and the router when remote.port_mapping is on. It creates this machine's peer-to-peer key the first time and takes up to 10 seconds. On a machine already using peer-to-peer connections, it shows the latest check. That check repeats about every half minute and runs in full every 5 minutes. Without --p2p, doctor contacts nothing
    #[arg(long)]
    pub p2p: bool,
}

#[derive(Debug, Args)]
pub struct UninstallArgs {
    /// Delete the devlanes home and lane data without asking
    #[arg(long, conflicts_with = "keep_data")]
    pub remove_data: bool,
    /// Keep the devlanes home and lane data, and print where they are
    #[arg(long)]
    pub keep_data: bool,
    /// Print what each step would remove; change nothing
    #[arg(long)]
    pub dry_run: bool,
}

/// What `devlanes uninstall` does with the devlanes home and lane data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataChoice {
    /// Ask on a terminal; keep without one.
    Ask,
    /// `--remove-data`.
    Remove,
    /// `--keep-data`.
    Keep,
}

/// What `devlanes uninstall` was asked to do.
#[derive(Clone)]
pub struct UninstallAction {
    /// What to do with the devlanes home and lane data.
    pub data: DataChoice,
    /// Only print the plan.
    pub dry_run: bool,
    /// The actor, and `--yes` for stopping running processes.
    pub context: Context,
}

/// What `devlanes setup` was asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupAction {
    /// Do the missing steps; `yes` skips the question.
    Apply { yes: bool },
    /// Report the steps and exit 1 when one is missing; changes nothing.
    Check,
    /// Undo every step, the CA trust only without `keep_ca`.
    Remove { keep_ca: bool },
}

#[derive(Debug, Subcommand)]
pub enum RemoteCommand {
    /// Connect to a box and mirror its lanes, ports and hostnames here
    ///
    /// With a pairing code from `devlanes daemon pair` on the box, this machine
    /// pairs with the box and connects to it peer to peer, encrypted end to end,
    /// without SSH. It keeps the box under a name and prints it. Later,
    /// `devlanes remote connect NAME` connects again. A box reached over SSH or
    /// through a remote.boxes command is named by its SSH destination or
    /// remote.boxes name. It pairs once with --code and a short pairing code
    /// from `devlanes daemon pair --short` on the box.
    Connect {
        /// A pairing code from devlanes daemon pair on the box, the name of a box this machine paired with or one from remote.boxes in the user config, or an SSH destination
        #[arg(id = "connect_host", value_name = "BOX")]
        host: String,
        /// Return once connected instead of staying attached for prompts
        #[arg(long)]
        background: bool,
        /// Short pairing code from devlanes daemon pair --short on the box, for a box reached over SSH or through a command from remote.boxes
        #[arg(long, value_name = "CODE")]
        code: Option<String>,
        /// Name to keep the box under when the argument is a pairing code [default: the box's own host name]
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
    },
    /// Disconnect from a box and remove its mirrored ports and hostnames
    ///
    /// A throwaway box, paired from devlanes daemon pair --ephemeral, is
    /// forgotten when you disconnect it. The folders synced from it are
    /// deleted. This also holds when no box is named and every box is
    /// disconnected.
    Disconnect {
        /// Box to disconnect [default: every box]
        #[arg(id = "disconnect_host", value_name = "BOX")]
        host: Option<String>,
        /// Also delete this machine's pairing with a box it reaches peer to peer, so connecting it again needs a new pairing code. The box keeps accepting this machine until devlanes daemon revoke there. Folders synced from a box that is not throwaway stay on disk
        #[arg(long, requires = "disconnect_host")]
        forget: bool,
    },
    /// List known boxes and their connection state
    ///
    /// Prints one line per box and lists problems under the table. With a box
    /// name, it prints that box's ports, URLs and synced folders.
    Ls {
        /// Box to show in detail [default: every box, one line each]
        #[arg(id = "ls_host", value_name = "BOX")]
        host: Option<String>,
    },
    /// List the synced folders of lanes here and of boxes
    Sync,
    /// Choose which box serves a lane that clashes with others
    #[command(
        override_usage = "devlanes remote use <BOX> <LANE>\n       devlanes remote use --local <LANE>",
        long_about = "Choose which box serves a lane that clashes with others.\n\n\
Lanes clash when their hostnames overlap. The same lane on two boxes always clashes,\n\
as on forks of one box image. This machine mirrors one of them. A lane running here\n\
comes first, then the chosen box lane, then a stopped lane here, then the box connected\n\
first. The latest choice wins and deletes the choices it clashes with. A choice stays\n\
until another one replaces it, `devlanes remote disconnect` forgets the box, or a lane\n\
here that clashes with it starts. A box that is not connected can be chosen too.\n\n\
--local gives the hostnames back to this machine's lane.",
        after_help = "Examples:\n  devlanes remote use fork-b acme@0\n  devlanes remote use --local acme@0"
    )]
    Use {
        /// Box whose lane serves the hostnames
        #[arg(
            id = "use_host",
            value_name = "BOX",
            required_unless_present = "local",
            conflicts_with = "local"
        )]
        host: Option<String>,
        /// Lane reference, such as acme@0
        #[arg(
            id = "use_lane",
            value_name = "LANE",
            required_unless_present = "local",
            conflicts_with = "local"
        )]
        lane: Option<String>,
        /// Give the lane's hostnames back to this machine
        #[arg(long, value_name = "LANE")]
        local: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum LaneCommand {
    /// List lanes after rereading the project's Git worktrees, including moved, unassigned and missing ones
    Ls,
    /// Add another lane for this folder
    #[command(
        long_about = "Add another lane for the current folder. It has its own index, ports,\n\
domain and data folder. Its name is a lane reference: `--lane <name>`, `<name>:<unit>`\n\
and `lane clean <name>` reach it, as its index does. A cleaned lane's name can be used\n\
again and gives a new lane with empty data. Inside the lane, `lane.name` and\n\
DEVLANES_LANE_NAME stay `lane<N>`. Commands run in the folder keep using the folder's\n\
first lane. With --lane, adds the lane on that lane's folder.\n\n\
For a lane on another branch, create a worktree with `git worktree add <path> <branch>`\n\
and run `devlanes start` in it.\n\n\
Without --start, a terminal asks whether to start the new lane right away. --start then\n\
starts it as start --lane <name> does, with this shell's environment, --env and --timeout."
    )]
    New {
        /// Name of the extra lane, a lane reference for --lane and <name>:unit; not a number, main or lane<N> [default: <folder>-<n>]
        #[arg(long)]
        name: Option<String>,
        /// Start the new lane right away
        #[arg(long)]
        start: bool,
        /// With --start, print the start as text instead of running it in the TUI
        #[arg(long, requires = "start")]
        no_ui: bool,
    },
    /// Stop a lane, run its clean tasks and teardown, delete its data and logs, and free its ports (needs --yes)
    #[command(
        long_about = "Stop a lane, run its clean tasks and teardown, delete its data and logs, and free its ports (needs --yes).\n\n\
The worktree gets a new lane, with a new, empty data folder, no run history and possibly\n\
other ports, the next time `start`, `status` or another command that acts on lanes runs in\n\
it. The primary worktree's lane comes back on the next such command for its project. Reads\n\
such as `logs` and `url ls` leave it cleaned. A lane added with `lane new` does not come\n\
back; `lane new --name <name>` creates a new one. A `lane new` lane that waits for\n\
`lanes.max` is cleaned by its name. Cleaning a project's last lane also stops its shared\n\
containers, keeping their data."
    )]
    Clean {
        // Own id: `lane` would collide with the global `--lane`.
        /// Lane to clean ([project@]lane, such as 4 or acme@chore/deps) [default: pick from a list]
        #[arg(id = "clean_lane", value_name = "LANE")]
        lane: Option<String>,
        /// Print what the clean would stop, run and delete, with sizes, and change nothing; needs no --yes
        #[arg(long)]
        dry_run: bool,
    },
    /// Clean lanes whose worktree or project file is gone or names another project, drop unused port offsets, and delete lane data folders a clean could not (needs --yes)
    Gc,
    /// Start the lanes that were running before a reboot or daemon restart
    #[command(
        long_about = "Start the lanes that were running before a reboot or daemon restart.\n\n\
The daemon never stores a shell's environment, so after a restart each lane\n\
needs one start or resume from a shell. A plain start brings back only its own\n\
lane; resume uses this shell's environment for every lane that was not stopped\n\
by hand, and starts the services each one ran."
    )]
    Resume {
        /// Start every selected service immediately, bypassing the machine-wide start gate for this run
        #[arg(long)]
        all_at_once: bool,
        /// Print the starts as text instead of running them in the TUI
        #[arg(long)]
        no_ui: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum InfraCommand {
    /// Start shared and per-lane containers and wait until they are healthy
    Up,
    /// Stop the project's shared containers; their data is kept
    Down,
    /// Show the containers' health and ports
    Status,
    /// Print a container's Docker logs; replicas of a compose service are merged
    Logs {
        /// Compose service or infra.containers name
        #[arg(value_name = "CONTAINER")]
        container: String,
        /// Show the last N lines
        #[arg(short = 'n', long, value_name = "N", default_value_t = 200)]
        tail: usize,
        /// Keep streaming new lines, also across container restarts; agent mode requires --timeout
        #[arg(short, long)]
        follow: bool,
    },
}
const CONFIG_AFTER: &str = "\
Examples:
  devlanes config check                     validate this worktree's devlanes.yaml
  devlanes config get                       every user setting, defaults included
  devlanes config get proxy.https_port
  devlanes config set tui.theme dark
  devlanes config set tls.trust '[system, firefox]'
  devlanes config unset tui.theme           back to the default";

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Validate this worktree's devlanes.yaml, including preset options
    Check,
    /// Print a setting of the user config.yaml with defaults included; without a key, every setting
    Get {
        /// Dotted setting or section, such as tui.theme or proxy [default: the whole config]
        #[arg(id = "config_key", value_name = "KEY")]
        key: Option<String>,
    },
    /// Change a setting in the user config.yaml, keeping its comments; refuses invalid values
    Set {
        /// Dotted setting, such as tui.theme or proxy.https_port
        #[arg(id = "config_key", value_name = "KEY")]
        key: String,
        /// New value, read as YAML: true, 443, dark, 30d or [system, firefox]
        #[arg(value_name = "VALUE", allow_negative_numbers = true)]
        value: String,
    },
    /// Remove a setting from the user config.yaml so its default applies again
    Unset {
        /// Dotted setting or section, such as tui.theme
        #[arg(id = "config_key", value_name = "KEY")]
        key: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    /// Start the daemon in the background unless it already runs, then show its status
    Start,
    /// Show the daemon's version, pid, uptime and managed process count; never starts it
    Status,
    /// Stop the daemon and every process it manages
    Stop,
    /// Restart the daemon and start again, with this shell's environment, the services that ran; asks first when processes are running
    Restart,
    /// Print the daemon's own log file
    Logs {
        /// Keep printing new lines
        #[arg(short, long)]
        follow: bool,
        /// Lines to show [default: 100]
        #[arg(long, value_name = "N")]
        tail: Option<usize>,
    },
    /// Install a login service so the daemon starts at login and outside agent sandboxes
    Install,
    /// Remove the login service; a running daemon keeps running, except on macOS, where launchd stops the one it started
    Uninstall,
    /// Stop everything and empty the state database; lanes get new numbers and ports (needs --yes)
    ResetState,
    /// Print a one-time pairing code that pairs another machine with this one
    ///
    /// The other machine runs `devlanes remote connect <pairing-code>` to reach
    /// this one peer to peer, without SSH. The pairing code works once, within
    /// 10 minutes. Every output mode prints it.
    ///
    /// While the pairing code is valid, this machine's daemon listens for the
    /// other machine. Afterwards it listens only for the machines it paired
    /// with, and only while it runs, so install it with `devlanes daemon install`.
    ///
    /// A machine that reaches this one over SSH or through a command from
    /// remote.boxes needs the short pairing code from `--short` instead. It runs
    /// `devlanes remote connect <box> --code CODE`.
    Pair {
        /// Print the short pairing code, for a machine that reaches this one over SSH or through a command
        #[arg(long, conflicts_with = "ephemeral")]
        short: bool,
        /// Make a pairing code for a throwaway box. The other machine forgets the box, with the folders synced from it, once it is unreachable for remote.forget_throwaway_after there (an hour by default), or at once on devlanes remote disconnect
        #[arg(long)]
        ephemeral: bool,
    },
    /// List the machines paired or connected to this one
    Clients,
    /// Disconnect a client and delete its pairing
    Revoke {
        /// Client name, id, or a unique start of an id, as devlanes daemon clients shows them
        #[arg(value_name = "CLIENT")]
        client: String,
    },
    /// Run the daemon in this process (spawned by the client)
    #[command(hide = true)]
    Run,
}

/// Work for the composition root; no variant claims a side effect has happened.
pub enum Action {
    With(crate::WithPlan),
    StopWithLogs {
        request: Request,
        logs_dir: PathBuf,
    },
    Rpc(Request),
    RpcThenUi(Request),
    /// `lane new` without `--start` where a person can answer: the lane is
    /// created, then they are asked whether to start it like `devlanes start`.
    RpcThenOfferStart(Request),
    /// `lane new --start`: `create` (`lane.new`) makes the lane, then `start`
    /// runs on it as `devlanes start` would, its `context.lane` set to the lane
    /// `create` returned.
    LaneNewThenStart {
        create: Box<Request>,
        start: Request,
    },
    /// A start that runs inside the TUI: the request is sent first, and the TUI
    /// opens once the daemon accepted it. `forced` (`start --attach`) overrides
    /// `tui.open_on_start: false` in the user config.
    StartUi {
        request: Request,
        forced: bool,
    },
    Attach(Request),
    Open(Request),
    ExportEnv {
        request: Request,
        shell: ExportShell,
    },
    Shell(Request),
    /// The TUI; its cwd, `-p`, `--file` and `--lane` pick the lane it opens on.
    Ui(Context),
    /// `devlanes setup`: runs in the terminal, never in the daemon.
    Setup(SetupAction),
    /// `devlanes update`: installs in the terminal, then restarts the daemon.
    Update(UpdateAction),
    /// `devlanes uninstall`: runs in the terminal, never in the daemon.
    Uninstall(UninstallAction),
    DaemonStart,
    DaemonRestart(Context),
    DaemonLogs {
        follow: bool,
        tail: Option<usize>,
    },
    DaemonInstall,
    DaemonUninstall,
    DaemonRun,
    /// `config get`: a dotted key of the user config, or all of it. Never
    /// talks to the daemon, like `config set` and `config unset`.
    ConfigGet(Option<String>),
    /// `config set KEY VALUE`, the value as typed.
    ConfigSet {
        key: String,
        value: String,
    },
    ConfigUnset(String),
    Completions(clap_complete::Shell),
    /// `devlanes mcp`: serves MCP on stdin and stdout until the client leaves.
    Mcp {
        read_only: bool,
        /// `--path`, relative paths taken from the cwd.
        path: Option<PathBuf>,
        /// The global `--lane`.
        lane: Option<String>,
    },
    Tunnel,
    Askpass(Option<String>),
    /// `devlanes debug bundle`: never spawns a daemon.
    DebugBundle {
        to: Option<PathBuf>,
        log_lines: usize,
        args: Vec<String>,
        context: Context,
    },
    /// The command lacks an argument the daemon can list choices for; `context`
    /// says where to look (cwd, `--lane`, `--project`).
    Choose {
        choice: crate::Choice,
        context: Context,
    },
}

/// Whether a command sends the daemon this process's environment
/// ([`Cli::sends_env`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendsEnv {
    /// Never: the command starts nothing, or keeps the env the lane has (`reload`).
    No,
    /// Unless [`devlanes_proto::ENV_FROM_LANE_ENV`] asks for the lane's own env,
    /// which `devlanes mcp` sets first and drops when the lane has none.
    UnlessFromLane,
    /// Always: what it starts has no env of its own to reuse.
    Always,
}

/// Client interruption policy never implicitly stops services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptPolicy {
    Detach,
    ConfirmTaskStop,
    StopTask,
    ForwardCommandThenTeardown,
}

impl Cli {
    /// Captures cwd and captures environment only for process-starting methods.
    /// Names keep their spelling (Windows' `Path` arrives as `Path`); the
    /// daemon folds them where it merges and looks them up.
    pub fn action(&self, runtime: &Runtime) -> Result<Action, Error> {
        self.action_with(runtime, std::env::current_dir()?, || {
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect()
        })
    }

    /// Builds requests using injected context without touching global environment in tests.
    /// The variables `devlanes mcp` sets for this one process
    /// ([`devlanes_proto::CALL_ENV`]) never go into a request or `with`'s command.
    pub fn action_with(
        &self,
        runtime: &Runtime,
        cwd: PathBuf,
        environment: impl FnOnce() -> BTreeMap<String, String>,
    ) -> Result<Action, Error> {
        let environment = || {
            let mut env = environment();
            env.retain(|name, _| {
                !devlanes_proto::CALL_ENV
                    .iter()
                    .any(|own| name.eq_ignore_ascii_case(own))
            });
            env
        };
        let send_env = match self.sends_env() {
            SendsEnv::Always => true,
            SendsEnv::UnlessFromLane => !runtime.env_from_lane,
            SendsEnv::No => false,
        };
        if !self.env.is_empty()
            && !(matches!(
                &self.command,
                Some(
                    Command::Start(_)
                        | Command::Restart(_)
                        | Command::Exec(_)
                        | Command::Lane {
                            command: LaneCommand::New { start: true, .. }
                        }
                )
            ) || matches!(&self.command, Some(Command::Run(args)) if !args.list))
        {
            return Err(Error::Usage(
                "--env is supported only by start, restart, run TASK, exec and lane new --start"
                    .into(),
            ));
        }
        // The daemon resolves the file, so a relative one names a path below the cwd.
        let file = self.file.as_ref().map(|file| cwd.join(file));
        // The file names its project. `-p` is dropped rather than refused with clap's
        // `conflicts_with`, which counts an exported `DEVLANES_PROJECT` as given.
        let (project, lane_project) = if file.is_some() {
            (None, None)
        } else {
            (self.project.clone(), self.lane_project.clone())
        };
        let mut context = Context {
            cwd,
            file,
            actor: runtime.actor.clone(),
            project,
            lane_project,
            lane: self.lane.clone(),
            yes: self.yes,
            env: None,
            verbose: runtime.verbose,
        };
        if let Some(choice) = self.missing_choice() {
            return Ok(Action::Choose { choice, context });
        }
        let timeout_ms = self
            .timeout
            .map(|v| u64::try_from(v.as_millis()).unwrap_or(u64::MAX));
        // Starts stream their lane events for phase lines, NDJSON and CI groups.
        // Agent output prints none of them, but the JSON copy `devlanes mcp`
        // reads takes them for its progress. `wait` streams them only for the bar.
        let start_events = (runtime.mode != OutputMode::Agent || runtime.json_out.is_some())
            && self
                .command
                .as_ref()
                .is_some_and(Command::streams_start_events);
        let wait_events =
            runtime.mode == OutputMode::Human && runtime.stdout_tty && runtime.ci.is_none();
        // `env` is `Some` for the commands that take `--env`, whose values then
        // replace the lane's earlier ones even when empty.
        let selection = |units: &[String],
                         env: Option<&[(String, String)]>,
                         profiles: &[String],
                         mine,
                         all_at_once| {
            serde_json::to_value(Selection {
                units: units.to_vec(),
                env: env.map(|env| env.iter().cloned().collect()),
                profiles: profiles.to_vec(),
                mine,
                timeout_ms,
                all_at_once,
                ..Selection::default()
            })
        };
        // A `start`, also the one that starts the lane `lane new --start` created.
        let start = |units: &[String], profiles: &[String], all_at_once| {
            serde_json::to_value(Selection {
                units: units.to_vec(),
                env: Some(self.env.iter().cloned().collect()),
                profiles: profiles.to_vec(),
                timeout_ms: Some(timeout_ms.unwrap_or(180_000)),
                all_at_once,
                events: start_events,
                ..Selection::default()
            })
        };
        let (method, params) = match &self.command {
            None if runtime.mode == OutputMode::Human
                && runtime.stdout_tty
                && runtime.ci.is_none() =>
            {
                return Ok(Action::Ui(context));
            }
            None => (Method::Status, json!({"mine": false})),
            Some(Command::Ui) => return Ok(Action::Ui(context)),
            Some(Command::With(args)) => {
                // The command always gets this shell's env; the start leaves it
                // out when the lane's own should be reused. `with` takes no
                // `--env`, so the lane keeps the values it has.
                let env = environment();
                if send_env {
                    context.env = Some(env.clone());
                }
                let params = serde_json::to_value(Selection {
                    units: args.units.clone(),
                    profiles: args.profiles.clone(),
                    timeout_ms: Some(timeout_ms.unwrap_or(180_000)),
                    all_at_once: args.all_at_once,
                    events: start_events,
                    // What `--keep` leaves running stays, like a plain start's.
                    transient: !args.keep,
                    // The command runs under the profiles, with or without `--keep`.
                    needs_profile_settings: true,
                    // The start's id, so a Ctrl-C can end it in every output mode.
                    accepted: true,
                    ..Selection::default()
                })?;
                return Ok(Action::With(crate::WithPlan {
                    start: Request {
                        id: 0,
                        method: Method::Start,
                        params,
                        context,
                    },
                    command: args.command.clone(),
                    env,
                    logs_dir: args.logs_dir.clone(),
                    keep: args.keep,
                }));
            }
            Some(Command::Start(args)) => (
                Method::Start,
                start(&args.units, &args.profiles, args.all_at_once)?,
            ),
            Some(Command::Stop(args)) => (
                Method::Stop,
                selection(&args.units, None, &[], args.mine, false)?,
            ),
            Some(Command::Restart(args)) => {
                let mut params =
                    selection(&args.units, Some(&self.env), &[], false, args.all_at_once)?;
                if start_events {
                    params["events"] = json!(true);
                }
                (Method::Restart, params)
            }
            Some(Command::Reload(args)) => {
                let mut params = selection(&args.units, None, &[], false, args.all_at_once)?;
                if start_events {
                    params["events"] = json!(true);
                }
                (Method::Reload, params)
            }
            // The binary runs it before any of this: it needs no runtime, request or reporter.
            Some(Command::Status(args)) if args.statusline => {
                return Err(Error::Usage(
                    "status --statusline runs only as a status line command".into(),
                ));
            }
            Some(Command::Status(args)) => {
                if runtime.mode == OutputMode::Agent && args.watch && self.timeout.is_none() {
                    return Err(Error::Usage(
                        "agent status --watch requires --timeout (for example --timeout 30s)"
                            .into(),
                    ));
                }
                if args.lane.is_some() {
                    context.lane.clone_from(&args.lane);
                }
                (
                    Method::Status,
                    json!({"mine": args.mine, "watch": args.watch}),
                )
            }
            Some(Command::Logs(args)) => {
                if runtime.mode == OutputMode::Agent && args.follow && self.timeout.is_none() {
                    return Err(Error::Usage(
                        "agent logs --follow requires --timeout (for example --timeout 30s)".into(),
                    ));
                }
                let bounded = runtime.mode == OutputMode::Agent || !runtime.stdout_tty;
                if let Some(host) = &args.box_name {
                    let (lane, unit) = box_unit(args, self.lane.as_deref())?;
                    (
                        Method::RemoteLogs,
                        serde_json::to_value(devlanes_proto::remote::LogsParams {
                            host: host.clone(),
                            lane,
                            unit,
                            tail: args.tail.or(bounded.then_some(100)),
                            // Below the output budget, so the newest lines, their
                            // cursors and the hint to older ones all fit.
                            max_bytes: self
                                .budget
                                .or(bounded.then_some(crate::DEFAULT_BUDGET))
                                .map(|budget| budget / 4 * 3),
                            cursor: args.cursor.clone(),
                            since: args.since.clone(),
                            grep: args.grep.clone(),
                            level: args.level.clone(),
                            follow: args.follow,
                            styled: runtime.color,
                        })?,
                    )
                } else {
                    (
                        Method::Logs,
                        serde_json::to_value(crate::LaneLogQuery {
                            all: args.all,
                            query: LogQuery {
                                units: args.units.clone(),
                                tail: args
                                    .tail
                                    .or((bounded && args.head.is_none()).then_some(100)),
                                head: args.head,
                                max_bytes: self.budget.or(bounded.then_some(crate::DEFAULT_BUDGET)),
                                cursor: args.cursor.clone(),
                                since: args.since.clone(),
                                grep: args.grep.clone(),
                                level: args.level.clone(),
                                around: args.around.clone(),
                                context_lines: args
                                    .context_lines
                                    .unwrap_or(if args.around.is_some() { 3 } else { 0 }),
                                follow: args.follow,
                                mine: args.mine,
                                // Colors come along only where they are shown.
                                styled: runtime.color,
                            },
                        })?,
                    )
                }
            }
            Some(Command::Wait { target }) => (
                Method::Wait,
                json!({"target": target, "timeout_ms": timeout_ms, "events": wait_events}),
            ),
            Some(Command::Debug { command }) => match command {
                DebugCommand::Why { unit } => (Method::Why, json!({"unit": unit})),
                DebugCommand::Errors { since } => (Method::Errors, json!({"since": since})),
                DebugCommand::Events { follow } => {
                    if runtime.mode == OutputMode::Agent && *follow && self.timeout.is_none() {
                        return Err(Error::Usage(
                            "agent debug events --follow requires --timeout (for example --timeout 30s)"
                                .into(),
                        ));
                    }
                    (Method::Subscribe, json!({"follow": follow}))
                }
                DebugCommand::Top => (Method::Metrics, json!({})),
                DebugCommand::Freeze { lane } => {
                    if lane.is_some() {
                        context.lane.clone_from(lane);
                    }
                    (Method::DebugFreeze, json!({}))
                }
                DebugCommand::Thaw { lane } => {
                    if lane.is_some() {
                        context.lane.clone_from(lane);
                    }
                    (Method::DebugThaw, json!({}))
                }
                DebugCommand::Config => (Method::ConfigShow, json!({})),
                DebugCommand::Bundle {
                    to,
                    log_lines,
                    args,
                } => {
                    return Ok(Action::DebugBundle {
                        to: to.clone(),
                        log_lines: *log_lines,
                        args: args.clone(),
                        context,
                    });
                }
            },
            Some(Command::Run(args)) if args.list => (Method::TaskList, json!({})),
            Some(Command::Run(args)) => (
                Method::Run,
                json!({
                    "task": args.task, "detach": args.detach, "env": self.env.iter().cloned().collect::<BTreeMap<_,_>>(), "timeout_ms": timeout_ms
                }),
            ),
            Some(Command::Exec(args)) => (
                Method::Exec,
                serde_json::to_value(ExecParams {
                    name: args.name.clone(),
                    command: args.command.clone(),
                    env: self.env.iter().cloned().collect(),
                    pty: !args.no_pty,
                })?,
            ),
            Some(Command::Attach { unit }) => (Method::Attach, json!({"unit": unit})),
            Some(Command::Url { command }) => match command {
                UrlCommand::Print { unit } | UrlCommand::Open { unit } => {
                    (Method::Url, json!({"unit": unit}))
                }
                UrlCommand::Ls => (Method::Hosts, json!({})),
            },
            Some(Command::Env { command }) => match command {
                EnvCommand::Show { unit, explain } => {
                    (Method::Env, json!({"unit": unit, "explain": explain}))
                }
                EnvCommand::Export { unit, .. } | EnvCommand::Shell { unit } => {
                    (Method::Env, json!({"unit": unit}))
                }
            },
            Some(Command::Lane { command }) => match command {
                LaneCommand::Resume { all_at_once, .. } => (
                    Method::Resume,
                    json!({"timeout_ms": timeout_ms, "all_at_once": all_at_once, "events": start_events}),
                ),
                LaneCommand::Ls => (Method::LaneList, json!({})),
                LaneCommand::New {
                    name, start: true, ..
                } => {
                    let create = Box::new(Request {
                        id: 0,
                        method: Method::LaneNew,
                        params: json!({"name": name}),
                        context: context.clone(),
                    });
                    // The new lane has no env of its own (`SendsEnv::Always`).
                    context.env = send_env.then(environment);
                    return Ok(Action::LaneNewThenStart {
                        create,
                        start: Request {
                            id: 0,
                            method: Method::Start,
                            params: start(&[], &[], false)?,
                            context,
                        },
                    });
                }
                LaneCommand::New { name, .. } => (Method::LaneNew, json!({"name": name})),
                LaneCommand::Clean { lane, dry_run } => {
                    context.lane.clone_from(lane);
                    let method = if *dry_run {
                        Method::LaneCleanPlan
                    } else {
                        Method::LaneClean
                    };
                    (method, json!({"lane": lane}))
                }
                LaneCommand::Gc => (Method::LaneGc, json!({})),
            },
            Some(Command::Infra { command }) => match command {
                InfraCommand::Up => (Method::InfraUp, json!({})),
                InfraCommand::Down => (Method::InfraDown, json!({})),
                InfraCommand::Status => (Method::InfraStatus, json!({})),
                InfraCommand::Logs {
                    container,
                    tail,
                    follow,
                } => {
                    if runtime.mode == OutputMode::Agent && *follow && self.timeout.is_none() {
                        return Err(Error::Usage(
                            "agent infra logs --follow requires --timeout (for example --timeout 30s)"
                                .into(),
                        ));
                    }
                    (
                        Method::InfraLogs,
                        serde_json::to_value(devlanes_proto::InfraLogsParams {
                            container: container.clone(),
                            tail: Some(*tail),
                            follow: *follow,
                            // Colors come along only where they are shown.
                            styled: runtime.color,
                        })?,
                    )
                }
            },
            Some(Command::Config { command }) => match command {
                ConfigCommand::Check => (Method::ConfigCheck, json!({})),
                ConfigCommand::Get { key } => return Ok(Action::ConfigGet(key.clone())),
                ConfigCommand::Set { key, value } => {
                    return Ok(Action::ConfigSet {
                        key: key.clone(),
                        value: value.clone(),
                    });
                }
                ConfigCommand::Unset { key } => return Ok(Action::ConfigUnset(key.clone())),
            },
            Some(Command::Doctor(args)) if args.p2p => (Method::Doctor, json!({"p2p": true})),
            Some(Command::Doctor(_)) => (Method::Doctor, json!({})),
            Some(Command::Setup(args)) => {
                return Ok(Action::Setup(if args.remove {
                    SetupAction::Remove {
                        keep_ca: args.keep_ca,
                    }
                } else if args.check {
                    SetupAction::Check
                } else {
                    SetupAction::Apply { yes: self.yes }
                }));
            }
            Some(Command::Update(args)) => {
                return Ok(Action::Update(if args.check {
                    UpdateAction::Check
                } else if args.finish {
                    UpdateAction::Finish
                } else {
                    UpdateAction::Install { yes: self.yes }
                }));
            }
            Some(Command::Uninstall(args)) => {
                let data = if args.remove_data {
                    DataChoice::Remove
                } else if args.keep_data {
                    DataChoice::Keep
                } else {
                    DataChoice::Ask
                };
                return Ok(Action::Uninstall(UninstallAction {
                    data,
                    dry_run: args.dry_run,
                    context,
                }));
            }
            Some(Command::Daemon { command }) => match command {
                DaemonCommand::Start => return Ok(Action::DaemonStart),
                DaemonCommand::Status => (Method::DaemonStatus, json!({})),
                DaemonCommand::Stop => (Method::DaemonShutdown, json!({})),
                DaemonCommand::ResetState => (Method::DaemonResetState, json!({})),
                // One code per request. The short one opens no listener.
                DaemonCommand::Pair { short, ephemeral } => (
                    Method::RemotePair,
                    if *short {
                        json!({})
                    } else {
                        json!({"p2p_code": true, "ephemeral": ephemeral})
                    },
                ),
                DaemonCommand::Clients => (Method::RemoteClients, json!({})),
                DaemonCommand::Revoke { client } => {
                    (Method::RemoteRevoke, json!({"client": client}))
                }
                DaemonCommand::Restart => {
                    // The lanes that ran come back with this shell's env, as `lane resume`.
                    context.env = send_env.then(environment);
                    return Ok(Action::DaemonRestart(context));
                }
                DaemonCommand::Logs { follow, tail } => {
                    return Ok(Action::DaemonLogs {
                        follow: *follow,
                        tail: *tail,
                    });
                }
                DaemonCommand::Install => return Ok(Action::DaemonInstall),
                DaemonCommand::Uninstall => return Ok(Action::DaemonUninstall),
                DaemonCommand::Run => return Ok(Action::DaemonRun),
            },
            Some(Command::Remote { command }) => match command {
                RemoteCommand::Connect { host, .. } if is_cut_p2p_code(pasted(host)) => {
                    return Err(Error::Usage(
                        "this looks like a pairing code cut short. Copy the whole pairing code \
                         again from `devlanes daemon pair` on the box."
                            .into(),
                    ));
                }
                // A pairing code given where the short one goes would reach
                // the box as a wrong short code.
                RemoteCommand::Connect {
                    code: Some(code), ..
                } if devlanes_proto::remote::holds_p2p_code(pasted(code)) => {
                    return Err(Error::Usage(
                        "this is a pairing code. Run `devlanes remote connect <pairing-code>` \
                         without a box name or --code."
                            .into(),
                    ));
                }
                RemoteCommand::Connect {
                    host,
                    background,
                    code,
                    name,
                } => (
                    Method::Connect,
                    // A pairing code pasted from an agent's Markdown keeps its
                    // quotes or backticks, which would make it an SSH host.
                    match (is_p2p_code(pasted(host)), code, name) {
                        (true, Some(_), _) => {
                            return Err(Error::Usage(
                                "--code is for boxes reached over SSH or through a command. A \
                                 pairing code pairs without it."
                                    .into(),
                            ));
                        }
                        (true, None, name) => json!({
                            "p2p_code": pasted(host),
                            "name": name,
                            "background": background,
                        }),
                        (false, _, Some(_)) => {
                            return Err(Error::Usage(
                                "--name applies only when the argument is a pairing code. Pass \
                                 it with the pairing code from `devlanes daemon pair` on the box."
                                    .into(),
                            ));
                        }
                        (false, code, None) => json!({
                            "host": pasted(host),
                            "background": background,
                            "code": code,
                        }),
                    },
                ),
                RemoteCommand::Disconnect { host, forget } => (
                    Method::Disconnect,
                    if *forget {
                        json!({"host": host, "forget": true})
                    } else {
                        json!({"host": host})
                    },
                ),
                // A named box is kept by the client (`Cli::remote_ls_box`).
                RemoteCommand::Ls { .. } => (Method::HostList, json!({})),
                RemoteCommand::Sync => (Method::SyncStatus, json!({})),
                RemoteCommand::Use { host, lane, local } => (
                    Method::RemoteUse,
                    match local {
                        Some(lane) => json!({"lane": lane, "host": null}),
                        None => json!({"lane": lane, "host": host}),
                    },
                ),
            },
            Some(Command::Completions { shell }) => return Ok(Action::Completions(*shell)),
            Some(Command::Mcp(args)) => {
                return Ok(Action::Mcp {
                    read_only: args.read_only,
                    path: args.path.as_ref().map(|path| context.cwd.join(path)),
                    lane: self.lane.clone(),
                });
            }
            Some(Command::Tunnel { .. }) => return Ok(Action::Tunnel),
            Some(Command::Askpass { prompt }) => return Ok(Action::Askpass(prompt.clone())),
        };
        if send_env {
            context.env = Some(environment());
        }
        let request = Request {
            id: 0,
            method,
            params,
            context,
        };
        Ok(match &self.command {
            Some(Command::Stop(args)) if args.logs_dir.is_some() => Action::StopWithLogs {
                request,
                logs_dir: args.logs_dir.clone().unwrap_or_default(),
            },
            _ if let Some(forced) = self.start_in_ui(runtime) => {
                Action::StartUi { request, forced }
            }
            // Agents get the start result only; the TUI needs a person at a terminal.
            Some(Command::Start(args)) if args.attach && runtime.mode != OutputMode::Agent => {
                Action::RpcThenUi(request)
            }
            Some(Command::Lane {
                command: LaneCommand::New { start: false, .. },
            }) if runtime.can_prompt() && runtime.mode == OutputMode::Human && !runtime.quiet => {
                Action::RpcThenOfferStart(request)
            }
            Some(Command::Attach { unit })
                if runtime.mode == OutputMode::Agent && !runtime.stdin_tty =>
            {
                return Err(Error::Usage(format!(
                    "agent attach needs a terminal; read the output with {}",
                    crate::Hint::command([
                        "logs",
                        unit.as_deref().unwrap_or_default(),
                        "-f",
                        "--timeout",
                        "30s"
                    ])
                    .0
                )));
            }
            Some(Command::Attach { .. }) => Action::Attach(request),
            Some(Command::Url {
                command: UrlCommand::Open { .. },
            }) if runtime.mode != OutputMode::Agent => Action::Open(request),
            Some(Command::Env {
                command: EnvCommand::Export { shell, .. },
            }) => Action::ExportEnv {
                request,
                shell: *shell,
            },
            Some(Command::Env {
                command: EnvCommand::Shell { .. },
            }) => Action::Shell(request),
            _ => Action::Rpc(request),
        })
    }

    /// Whether this start runs inside the TUI, like mprocs: `start`, `restart`,
    /// `reload`, `lane resume` and `lane new --start` on a terminal in human output,
    /// outside CI, without `--no-ui`, `DEVLANES_NO_UI` or `-v`. `Some(true)` when
    /// `start --attach` asked for it, which also overrides `DEVLANES_NO_UI` and
    /// `tui.open_on_start: false`; the caller applies that config setting.
    pub fn start_in_ui(&self, runtime: &Runtime) -> Option<bool> {
        let (no_ui, forced) = match &self.command {
            Some(Command::Start(args)) => (args.no_ui, args.attach),
            Some(Command::Restart(args)) => (args.no_ui, false),
            Some(Command::Reload(args)) => (args.no_ui, false),
            Some(Command::Lane {
                command: LaneCommand::Resume { no_ui, .. },
            }) => (*no_ui, false),
            Some(Command::Lane {
                command:
                    LaneCommand::New {
                        start: true, no_ui, ..
                    },
            }) => (*no_ui, false),
            _ => return None,
        };
        // Verbose diagnostics go to stderr, which the TUI's screen would hide.
        (runtime.can_open_ui() && runtime.verbose == 0 && !no_ui && (forced || !runtime.no_ui))
            .then_some(forced)
    }

    /// The choice to offer when the command lacks the argument it needs, `None`
    /// when it has it (or needs none). `logs --mine`/`--all`, `run --list` and
    /// commands with a default (stop, env) never ask.
    pub fn missing_choice(&self) -> Option<crate::Choice> {
        use crate::ChoiceKind as K;
        let (command, kind, multi, method): (Vec<&'static str>, K, bool, Method) = match &self
            .command
        {
            Some(Command::Url {
                command: UrlCommand::Print { unit: None },
            }) => (vec!["url", "print"], K::Url, false, Method::Url),
            Some(Command::Url {
                command: UrlCommand::Open { unit: None },
            }) => (vec!["url", "open"], K::Url, false, Method::Url),
            Some(Command::Attach { unit: None }) => {
                (vec!["attach"], K::Running, false, Method::Attach)
            }
            Some(Command::Wait { target: None }) => (vec!["wait"], K::Target, false, Method::Wait),
            Some(Command::Debug {
                command: DebugCommand::Why { unit: None },
            }) => (vec!["debug", "why"], K::Unit, false, Method::Why),
            Some(Command::Logs(args)) if args.units.is_empty() && !args.mine && !args.all => {
                (vec!["logs"], K::Unit, true, Method::Logs)
            }
            Some(Command::Run(args)) if args.task.is_none() && !args.list => {
                (vec!["run"], K::Task, false, Method::Run)
            }
            Some(Command::Lane {
                command: LaneCommand::Clean { lane: None, .. },
            }) => (vec!["lane", "clean"], K::Lane, false, Method::LaneClean),
            _ => return None,
        };
        Some(crate::Choice {
            about: about(&command),
            command,
            kind,
            multi,
            method,
        })
    }

    /// Foreground tasks and with-owned commands have explicit interruption policies.
    pub fn interrupt_policy(&self, runtime: &Runtime) -> InterruptPolicy {
        if matches!(&self.command, Some(Command::With(_))) {
            return InterruptPolicy::ForwardCommandThenTeardown;
        }
        if matches!(&self.command, Some(Command::Run(args)) if !args.detach && !args.list) {
            if runtime.mode == OutputMode::Agent {
                return InterruptPolicy::StopTask;
            }
            if runtime.stdin_tty {
                return InterruptPolicy::ConfirmTaskStop;
            }
        }
        InterruptPolicy::Detach
    }

    /// `status --statusline`, which the binary answers without a runtime or reporter.
    pub fn statusline(&self) -> bool {
        matches!(&self.command, Some(Command::Status(args)) if args.statusline)
    }

    /// Whether this command sends the daemon this process's environment, for
    /// the CLI's request and for `devlanes mcp`, which reruns a `needs_env`
    /// answer with the login shell's env only when it does. `reload` keeps the
    /// env the lane has. `env` for one unit plans a lane that never started as
    /// a start from this shell would, and the lane's `env` sets the CA
    /// variables this shell does not; the daemon keeps neither. `lane new
    /// --start` and `daemon restart` start lanes whose env comes from this request.
    pub fn sends_env(&self) -> SendsEnv {
        match &self.command {
            Some(
                Command::Start(_)
                | Command::Restart(_)
                | Command::Exec(_)
                | Command::With(_)
                | Command::Lane {
                    command: LaneCommand::Resume { .. },
                }
                | Command::Env { .. },
            ) => SendsEnv::UnlessFromLane,
            Some(Command::Run(args)) if !args.list => SendsEnv::UnlessFromLane,
            Some(
                Command::Lane {
                    command: LaneCommand::New { start: true, .. },
                }
                | Command::Daemon {
                    command: DaemonCommand::Restart,
                },
            ) => SendsEnv::Always,
            _ => SendsEnv::No,
        }
    }

    /// The box `devlanes remote ls BOX` names. The daemon lists every box,
    /// and the client keeps this one ([`crate::box_of`]).
    pub fn remote_ls_box(&self) -> Option<&str> {
        match &self.command {
            Some(Command::Remote {
                command: RemoteCommand::Ls { host },
            }) => host.as_deref(),
            _ => None,
        }
    }

    /// Identifies commands whose JSON output is an NDJSON stream.
    pub fn streams(&self) -> bool {
        matches!(
            &self.command,
            Some(
                Command::Start(_)
                    | Command::With(_)
                    | Command::Restart(_)
                    | Command::Reload(_)
                    | Command::Wait { .. }
                    | Command::Debug {
                        command: DebugCommand::Events { .. }
                    }
                    | Command::Lane {
                        command: LaneCommand::New { start: true, .. }
                    }
            )
        ) || matches!(&self.command, Some(Command::Run(args)) if !args.list && !args.detach)
            || matches!(&self.command, Some(Command::Logs(args)) if args.follow)
            || matches!(
                &self.command,
                Some(Command::Infra {
                    command: InfraCommand::Logs { follow: true, .. }
                })
            )
            || matches!(&self.command, Some(Command::Status(args)) if args.watch)
    }

    /// Whether the result of this command, printed in `mode`, shows environment
    /// values hidden by [`devlanes_core::redact::Redactor::screen`]: `env show
    /// --explain`, whose table ends up in transcripts and bug reports, and
    /// `env show` in agent output, which `devlanes mcp` always uses. Plain
    /// `env show`, `--json` and `env export` keep real values for scripts and
    /// `eval`.
    pub fn hides_env_values(&self, mode: OutputMode) -> bool {
        match &self.command {
            Some(Command::Env {
                command: EnvCommand::Show { explain, .. },
            }) => *explain || mode == OutputMode::Agent,
            _ => false,
        }
    }

    /// Why this command cannot run for a caller without a terminal or shell
    /// (`devlanes mcp`): it opens a screen, reads a password or answer, follows
    /// output until interrupted because it has no `--timeout`, or prints lines
    /// only a shell can use. `None` when it can.
    pub fn terminal_only(&self) -> Option<&'static str> {
        let unbounded = self.timeout.is_none();
        let follow = "it follows output until interrupted; add --timeout, such as --timeout 30s";
        let Some(command) = &self.command else {
            return None;
        };
        match command {
            Command::Ui => Some("it opens the TUI; run devlanes status instead"),
            Command::Attach { .. } => {
                Some("it attaches a terminal to the unit; read its output with devlanes logs UNIT")
            }
            Command::Start(args) if args.attach => {
                Some("--attach opens the TUI; run the start without it")
            }
            Command::Status(args) if args.statusline => Some(
                "it is the line an editor or agent shows under its prompt; run devlanes status instead",
            ),
            Command::Logs(args) if args.follow && unbounded => Some(follow),
            Command::Status(args) if args.watch && unbounded => Some(follow),
            Command::Start(_)
            | Command::Stop(_)
            | Command::Restart(_)
            | Command::Reload(_)
            | Command::Status(_)
            | Command::Logs(_)
            | Command::Wait { .. }
            | Command::With(_)
            | Command::Run(_)
            | Command::Exec(_)
            | Command::Doctor(_)
            | Command::Remote { .. }
            | Command::Lane { .. }
            | Command::Url { .. }
            | Command::Config { .. } => None,
            Command::Debug { command } => match command {
                DebugCommand::Events { follow: true } if unbounded => Some(follow),
                DebugCommand::Events { .. }
                | DebugCommand::Why { .. }
                | DebugCommand::Errors { .. }
                | DebugCommand::Top
                | DebugCommand::Freeze { .. }
                | DebugCommand::Thaw { .. }
                | DebugCommand::Config
                | DebugCommand::Bundle { .. } => None,
            },
            Command::Env { command } => match command {
                EnvCommand::Shell { .. } => {
                    Some("it opens a subshell; read the variables with devlanes env show")
                }
                EnvCommand::Export { .. } => Some(
                    "it prints export lines for eval in a shell; read the variables with devlanes env show",
                ),
                EnvCommand::Show { .. } => None,
            },
            Command::Infra { command } => match command {
                InfraCommand::Logs { follow: true, .. } if unbounded => Some(follow),
                InfraCommand::Up
                | InfraCommand::Down
                | InfraCommand::Status
                | InfraCommand::Logs { .. } => None,
            },
            Command::Daemon { command } => match command {
                // `tail -F` underneath, which `--timeout` does not end.
                DaemonCommand::Logs { follow: true, .. } => {
                    Some("it follows the daemon log until interrupted; use --tail N instead")
                }
                DaemonCommand::Run => Some("the client starts the daemon itself"),
                DaemonCommand::Start
                | DaemonCommand::Status
                | DaemonCommand::Stop
                | DaemonCommand::Restart
                | DaemonCommand::Logs { .. }
                | DaemonCommand::Install
                | DaemonCommand::Uninstall
                | DaemonCommand::ResetState
                | DaemonCommand::Pair { .. }
                | DaemonCommand::Clients
                | DaemonCommand::Revoke { .. } => None,
            },
            Command::Setup(_) | Command::Update(_) | Command::Uninstall(_) => {
                Some("it asks questions and may ask for a password; run it in a terminal")
            }
            Command::Completions { .. } => {
                Some("it prints a script for a shell's startup file; run it in a terminal")
            }
            Command::Mcp(_) => Some("it is the MCP server itself"),
            Command::Tunnel { .. } | Command::Askpass { .. } => {
                Some("devlanes runs it itself for remote connections")
            }
        }
    }
}

impl Command {
    /// Whether the command starts a lane and asks the daemon to stream that
    /// start's events (`events` in its request) whenever its output wants
    /// them: human, plain and JSON output, or agent output with a JSON copy
    /// (`devlanes mcp`, which reports their `lane.phase` events as progress).
    pub fn streams_start_events(&self) -> bool {
        matches!(
            self,
            Self::Start(_)
                | Self::Restart(_)
                | Self::Reload(_)
                | Self::With(_)
                | Self::Lane {
                    command: LaneCommand::Resume { .. } | LaneCommand::New { start: true, .. }
                }
        )
    }

    /// Whether the command only reads: it starts, stops and changes nothing a later
    /// command would see (`devlanes mcp --read-only` runs only these). Every
    /// command is listed, so a new one does not compile until it is classified.
    pub fn is_read_only(&self) -> bool {
        match self {
            Self::Status(_) | Self::Logs(_) | Self::Wait { .. } => true,
            // `--p2p` contacts the relays, makes iroh ask the router to open
            // an inbound port when port mapping is on, and creates the key.
            Self::Doctor(args) => !args.p2p,
            Self::Run(args) => args.list,
            Self::Start(_)
            | Self::Stop(_)
            | Self::Restart(_)
            | Self::Reload(_)
            | Self::With(_)
            | Self::Exec(_)
            | Self::Attach { .. }
            | Self::Ui
            | Self::Setup(_)
            | Self::Update(_)
            | Self::Uninstall(_)
            | Self::Completions { .. }
            | Self::Mcp(_)
            | Self::Tunnel { .. }
            | Self::Askpass { .. } => false,
            Self::Lane { command } => match command {
                LaneCommand::Ls => true,
                LaneCommand::Clean { dry_run, .. } => *dry_run,
                LaneCommand::New { .. } | LaneCommand::Gc | LaneCommand::Resume { .. } => false,
            },
            Self::Debug { command } => match command {
                DebugCommand::Why { .. }
                | DebugCommand::Errors { .. }
                | DebugCommand::Events { .. }
                | DebugCommand::Top
                | DebugCommand::Config => true,
                // A bundle writes an archive and runs the commands it is given.
                DebugCommand::Freeze { .. }
                | DebugCommand::Thaw { .. }
                | DebugCommand::Bundle { .. } => false,
            },
            Self::Env { command } => match command {
                EnvCommand::Show { .. } | EnvCommand::Export { .. } => true,
                EnvCommand::Shell { .. } => false,
            },
            // `url open` only prints the URL in agent mode, which `devlanes mcp` uses.
            Self::Url { command } => match command {
                UrlCommand::Print { .. } | UrlCommand::Open { .. } | UrlCommand::Ls => true,
            },
            Self::Infra { command } => match command {
                InfraCommand::Status | InfraCommand::Logs { .. } => true,
                InfraCommand::Up | InfraCommand::Down => false,
            },
            Self::Config { command } => match command {
                ConfigCommand::Check | ConfigCommand::Get { .. } => true,
                ConfigCommand::Set { .. } | ConfigCommand::Unset { .. } => false,
            },
            Self::Remote { command } => match command {
                RemoteCommand::Ls { .. } | RemoteCommand::Sync => true,
                RemoteCommand::Connect { .. }
                | RemoteCommand::Disconnect { .. }
                | RemoteCommand::Use { .. } => false,
            },
            Self::Daemon { command } => match command {
                DaemonCommand::Status | DaemonCommand::Logs { .. } | DaemonCommand::Clients => true,
                DaemonCommand::Start
                | DaemonCommand::Stop
                | DaemonCommand::Restart
                | DaemonCommand::Install
                | DaemonCommand::Uninstall
                | DaemonCommand::ResetState
                | DaemonCommand::Pair { .. }
                | DaemonCommand::Revoke { .. }
                | DaemonCommand::Run => false,
            },
        }
    }
}

/// Whether a `remote connect` argument is a pairing code rather than a box
/// name: it starts with the pairing code prefix, in any case, and holds what
/// the daemon takes for a pairing code
/// ([`devlanes_proto::remote::holds_p2p_code`]). Text that holds one without
/// the prefix is sent as a host, which the daemon refuses without echoing it.
pub fn is_p2p_code(host: &str) -> bool {
    let prefix = devlanes_proto::remote::P2P_CODE_PREFIX;
    host.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        && devlanes_proto::remote::holds_p2p_code(host)
}

/// Whether a `remote connect` argument is the start of a pairing code cut
/// short: the prefix, then 40 or more base32 characters and nothing else,
/// and not a whole pairing code. Sent as a host, it would reach `ssh` and
/// `remote ls` with the box's key in it. Names that start like one, such as
/// SSH aliases like `dlp1productionbox`, are far shorter and stay names.
/// The TUI's connect form refuses the same text.
pub fn is_cut_p2p_code(host: &str) -> bool {
    let prefix = devlanes_proto::remote::P2P_CODE_PREFIX;
    host.len() >= prefix.len() + 40
        && !is_p2p_code(host)
        && host
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        && host[prefix.len()..]
            .chars()
            .all(|c| matches!(c.to_ascii_lowercase(), 'a'..='z' | '2'..='7'))
}

/// A `remote connect` argument without the whitespace, quotes and backticks
/// a copy from a terminal or from Markdown can bring along.
pub fn pasted(host: &str) -> &str {
    host.trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`'))
}

/// The subcommand path named by `args` (the command line without the program),
/// skipping flags and their values: `["url", "open"]` for `--lane x url open`.
pub fn command_path(args: &[String]) -> Vec<String> {
    let mut command = <Cli as clap::CommandFactory>::command();
    let mut path = Vec::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if let Some(flag) = arg.strip_prefix("--") {
            // A long flag that takes a value consumes the next word.
            let takes_value = !flag.contains('=')
                && command
                    .get_arguments()
                    .chain(<Cli as clap::CommandFactory>::command().get_arguments())
                    .any(|a| a.get_long() == Some(flag) && a.get_action().takes_values());
            if takes_value {
                args.next();
            }
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        match command.find_subcommand(arg) {
            Some(sub) => {
                path.push(arg.clone());
                command = sub.clone();
            }
            None => break,
        }
    }
    path
}

/// A clap usage error with the command's description after it, so a typo still
/// says what the command does: `<clap's message>\n\nurl open: Open a service's URL...`.
pub fn usage_error(message: &str, args: &[String]) -> String {
    let path = command_path(args);
    let names: Vec<&str> = path.iter().map(String::as_str).collect();
    let about = about(&names);
    let mut text = message.trim_end().to_owned();
    // A pairing code split by a paste is two arguments, and clap quotes the
    // one it did not expect. This text reaches the terminal and, through
    // `devlanes mcp`, the model. Only `remote` commands take pairing codes.
    // Any other command's error shows its arguments as they are.
    if names.first() == Some(&"remote") {
        for arg in args {
            let arg = pasted(arg);
            if devlanes_proto::remote::is_p2p_code_text(arg) {
                text = text.replace(arg, "<pairing-code>");
            }
        }
    }
    if !path.is_empty() && !about.is_empty() {
        text.push_str(&format!("\n\ndevlanes {}: {about}\n", names.join(" ")));
    } else {
        text.push('\n');
    }
    text
}

/// The one-line description of the subcommand at `path` (`["url", "open"]`).
pub fn about(path: &[&str]) -> String {
    let mut command = <Cli as clap::CommandFactory>::command();
    for name in path {
        match command.find_subcommand(name) {
            Some(sub) => command = sub.clone(),
            None => return String::new(),
        }
    }
    command
        .get_about()
        .map(ToString::to_string)
        .unwrap_or_default()
}

/// The box lane (`project@lane`) and unit name of `logs --box`, from
/// `project@lane:unit` or from `--lane` and a bare unit. The box knows
/// nothing of this machine's projects, and reads one exact unit.
fn box_unit(args: &LogArgs, lane: Option<&str>) -> Result<(String, String), Error> {
    let usage = |message: &str| Err(Error::Usage(message.into()));
    let [unit] = args.units.as_slice() else {
        return usage("--box reads one unit, such as acme@4:web");
    };
    if args.follow && args.cursor.is_some() {
        return usage("--cursor cannot be used with --follow and --box");
    }
    if args
        .cursor
        .as_deref()
        .is_some_and(|cursor| !cursor.starts_with("before:"))
    {
        return usage(
            "with --box, --cursor takes the before: cursor of a truncated page, for older lines",
        );
    }
    let (lane, name) = match unit.rsplit_once(':') {
        Some((named, name)) => {
            if lane.is_some_and(|lane| lane != named) {
                return usage("--lane names another lane than the unit; give the lane once");
            }
            (Some(named), name)
        }
        None => (lane, unit.as_str()),
    };
    if name.starts_with('+') || name.contains(['*', '?', '[']) {
        return usage("--box takes a unit's name, not a glob or +tag");
    }
    let Some(lane) = lane.filter(|lane| lane.contains('@') && !name.is_empty()) else {
        return usage(
            "with --box, name the unit with its box lane as project@lane:unit, such as acme@4:web",
        );
    };
    let number = lane.rsplit_once('@').map_or("", |(_, number)| number);
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return usage(
            "with --box, the lane is the box's project@number, such as acme@4; devlanes remote ls BOX --output json lists them",
        );
    }
    Ok((lane.into(), name.into()))
}

/// Validates assignment names before building an explicit override map.
fn parse_env(value: &str) -> Result<(String, String), String> {
    let (key, value) = value.split_once('=').ok_or("expected KEY=VALUE")?;
    if key.is_empty() || key.contains('\0') || value.contains('\0') {
        return Err("environment assignment contains an empty name or NUL".into());
    }
    Ok((key.into(), value.into()))
}

/// Accepts milliseconds, seconds, minutes, or hours; bare numbers mean seconds.
fn parse_duration(value: &str) -> Result<Duration, String> {
    let (number, scale) = if let Some(n) = value.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = value.strip_suffix('s') {
        (n, 1_000)
    } else if let Some(n) = value.strip_suffix('m') {
        (n, 60_000)
    } else if let Some(n) = value.strip_suffix('h') {
        (n, 3_600_000)
    } else {
        (value, 1_000)
    };
    number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|n| *n > 0)
        .map(Duration::from_millis)
        .ok_or_else(|| "expected a positive duration, such as 30s or 2m".into())
}

/// Reserves enough output room for an actionable truncation notice.
fn parse_budget(value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| *n >= 256)
        .ok_or_else(|| "budget must be at least 256 bytes".into())
}
