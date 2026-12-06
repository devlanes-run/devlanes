//! Commands that need the user's consent ask through elicitation before they
//! run, and run with `--yes` only after a yes.

use rmcp::model::ElicitationAction;
use serde_json::json;

use crate::{LIMIT, Lifecycle, TestClient, connect, failed, text};

/// The consent list of the plan.
const ASKING: &[&[&str]] = &[
    &["lane", "clean", "2"],
    &["lane", "gc"],
    &["daemon", "pair"],
    &["daemon", "stop"],
    &["daemon", "restart"],
    &["daemon", "reset-state"],
    &["daemon", "revoke", "laptop"],
    &["remote", "connect", "box"],
    &["remote", "disconnect", "box"],
    &["remote", "disconnect", "box", "--forget"],
    &["config", "set", "remote.require_pairing", "false"],
    &["config", "unset", "remote.require_pairing"],
    &["doctor", "--p2p"],
];

/// The command lines the fake ran for `args`, without the dry runs and the
/// `remote ls` a disconnect question reads throwaway boxes from.
fn ran(harness: &crate::Harness) -> Vec<String> {
    harness
        .lines()
        .into_iter()
        .filter(|line| !line.ends_with("--dry-run") && !line.ends_with("remote ls"))
        .collect()
}

#[tokio::test]
/// After a yes each command runs once, with `--yes`; `lane clean` shows what
/// its dry run lists in the question.
async fn accepted_commands_run_with_yes() {
    tokio::time::timeout(LIMIT, async {
        for args in ASKING {
            let harness = connect(
                TestClient::new().answering(ElicitationAction::Accept),
                Lifecycle::Initialize,
                |_| {},
            )
            .await;
            let result = harness.call("devlanes", args).await;
            assert!(!failed(&result), "{args:?}: {}", text(&result));
            let questions = harness.handler.questions();
            assert_eq!(questions.len(), 1, "{args:?}");
            assert!(questions[0].contains(&args.join(" ")), "{}", questions[0]);
            assert_eq!(
                ran(&harness),
                [format!("--output agent {} --yes", args.join(" "))]
            );
            if args[0] == "lane" && args[1] == "clean" {
                assert!(
                    questions[0].contains("would delete the data of lane 2"),
                    "{}",
                    questions[0]
                );
            }
        }
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A disconnect question says that a throwaway box loses its synced folders
/// also when `remote ls` fails, here because no daemon runs, and when the
/// client cannot ask and the agent relays the question.
async fn a_disconnect_question_warns_when_the_boxes_are_unknown() {
    tokio::time::timeout(LIMIT, async {
        for (args, note) in [
            (
                &["remote", "disconnect", "box"][..],
                "If it is a throwaway box, this machine forgets it and deletes the folders synced from it.",
            ),
            (
                &["remote", "disconnect"][..],
                "If any of them is a throwaway box, this machine forgets it and deletes the folders synced from it.",
            ),
        ] {
            let asking = connect(
                TestClient::new().answering(ElicitationAction::Decline),
                Lifecycle::Initialize,
                |config| {
                    config.env.insert("FAKE_STOPPED".into(), "1".into());
                },
            )
            .await;
            asking.call("devlanes", args).await;
            let questions = asking.handler.questions();
            assert!(questions[0].contains(note), "{}", questions[0]);
            let unasked = connect(TestClient::new(), Lifecycle::Initialize, |_| {}).await;
            let result = unasked.call("devlanes", args).await;
            assert!(text(&result).contains(note), "{}", text(&result));
        }
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// After a no, or without elicitation, nothing runs and the result says why.
async fn declined_or_unasked_commands_do_not_run() {
    tokio::time::timeout(LIMIT, async {
        for args in ASKING {
            let declining = connect(
                TestClient::new().answering(ElicitationAction::Decline),
                Lifecycle::Initialize,
                |_| {},
            )
            .await;
            let result = declining.call("devlanes", args).await;
            assert!(failed(&result));
            assert!(text(&result).contains("declined"), "{}", text(&result));
            assert!(
                ran(&declining).is_empty(),
                "{args:?}: {:?}",
                declining.lines()
            );
            let unasked = connect(TestClient::new(), Lifecycle::Initialize, |_| {}).await;
            let result = unasked.call("devlanes", args).await;
            assert!(failed(&result));
            assert!(
                text(&result).contains("ask the user, then rerun with --yes"),
                "{}",
                text(&result)
            );
            assert!(
                unasked.lines().is_empty(),
                "{args:?}: {:?}",
                unasked.lines()
            );
        }
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A question the user dismissed is reported as cancelled, not declined, and
/// nothing runs.
async fn cancelled_questions_run_nothing() {
    tokio::time::timeout(LIMIT, async {
        for lifecycle in [Lifecycle::Initialize, Lifecycle::Discover] {
            let harness = connect(
                TestClient::new().answering(ElicitationAction::Cancel),
                lifecycle,
                |_| {},
            )
            .await;
            let result = harness.call("devlanes", &["daemon", "stop"]).await;
            assert!(failed(&result));
            assert!(text(&result).contains("cancelled"), "{}", text(&result));
            assert!(!text(&result).contains("declined"), "{}", text(&result));
            assert!(harness.lines().is_empty(), "{:?}", harness.lines());
        }
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// The tools of commands that ask ask the same way, and say how to answer
/// in their own terms when the client cannot ask.
async fn named_tools_ask_too() {
    tokio::time::timeout(LIMIT, async {
        for (tool, arguments, line) in [
            ("lane_clean", json!({"lane": "2"}), "lane clean 2"),
            ("daemon_pair", json!({}), "daemon pair"),
        ] {
            let accepting = connect(
                TestClient::new().answering(ElicitationAction::Accept),
                Lifecycle::Initialize,
                |_| {},
            )
            .await;
            let result = accepting.call_with(tool, arguments.clone()).await;
            assert!(!failed(&result), "{tool}: {}", text(&result));
            assert_eq!(accepting.handler.questions().len(), 1, "{tool}");
            assert_eq!(ran(&accepting), [format!("--output agent {line} --yes")]);
            let declining = connect(
                TestClient::new().answering(ElicitationAction::Decline),
                Lifecycle::Initialize,
                |_| {},
            )
            .await;
            let result = declining.call_with(tool, arguments.clone()).await;
            assert!(failed(&result) && text(&result).contains("declined"));
            assert!(ran(&declining).is_empty(), "{:?}", declining.lines());
            let unasked = connect(TestClient::new(), Lifecycle::Initialize, |_| {}).await;
            let result = unasked.call_with(tool, arguments.clone()).await;
            assert!(failed(&result));
            assert!(
                text(&result).contains(&format!("then call {tool} again with yes: true")),
                "{}",
                text(&result)
            );
            assert!(unasked.lines().is_empty(), "{:?}", unasked.lines());
            let mut agreed = arguments;
            agreed["yes"] = json!(true);
            let result = unasked.call_with(tool, agreed).await;
            assert!(!failed(&result), "{tool}: {}", text(&result));
            assert_eq!(unasked.lines(), [format!("--output agent {line} --yes")]);
        }
    })
    .await
    .expect("in time");
}

/// A whole pairing code for a box on documentation addresses, with the
/// first `direct` address, or none.
fn real_p2p_code(direct: &[&str]) -> String {
    devlanes_transport::P2pCode {
        addr: devlanes_transport::PeerAddr {
            id: devlanes_transport::PeerId(std::array::from_fn(|index| (index * 7 + 26) as u8)),
            relay: Some("https://relay.example.invalid".into()),
            direct: direct
                .iter()
                .map(|addr| addr.parse().expect("socket address"))
                .collect(),
        },
        secret: devlanes_transport::P2pCodeSecret([9; 16]),
        ephemeral: false,
    }
    .encode()
}

#[tokio::test]
/// A whole pairing code names its box in the question: `p2p:` and the
/// first 8 hex digits of its key, never an address, which whoever wrote the
/// code chose. The pairing code itself is never in it. A damaged one keeps
/// the question that names no box.
async fn the_question_names_the_box_in_a_p2p_code() {
    tokio::time::timeout(LIMIT, async {
        let with_address = real_p2p_code(&["192.0.2.4:4242", "[2001:db8::1]:4243"]);
        let damaged = format!("{}a", &with_address[..with_address.len() - 1]);
        for (p2p_code, question) in [
            (
                with_address.clone(),
                "Pair with the box p2p:1a21282f and mirror its lanes here?",
            ),
            (
                real_p2p_code(&[]),
                "Pair with the box p2p:1a21282f and mirror its lanes here?",
            ),
            (
                damaged,
                "Pair with the box this pairing code names and mirror its lanes here?",
            ),
        ] {
            let harness = connect(
                TestClient::new().answering(ElicitationAction::Decline),
                Lifecycle::Initialize,
                |_| {},
            )
            .await;
            harness
                .call("devlanes", &["remote", "connect", &p2p_code])
                .await;
            let questions = harness.handler.questions();
            assert!(
                questions
                    .first()
                    .is_some_and(|asked| asked.contains(question)),
                "{questions:?}"
            );
            assert!(!questions[0].contains(&p2p_code[4..40]), "{}", questions[0]);
            assert!(!questions[0].contains("192.0.2.4"), "{}", questions[0]);
        }
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// Pairing peer to peer asks about the box in the pairing code without
/// showing the pairing code, a secret, and runs with it after a yes. Neither
/// the result's structured content nor a declined answer shows it, nor a
/// usage error about half of it. Only the box of a remote command is
/// hidden: a URL with a run like a pairing code, a lane name or a program's
/// argument of such letters is shown whole.
async fn a_p2p_code_is_never_shown_in_the_question() {
    tokio::time::timeout(LIMIT, async {
        // Made up: right prefix and letters, nothing a box would accept.
        let p2p_code = format!("dlp1{}", "example".repeat(20));
        let harness = connect(
            TestClient::new().answering(ElicitationAction::Accept),
            Lifecycle::Initialize,
            |_| {},
        )
        .await;
        let result = harness
            .call("devlanes", &["remote", "connect", &p2p_code])
            .await;
        assert!(!failed(&result), "{}", text(&result));
        let questions = harness.handler.questions();
        assert_eq!(questions.len(), 1);
        assert!(
            questions[0].contains("Pair with the box this pairing code names")
                && questions[0].contains("devlanes remote connect <pairing-code>"),
            "{}",
            questions[0]
        );
        assert!(!questions[0].contains(&p2p_code), "{}", questions[0]);
        assert_eq!(
            ran(&harness),
            [format!("--output agent remote connect {p2p_code} --yes")]
        );
        // `data` is the fake's echo of what it ran, which a real connect
        // does not print; the server's own fields must not hold the pairing
        // code.
        let structured = result.structured_content.clone().unwrap_or_default();
        assert!(
            !structured["args"].to_string().contains(&p2p_code),
            "{structured}"
        );
        assert!(
            structured["args"]
                .as_array()
                .is_some_and(|args| args.iter().any(|arg| arg == "<pairing-code>")),
            "{structured}"
        );

        let declining = connect(
            TestClient::new().answering(ElicitationAction::Decline),
            Lifecycle::Initialize,
            |_| {},
        )
        .await;
        let result = declining
            .call("devlanes", &["remote", "connect", &p2p_code])
            .await;
        assert!(failed(&result));
        assert!(!text(&result).contains(&p2p_code), "{}", text(&result));

        // A pairing code split in two by a paste is a usage error that does not
        // quote the second half back to the model.
        let (first, second) = p2p_code.split_at(70);
        let result = declining
            .call("devlanes", &["remote", "connect", first, second])
            .await;
        assert!(failed(&result));
        assert!(!text(&result).contains(second), "{}", text(&result));

        // Text that only contains a run like a pairing code is shown whole: hiding
        // it would hide what the user agrees to.
        let url = format!("https://relay.example.invalid/{}", "a".repeat(64));
        let asking = connect(
            TestClient::new().answering(ElicitationAction::Accept),
            Lifecycle::Initialize,
            |_| {},
        )
        .await;
        asking
            .call("devlanes", &["config", "set", "remote.relays", &url])
            .await;
        let questions = asking.handler.questions();
        assert!(
            questions.first().is_some_and(
                |question| question.contains(&url) && !question.contains("<pairing-code>")
            ),
            "{questions:?}"
        );

        // Text like a pairing code anywhere but a remote command's box is shown
        // whole: a lane to clean, a program's argument.
        let lane = "b".repeat(64);
        let cleaning = connect(
            TestClient::new().answering(ElicitationAction::Accept),
            Lifecycle::Initialize,
            |_| {},
        )
        .await;
        cleaning.call("devlanes", &["lane", "clean", &lane]).await;
        let questions = cleaning.handler.questions();
        assert!(
            questions.first().is_some_and(
                |question| question.contains(&lane) && !question.contains("<pairing-code>")
            ),
            "{questions:?}"
        );
        let file = "c".repeat(64);
        let running = connect(TestClient::new(), Lifecycle::Initialize, |_| {}).await;
        let result = running
            .call("devlanes", &["exec", "--name", "x", "--", "rm", &file])
            .await;
        let structured = result.structured_content.clone().unwrap_or_default();
        assert!(
            structured["args"]
                .as_array()
                .is_some_and(|args| args.iter().any(|arg| arg == file.as_str())),
            "{structured}"
        );

        // The question asked again for a command's own confirmation.
        let confirming = connect(
            TestClient::new().answering(ElicitationAction::Accept),
            Lifecycle::Initialize,
            |config| {
                config.env.insert("FAKE_CONFIRM".into(), "1".into());
            },
        )
        .await;
        let result = confirming
            .call("devlanes", &["remote", "use", &p2p_code, "acme@0"])
            .await;
        assert!(!failed(&result), "{}", text(&result));
        let questions = confirming.handler.questions();
        assert!(
            questions
                .iter()
                .any(|question| question.contains("devlanes remote use <pairing-code> acme@0")),
            "{questions:?}"
        );
        assert!(
            questions
                .iter()
                .all(|question| !question.contains(&p2p_code)),
            "{questions:?}"
        );
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A tool that only reads never answers a command's own question with a yes.
async fn reading_tools_do_not_confirm() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(
            TestClient::new().answering(ElicitationAction::Accept),
            Lifecycle::Initialize,
            |config| {
                config.env.insert("FAKE_CONFIRM".into(), "1".into());
            },
        )
        .await;
        let result = harness.call_with("status", json!({})).await;
        assert!(failed(&result));
        assert!(harness.handler.questions().is_empty());
        assert_eq!(harness.lines(), ["--output agent status"]);
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// An agent that passes `--yes` asked the user itself.
async fn yes_from_the_agent_runs_directly() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(
            TestClient::new().answering(ElicitationAction::Decline),
            Lifecycle::Initialize,
            |_| {},
        )
        .await;
        let result = harness
            .call("devlanes", &["lane", "clean", "2", "--yes"])
            .await;
        assert!(!failed(&result), "{}", text(&result));
        assert!(harness.handler.questions().is_empty());
        assert_eq!(harness.lines(), ["--output agent lane clean 2 --yes"]);
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A command that exits 2 asking for `--yes` (a task with `confirm:`) is asked
/// about and run again after a yes; without elicitation the result says to ask.
async fn confirmation_required_is_asked_and_rerun() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(
            TestClient::new().answering(ElicitationAction::Accept),
            Lifecycle::Initialize,
            |config| {
                config.env.insert("FAKE_CONFIRM".into(), "1".into());
            },
        )
        .await;
        let result = harness.call_with("run", json!({"task": "deploy"})).await;
        assert!(!failed(&result), "{}", text(&result));
        assert!(harness.handler.questions()[0].contains("deploy now?"));
        assert_eq!(
            harness.lines(),
            [
                "--output agent run deploy",
                "--output agent run deploy --yes"
            ]
        );
        let unasked = connect(TestClient::new(), Lifecycle::Initialize, |config| {
            config.env.insert("FAKE_CONFIRM".into(), "1".into());
        })
        .await;
        let result = unasked.call_with("run", json!({"task": "deploy"})).await;
        assert!(failed(&result));
        assert!(
            text(&result).contains("ask the user, then call run again with yes: true"),
            "{}",
            text(&result)
        );
        let result = unasked.call("devlanes", &["run", "deploy"]).await;
        assert!(
            text(&result).contains("ask the user, then rerun with --yes"),
            "{}",
            text(&result)
        );
        assert_eq!(
            unasked.lines(),
            ["--output agent run deploy", "--output agent run deploy"]
        );
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// On 2026-07-28 the question travels in an `InputRequiredResult`, and the
/// client's second call carries the answer.
async fn discover_clients_answer_by_calling_again() {
    tokio::time::timeout(LIMIT, async {
        let accepting = connect(
            TestClient::new().answering(ElicitationAction::Accept),
            Lifecycle::Discover,
            |_| {},
        )
        .await;
        let result = accepting.call("devlanes", &["daemon", "stop"]).await;
        assert!(!failed(&result), "{}", text(&result));
        assert_eq!(accepting.handler.questions().len(), 1);
        assert_eq!(accepting.lines(), ["--output agent daemon stop --yes"]);
        let declining = connect(
            TestClient::new().answering(ElicitationAction::Decline),
            Lifecycle::Discover,
            |_| {},
        )
        .await;
        let result = declining.call("devlanes", &["daemon", "stop"]).await;
        assert!(failed(&result));
        assert!(declining.lines().is_empty(), "{:?}", declining.lines());
    })
    .await
    .expect("in time");
}

#[tokio::test]
/// A yes whose request state the server did not give for this command line
/// is no answer: the server asks the user again.
async fn a_yes_for_another_command_asks_again() {
    tokio::time::timeout(LIMIT, async {
        let harness = connect(
            TestClient::new().answering(ElicitationAction::Decline),
            Lifecycle::Discover,
            |_| {},
        )
        .await;
        let mut params = rmcp::model::CallToolRequestParams::new("devlanes").with_arguments(
            serde_json::from_value(serde_json::json!({"args": ["daemon", "stop"]})).expect("args"),
        );
        params.input_responses = Some(
            [(
                "consent".to_owned(),
                serde_json::json!({"action": "accept"}),
            )]
            .into_iter()
            .collect(),
        );
        params.request_state = Some("--yes 0000000000000000".into());
        let result = harness.client.call_tool(params).await.expect("call");
        assert!(failed(&result), "{}", text(&result));
        assert_eq!(harness.handler.questions().len(), 1);
        assert!(harness.lines().is_empty(), "{:?}", harness.lines());
    })
    .await
    .expect("in time");
}
