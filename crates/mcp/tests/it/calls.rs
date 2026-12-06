//! Tool calls: what runs, with which flags, env and directory, and what comes
//! back.

use std::time::Duration;

use devlanes_cli::sponsor::AGENT;
use rmcp::{
    model::{
        CallToolRequestParams, ClientRequest, NumberOrString, ProgressToken, Request,
        RequestMetaObject,
    },
    service::PeerRequestOptions,
};
use serde_json::{Value, json};

use crate::{LIMIT, Lifecycle, TestClient, connect, failed, settled, stops_ticking, text, ticked};

#[tokio::test]
/// A call runs the binary with `--output agent` and `DEVLANES_ENV_FROM_LANE`,
/// returns its output as text and its JSON with the view in `structuredContent`.
async fn a_call_runs_the_command() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |_| {}).await;
        let result = harness.call_with("status", json!({})).await;
        assert!(!failed(&result), "{}", text(&result));
        assert_eq!(text(&result), "ran --output agent status\n");
        let structured = result.structured_content.expect("structured content");
        assert_eq!(structured["command"], "status");
        assert_eq!(structured["args"], json!(["status"]));
        assert_eq!(structured["exit_code"], 0);
        assert_eq!(structured["view"], "lane");
        assert_eq!(structured["card"], 1);
        assert_eq!(structured["data"]["items"][0]["reference"], "acme@1");
        assert_eq!(structured["data_truncated"], false);
        assert_eq!(structured["read_only"], false);
        assert_eq!(
            structured["cwd"],
            json!(harness.dir.path().display().to_string())
        );
        let run = &harness.runs()[0];
        assert_eq!(run["from_lane"], "1");
        assert_eq!(run["json_out"], true);
        assert_eq!(run["ai_agent"], "claude-code");
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// Under `--read-only` every result says so, so the cards hide their buttons.
async fn read_only_results_say_so() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.read_only = true;
        })
        .await;
        let result = harness.call_with("status", json!({})).await;
        assert!(!failed(&result), "{}", text(&result));
        assert_eq!(
            result.structured_content.expect("structured content")["read_only"],
            true
        );
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A nonzero exit is `isError`; stderr follows stdout in the text.
async fn a_failed_command_is_an_error() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_EXIT".into(), "3".into());
        })
        .await;
        let result = harness.call_with("stop", json!({"units": ["api"]})).await;
        assert!(failed(&result));
        let structured = result.structured_content.expect("structured content");
        assert_eq!(structured["exit_code"], 3);
        assert_eq!(structured["view"], Value::Null);
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// Blocking commands get the host's timeout; codex waits less than Claude Code.
/// An agent named by the environment keeps its own name.
async fn blocking_commands_get_the_hosts_timeout() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(
            TestClient::new().named("codex-mcp-client"),
            Lifecycle::Initialize,
            |config| {
                config.agent_detected = true;
            },
        )
        .await;
        harness
            .call_with("restart", json!({"units": ["api"]}))
            .await;
        harness
            .call_with("with", json!({"command": ["pnpm", "test"]}))
            .await;
        harness
            .call_with("wait", json!({"target": "api", "timeout": "5s"}))
            .await;
        assert_eq!(
            harness.lines(),
            [
                "--output agent restart api --timeout 50s",
                "--output agent with --timeout 50s -- pnpm test",
                "--output agent wait api --timeout=5s",
            ]
        );
        assert_eq!(harness.runs()[0]["ai_agent"], Value::Null);
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// Claude Code's `MCP_TOOL_TIMEOUT` in the server's environment sets the
/// limit, and a client the server does not know gets 55 s.
async fn the_hosts_tool_timeout_sets_the_limit() {
    tokio::time::timeout(LIMIT, async {
        let claude = connect(
            TestClient::new().named("claude-code"),
            Lifecycle::Initialize,
            |config| {
                config.agent_detected = true;
                config
                    .env
                    .insert("MCP_TOOL_TIMEOUT".into(), "600000".into());
            },
        )
        .await;
        claude.call_with("start", json!({})).await;
        let other = connect(
            TestClient::new().named("acme-client"),
            Lifecycle::Initialize,
            |config| {
                config.agent_detected = true;
            },
        )
        .await;
        other.call_with("start", json!({})).await;
        assert_eq!(claude.lines(), ["--output agent start --timeout 590s"]);
        assert_eq!(other.lines(), ["--output agent start --timeout 55s"]);
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// The directory: the call's cwd first, then `--path`; `--lane` adds the flag.
async fn calls_run_where_asked() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.lane = Some("acme@2".into());
        })
        .await;
        let sub = harness.dir.path().join("sub");
        std::fs::create_dir(&sub).expect("sub");
        harness.call_with("status", json!({"cwd": "sub"})).await;
        harness.call_with("status", json!({})).await;
        let runs = harness.runs();
        assert_eq!(runs[0]["args"], json!(["--output", "agent", "status"]));
        assert_eq!(
            std::fs::canonicalize(runs[0]["cwd"].as_str().unwrap_or_default()).ok(),
            std::fs::canonicalize(&sub).ok()
        );
        assert_eq!(
            runs[1]["args"],
            json!(["--output", "agent", "status", "--lane", "acme@2"])
        );
        let other = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.path = Some(sub.clone());
        })
        .await;
        other.call_with("status", json!({})).await;
        assert_eq!(
            std::fs::canonicalize(other.runs()[0]["cwd"].as_str().unwrap_or_default()).ok(),
            std::fs::canonicalize(&sub).ok()
        );
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// `needs_env`: the call runs again with the server's env and says so.
async fn a_lane_without_env_gets_the_servers() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_NEEDS_ENV".into(), "1".into());
        })
        .await;
        let result = harness.call_with("start", json!({})).await;
        assert!(!failed(&result), "{}", text(&result));
        assert!(
            text(&result).contains("got the environment of the devlanes mcp server"),
            "{}",
            text(&result)
        );
        // Nothing failed, so there is nothing to fix.
        assert!(
            !text(&result).contains("devlanes restart"),
            "{}",
            text(&result)
        );
        let from_lane: Vec<Value> = harness
            .runs()
            .iter()
            .map(|run| run["from_lane"].clone())
            .collect();
        assert_eq!(from_lane, [json!("1"), Value::Null]);
        // The second run gets what is left of the 170 s for Claude Code.
        let lines = harness.lines();
        assert_eq!(lines[0], "--output agent start --timeout 170s");
        let left: u64 = lines[1]
            .strip_prefix("--output agent start --timeout ")
            .and_then(|left| left.strip_suffix('s'))
            .and_then(|left| left.parse().ok())
            .unwrap_or_else(|| panic!("{}", lines[1]));
        assert!((150..170).contains(&left), "{left}");
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// `reload` sends no env, so a lane without one is not run again and gets no
/// note about an environment it did not get.
async fn a_reload_without_env_is_not_run_again() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_NEEDS_ENV".into(), "1".into());
        })
        .await;
        let result = harness.call_with("reload", json!({})).await;
        assert!(failed(&result));
        assert!(!text(&result).contains("note:"), "{}", text(&result));
        assert_eq!(harness.runs().len(), 1);
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// Terminal-only commands, follows without `--timeout`, parse errors and
/// arguments a tool does not take are refused without running anything;
/// `--help` is answered from the parser.
async fn refusals_run_nothing() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |_| {}).await;
        for (args, says) in [
            (&["ui"][..], "TUI"),
            (&["attach", "api"], "logs"),
            (&["env", "shell"], "env show"),
            (&["env", "export"], "env show"),
            (&["start", "--attach"], "--attach"),
            (&["setup"], "terminal"),
            (&["update"], "terminal"),
            (&["uninstall"], "terminal"),
            (&["completions", "bash"], "terminal"),
            (&["mcp"], "MCP server"),
            (&["status", "--watch"], "--timeout"),
            (&["debug", "events", "-f"], "--timeout"),
            (&["infra", "logs", "db", "-f"], "--timeout"),
            (&["daemon", "logs", "-f"], "--tail"),
            (&["no-such-command"], "no-such-command"),
        ] {
            let result = harness.call("devlanes", args).await;
            assert!(failed(&result), "{args:?} was not refused");
            assert!(text(&result).contains(says), "{args:?}: {}", text(&result));
        }
        for (tool, arguments, says) in [
            (
                "logs",
                json!({"units": ["api"], "follow": true}),
                "--timeout",
            ),
            ("with", json!({"command": ["devlanes", "ui"]}), "TUI"),
            ("stop", json!({"units": ["--all"]}), "read as a flag"),
            ("logs", json!({"unit": "api"}), "takes no argument unit"),
            ("exec", json!({"name": "web"}), "needs command"),
            ("logs", json!({"tail": "many"}), "--tail"),
        ] {
            let result = harness.call_with(tool, arguments.clone()).await;
            assert!(failed(&result), "{tool} {arguments} was not refused");
            assert!(
                text(&result).contains(says),
                "{tool} {arguments}: {}",
                text(&result)
            );
        }
        let help = harness.call("devlanes", &["logs", "--help"]).await;
        assert!(!failed(&help));
        assert!(text(&help).contains("--cursor"), "{}", text(&help));
        assert!(harness.runs().is_empty(), "ran {:?}", harness.lines());
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A start with a progress token reports each phase its own command writes
/// while the command still runs, and the phase events stay out of the
/// result's data.
async fn starts_report_progress_from_their_command() {
    tokio::time::timeout(LIMIT, async {
        let gate = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("gate");
        let address = gate.local_addr().expect("gate address").to_string();
        let client = TestClient::new();
        let progress = client.progress.clone();
        let progressed = client.progressed.clone();
        let harness = connect(client, Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_PHASES_GATE".into(), address);
        })
        .await;
        let mut params = CallToolRequestParams::new("start");
        params.meta = Some(RequestMetaObject::with_progress_token(ProgressToken(
            NumberOrString::String("start-1".into()),
        )));
        let seen = || progress.lock().map(|seen| seen.clone()).unwrap_or_default();
        // The command wrote its first phase and waits on the gate until the
        // client has it.
        let release = async {
            let (mut command, _) = gate.accept().await.expect("the command waits");
            progressed.notified().await;
            assert_eq!(seen(), ["acme@1 infra started"]);
            tokio::io::AsyncWriteExt::write_all(&mut command, b"1")
                .await
                .expect("release");
        };
        let (result, ()) = tokio::join!(harness.client.call_tool(params), release);
        let result = result.expect("call");
        assert!(!failed(&result), "{}", text(&result));
        assert_eq!(
            seen(),
            [
                "acme@1 infra started",
                "acme@1 infra done",
                "acme@1 services started"
            ]
        );
        let structured = result.structured_content.expect("structured content");
        assert_eq!(
            structured["data"],
            json!({"ran": ["--output", "agent", "start", "--timeout", "170s"]})
        );
        assert_eq!(harness.lines(), ["--output agent start --timeout 170s"]);
    })
    .await
    .expect("in time");
}

/// Sends a call of `tool` with `arguments` that the test cancels.
async fn cancellable(
    harness: &crate::Harness,
    tool: &'static str,
    arguments: Value,
) -> rmcp::service::RequestHandle<rmcp::RoleClient> {
    let params = CallToolRequestParams::new(tool)
        .with_arguments(serde_json::from_value(arguments).expect("args"));
    harness
        .client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(Request::new(params)),
            PeerRequestOptions::no_options(),
        )
        .await
        .expect("sent")
}

#[tokio::test]
/// `notifications/cancelled` stops the running command, and the call settles.
async fn cancelling_stops_the_command() {
    tokio::time::timeout(LIMIT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let ticks = dir.path().join("ticks");
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_SLEEP_MS".into(), "20000".into());
            config
                .env
                .insert("FAKE_TICKS".into(), ticks.display().to_string());
        })
        .await;
        let handle = cancellable(&harness, "run", json!({"task": "build"})).await;
        ticked(&ticks, 2).await;
        handle.cancel(Some("test".into())).await.expect("cancel");
        settled(&harness.server, Duration::from_secs(15)).await;
        stops_ticking(&ticks, Duration::from_secs(10)).await;
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A cancelled `with` settles even when a process its command started keeps
/// stdout open, and that process does not outlive the call.
async fn cancelling_ends_what_the_command_left_running() {
    tokio::time::timeout(LIMIT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let ticks = dir.path().join("grandchild");
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_SLEEP_MS".into(), "20000".into());
            config
                .env
                .insert("FAKE_GRANDCHILD_TICKS".into(), ticks.display().to_string());
        })
        .await;
        let handle = cancellable(&harness, "with", json!({"command": ["pnpm", "test"]})).await;
        ticked(&ticks, 2).await;
        handle.cancel(Some("test".into())).await.expect("cancel");
        settled(&harness.server, Duration::from_secs(15)).await;
        stops_ticking(&ticks, Duration::from_secs(10)).await;
    })
    .await
    .expect("in time");
}

#[tokio::test]
#[cfg(windows)]
/// A process the command started in a process group of its own, which the
/// Ctrl-Break does not reach, ends with the command's job after a cancel.
async fn cancelling_ends_what_left_the_process_group() {
    tokio::time::timeout(LIMIT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let ticks = dir.path().join("grandchild");
        let stop = dir.path().join("stop");
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_SLEEP_MS".into(), "20000".into());
            config
                .env
                .insert("FAKE_GRANDCHILD_TICKS".into(), ticks.display().to_string());
            config
                .env
                .insert("FAKE_GRANDCHILD_STOP".into(), stop.display().to_string());
            config
                .env
                .insert("FAKE_GRANDCHILD_NEW_GROUP".into(), "1".into());
        })
        .await;
        /// Stops the grandchild when the test ends, also when the job did not.
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            /// Creates the file the grandchild stops at.
            fn drop(&mut self) {
                let _ = std::fs::write(&self.0, "");
            }
        }
        let _cleanup = Cleanup(stop);
        let handle = cancellable(&harness, "with", json!({"command": ["pnpm", "test"]})).await;
        ticked(&ticks, 2).await;
        handle.cancel(Some("test".into())).await.expect("cancel");
        settled(&harness.server, Duration::from_secs(15)).await;
        stops_ticking(&ticks, Duration::from_secs(10)).await;
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A command that exits while a process it started in the background holds
/// its stdout returns at once with what it printed.
async fn a_background_process_does_not_hold_the_result() {
    tokio::time::timeout(LIMIT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let ticks = dir.path().join("grandchild");
        let stop = dir.path().join("stop");
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config
                .env
                .insert("FAKE_GRANDCHILD_TICKS".into(), ticks.display().to_string());
            config
                .env
                .insert("FAKE_GRANDCHILD_STOP".into(), stop.display().to_string());
        })
        .await;
        let started = std::time::Instant::now();
        let result = harness.call("devlanes", &["url", "open", "web"]).await;
        // The result comes 0.5 s after the command exits; the background
        // process holds the pipe for 60 s unless told to stop.
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
        assert!(!failed(&result), "{}", text(&result));
        assert!(text(&result).contains("ran --output agent url open web"));
        // A command that ended by itself leaves its background process running.
        ticked(&ticks, crate::ticks(&ticks) + 2).await;
        // The test's own cleanup.
        std::fs::write(&stop, "").expect("stop");
        stops_ticking(&ticks, Duration::from_secs(10)).await;
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// When the client leaves while a call runs, the server stops its command
/// before it stops serving, well before the 5 s rmcp would wait for the call
/// and before a host kills the server (the TypeScript SDK after 2 s).
async fn leaving_stops_running_commands() {
    tokio::time::timeout(LIMIT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let ticks = dir.path().join("ticks");
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_SLEEP_MS".into(), "20000".into());
            config
                .env
                .insert("FAKE_TICKS".into(), ticks.display().to_string());
        })
        .await;
        let _handle = cancellable(&harness, "with", json!({"command": ["pnpm", "test"]})).await;
        ticked(&ticks, 2).await;
        let crate::Harness {
            client,
            served,
            server,
            ..
        } = harness;
        let left = std::time::Instant::now();
        let _ = client.cancel().await;
        served.await.expect("served");
        assert!(
            left.elapsed() < Duration::from_secs(2),
            "{:?}",
            left.elapsed()
        );
        assert_eq!(server.running_commands(), 0);
        stops_ticking(&ticks, Duration::from_secs(5)).await;
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// The app-only tools run JSON commands and return their documents. With a
/// box linked, a snapshot of every lane adds `remote ls`; one of a lane does not.
async fn app_tools_return_json() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(
            TestClient::new().with_ui(),
            Lifecycle::Initialize,
            |config| {
                config.env.insert("FAKE_HOSTS".into(), "1".into());
            },
        )
        .await;
        let snapshot = harness
            .call_with("app_snapshot", json!({"lane": "acme@1", "metrics": true}))
            .await;
        let structured = snapshot.structured_content.expect("structured content");
        assert_eq!(structured["status"]["items"][0]["reference"], "acme@1");
        assert_eq!(structured["top"], json!({"lanes": []}));
        assert_eq!(structured["hosts"], Value::Null);
        let board = harness.call_with("app_snapshot", json!({})).await;
        let structured = board.structured_content.expect("structured content");
        assert_eq!(structured["hosts"]["items"][0]["host"], "hetzner");
        assert_eq!(structured["top"], Value::Null);
        let logs = harness
            .call_with(
                "app_logs",
                json!({"units": ["acme@1:api"], "tail": 50, "grep": "error"}),
            )
            .await;
        let structured = logs.structured_content.expect("structured content");
        assert_eq!(structured["logs"]["items"][0]["text"], "hello");
        let action = harness
            .call_with(
                "app_action",
                json!({"action": "stop", "target": "acme@1:api"}),
            )
            .await;
        let structured = action.structured_content.expect("structured content");
        assert_eq!(structured["exit_code"], 0);
        assert_eq!(
            structured["data"],
            json!({"ran": ["--output", "agent", "stop", "acme@1:api"]})
        );
        assert_eq!(structured["read_only"], false);
        assert_eq!(
            harness.lines(),
            [
                "--output json status acme@1",
                "--output json debug top --lane acme@1",
                "--output json status",
                "--output json remote ls",
                "--output json logs acme@1:api --tail=50 --grep=error",
                "--output agent stop acme@1:api",
            ]
        );
        // What the cards poll never starts a daemon; the rest may.
        let no_spawn: Vec<Value> = harness
            .runs()
            .iter()
            .map(|run| run["no_spawn"].clone())
            .collect();
        assert_eq!(
            no_spawn,
            [
                json!("1"),
                json!("1"),
                json!("1"),
                json!("1"),
                Value::Null,
                Value::Null
            ]
        );
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// Without a daemon, a snapshot says so and starts none.
async fn snapshots_without_a_daemon() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(
            TestClient::new().with_ui(),
            Lifecycle::Initialize,
            |config| {
                config.env.insert("FAKE_STOPPED".into(), "1".into());
                config.read_only = true;
            },
        )
        .await;
        let snapshot = harness
            .call_with("app_snapshot", json!({"metrics": true}))
            .await;
        assert!(!failed(&snapshot), "{}", text(&snapshot));
        assert_eq!(
            snapshot.structured_content.expect("structured content"),
            json!({"status": null, "top": null, "hosts": null, "daemon": "stopped", "newest_card": {}, "read_only": true})
        );
        assert_eq!(harness.lines(), ["--output json status"]);
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A lane, unit or target that starts with `-` would be a flag: the app tools
/// refuse it and run nothing.
async fn app_tools_refuse_flags_as_values() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new().with_ui(), Lifecycle::Initialize, |_| {}).await;
        for (tool, arguments) in [
            ("app_snapshot", json!({"lane": "--help"})),
            ("app_logs", json!({"units": ["api", "-f"]})),
            ("app_action", json!({"action": "stop", "target": "--all"})),
        ] {
            let result = harness.call_with(tool, arguments).await;
            assert!(failed(&result), "{tool}");
            assert!(
                text(&result).contains("not a lane or unit"),
                "{}",
                text(&result)
            );
            assert_eq!(
                result.structured_content.expect("structured content")["read_only"],
                false
            );
        }
        assert!(harness.runs().is_empty(), "ran {:?}", harness.lines());
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// Only clients that show the cards may call the tools the cards use.
async fn app_tools_need_a_client_with_cards() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |_| {}).await;
        for (tool, arguments) in [
            (
                "app_action",
                json!({"action": "stop", "target": "acme@1:api"}),
            ),
            ("app_snapshot", json!({})),
        ] {
            let refused = harness
                .client
                .call_tool(
                    CallToolRequestParams::new(tool)
                        .with_arguments(serde_json::from_value(arguments).expect("args")),
                )
                .await;
            assert!(refused.is_err(), "{tool}: {refused:?}");
        }
        assert!(harness.runs().is_empty(), "ran {:?}", harness.lines());
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A cwd that does not exist is an error result, not a protocol error.
async fn a_missing_cwd_is_an_error_result() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |_| {}).await;
        let result = harness
            .call_with("status", json!({"cwd": "no/such/dir"}))
            .await;
        assert!(failed(&result));
        assert!(text(&result).contains("could not run"), "{}", text(&result));
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A peer-to-peer connection's address stays out of the result, in the JSON
/// and in the text, also as the connection's `address`; its kind, scope and
/// latency stay. An SSH client's address, which has no path, stays, and so
/// does an address that only starts like a hidden one. A loopback path's
/// address leaves the JSON but not the text, where the ports a mirror binds
/// show the same address. Only the address decides that: one that is not
/// loopback leaves the text even when its `scope` says `same_machine`. The
/// sponsor notice of a pairing keeps its address in both.
async fn connection_addresses_stay_out_of_results() {
    tokio::time::timeout(LIMIT, async {
        let path = json!({"kind": "direct", "address": "192.168.1.2:41641", "scope": "local_network", "relay": null, "rtt_ms": 3});
        let local = json!({"kind": "direct", "address": "127.0.0.1:41642", "scope": "same_machine", "relay": null, "rtt_ms": 0});
        let mislabelled = json!({"kind": "direct", "address": "192.168.1.30:41643", "scope": "same_machine", "relay": null, "rtt_ms": 0});
        let data = json!({"items": [
            {"name": "laptop", "connections": [{"address": "192.168.1.2", "path": path}]},
            {"name": "desk", "connections": [{"address": "192.168.1.25"}]},
            {"name": "here", "connections": [{"address": "127.0.0.1", "path": local}]},
            {"name": "mislabelled", "connections": [{"address": "192.168.1.30", "path": mislabelled}]},
        ], "sponsor_notice": AGENT});
        let stdout = format!(
            "client laptop connected for 5m from 192.168.1.2 via 192.168.1.2:41641\n\
             client desk connected for 2m from 192.168.1.25\n\
             port 5432 is not mirrored because binding it on 127.0.0.1 failed\n\
             client mislabelled connected for 1m from 192.168.1.30\n{AGENT}\n"
        );
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_DATA".into(), data.to_string());
            config.env.insert("FAKE_STDOUT".into(), stdout);
        })
        .await;
        let result = harness.call("devlanes", &["daemon", "clients"]).await;
        assert!(!failed(&result), "{}", text(&result));
        assert_eq!(
            text(&result),
            format!(
                "client laptop connected for 5m from [address hidden] via [address hidden]\n\
                 client desk connected for 2m from 192.168.1.25\n\
                 port 5432 is not mirrored because binding it on 127.0.0.1 failed\n\
                 client mislabelled connected for 1m from [address hidden]\n{AGENT}\n"
            )
        );
        let structured = result.structured_content.expect("structured content");
        assert_eq!(structured["data"]["sponsor_notice"], AGENT);
        let items = &structured["data"]["items"];
        assert_eq!(
            items[0]["connections"][0],
            json!({"address": null, "path": {"kind": "direct", "address": null, "scope": "local_network", "relay": null, "rtt_ms": 3}})
        );
        assert_eq!(items[1]["connections"][0]["address"], "192.168.1.25");
        assert_eq!(
            items[2]["connections"][0],
            json!({"address": null, "path": {"kind": "direct", "address": null, "scope": "same_machine", "relay": null, "rtt_ms": 0}})
        );
        assert_eq!(items[3]["connections"][0]["address"], Value::Null);
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// JSON output over 256 KiB stays out of `structuredContent`, which says so.
async fn large_data_is_left_out() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_LARGE".into(), "1".into());
        })
        .await;
        let result = harness.call_with("lane_ls", json!({})).await;
        assert!(!failed(&result), "{}", text(&result));
        assert!(text(&result).contains("over 256 KiB"), "{}", text(&result));
        let structured = result.structured_content.expect("structured content");
        assert_eq!(structured["data"], Value::Null);
        assert_eq!(structured["data_truncated"], true);
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// `with` asks for the lane's env too; on `needs_env` it runs again with the
/// server's, so the lane's own env is never replaced without a note.
async fn with_reuses_the_lanes_env() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_NEEDS_ENV".into(), "1".into());
            config.env.insert("FAKE_STREAM".into(), "1".into());
        })
        .await;
        let result = harness
            .call_with("with", json!({"command": ["pnpm", "test"]}))
            .await;
        assert!(!failed(&result), "{}", text(&result));
        assert!(
            text(&result).contains("got the environment of the devlanes mcp server"),
            "{}",
            text(&result)
        );
        let from_lane: Vec<Value> = harness
            .runs()
            .iter()
            .map(|run| run["from_lane"].clone())
            .collect();
        assert_eq!(from_lane, [json!("1"), Value::Null]);
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// The known Codex gap: Codex gives MCP servers no `CODEX_THREAD_ID`, so the
/// command learns the agent from the client's name and has no session.
async fn codex_calls_have_the_agent_but_no_session() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(
            TestClient::new().named("codex-mcp-client"),
            Lifecycle::Initialize,
            |_| {},
        )
        .await;
        harness.call_with("status", json!({})).await;
        let run = &harness.runs()[0];
        assert_eq!(run["ai_agent"], "codex");
        assert_eq!(run["codex_thread_id"], Value::Null);
        let agent = is_ai_agent::detect_with(
            |name| (name == "AI_AGENT").then(|| "codex".to_owned()),
            |_| false,
        )
        .expect("detected");
        assert_eq!(agent.id.as_str(), "codex");
        assert_eq!(agent.session_id, None);
    })
    .await
    .expect("in time");
}
