//! Infra containers: Docker stats reach `status` and `metrics`, `ready` checks
//! gate the infra phase, and `infra.hosts` routes reach the proxy.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use devlanes_daemon::integrations::{InfraEventKind, RouteEntry, RouteSink};
use devlanes_metrics::{Error, MetricsSource, Sample, SampleRequest, Subject, unix_ms};
use devlanes_proto::{LaneSummary, Method, Page};
use serde_json::{Value, json};

use crate::{LIMIT, Setup, cx, harness, repo, temp};

const CONFIG: &str = r#"project: demo
infra:
  containers:
    db: { image: "postgres:16", ports: { pg: 5432 }, per_lane: true }
services:
  api: { run: sleep }
"#;

/// Reports 2.5% CPU and 1000 bytes for every requested container and keeps the
/// requests it saw.
#[derive(Default)]
struct FakeDocker {
    requests: Mutex<Vec<SampleRequest>>,
}

#[async_trait]
impl MetricsSource for FakeDocker {
    /// `docker`, like the real collector.
    fn name(&self) -> &'static str {
        "docker"
    }

    /// One fixed reading per container target.
    async fn sample(&self, request: &SampleRequest) -> Result<Vec<Sample>, Error> {
        if let Ok(mut requests) = self.requests.lock() {
            requests.push(request.clone());
        }
        let ts_ms = unix_ms(std::time::SystemTime::now());
        Ok(request
            .containers
            .iter()
            .map(|target| Sample {
                subject: Subject::Container {
                    project: target.project,
                    lane: target.lane,
                    id: target.id.clone(),
                },
                cpu_percent: 2.5,
                footprint_bytes: 1000,
                rss_bytes: 1000,
                ts_ms,
            })
            .collect())
    }
}

/// Keeps the last published route snapshot.
#[derive(Default)]
struct Recorded(Mutex<Vec<RouteEntry>>);

impl RouteSink for Recorded {
    fn publish(&self, routes: Vec<RouteEntry>) {
        if let Ok(mut last) = self.0.lock() {
            *last = routes;
        }
    }
}

/// A lane whose `db` container (fake infra: published as `5432`) has `ready`.
fn ready_config(ready: &str) -> String {
    format!(
        "project: demo\ninfra:\n  containers:\n    db: {{ image: \"postgres:16\", ports: {{ \"5432\": 5432 }}, per_lane: true, ready: {ready} }}\nservices:\n  api: {{ run: sleep, ready: started }}\n"
    )
}

#[tokio::test(flavor = "multi_thread")]
/// A container's `ready` gates the infra phase: a passing `cmd` or `log` check
/// lets services start, a failing one fails the start with
/// `container_not_ready` before any service spawns. `${{ env.X }}` in a
/// container field reads the shell's variable whatever its case on Windows.
async fn container_ready_gates_the_infra_phase() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        for (name, ready, passes) in [
            ("cmd-ok", r#"{ cmd: "true" }"#, true),
            ("cmd-fails", r#"{ cmd: "false", timeout: 1s }"#, false),
            // Read from the shell in its own spelling, which Windows ignores.
            (
                "log",
                r#"{ log: "${{ env.Ready_Text }}", timeout: 5s }"#,
                true,
            ),
            (
                "log-missing",
                r#"{ log: "never printed", timeout: 1s }"#,
                false,
            ),
        ] {
            let main = repo(&tmp.path, name, &ready_config(ready));
            let h = harness(
                &tmp.path.join(format!("home-{name}")),
                Setup {
                    infra: true,
                    ..Setup::default()
                },
            )
            .await;
            *h.infra.logs.lock().expect("logs") =
                vec!["database system is ready to accept connections".into()];
            let mut env = crate::client_env();
            env.insert("Ready_Text".into(), "ready to accept".into());
            let context = devlanes_proto::Context {
                env: Some(env),
                ..cx(&main)
            };
            let started = h.call(Method::Start, json!({}), context).await;
            if passes {
                let started = started.expect("start");
                assert_eq!(started["ready"], true, "{name}: {started}");
            } else {
                let error = started.expect_err(name);
                assert_eq!(error.code, "container_not_ready", "{name}: {error:?}");
                assert_eq!(error.data["container"], "db");
                assert!(
                    h.runner.journal.entries().is_empty(),
                    "{name}: no service spawned"
                );
            }
            h.call(Method::Stop, json!({}), cx(&main))
                .await
                .expect("stop");
            h.close().await;
        }
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A missing `infra.compose` file fails `start` with the located
/// `config_error` that `config check` reports, before the infra provider runs.
async fn a_missing_compose_file_fails_the_start_before_docker() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let config = "project: demo\ninfra:\n  compose: missing.yml\nservices:\n  api: { run: sleep, ready: started }\n";
        let main = repo(&tmp.path, "r", config);
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        let check = h
            .call(Method::ConfigCheck, json!({}), cx(&main))
            .await
            .expect_err("config check");
        let error = h
            .call(Method::Start, json!({}), cx(&main))
            .await
            .expect_err("start");
        assert_eq!(error.code, "config_error", "{error:?}");
        assert_eq!(error.data["message"], check.data["message"], "{error:?}");
        assert_eq!(error.data["line"], 3, "{error:?}");
        assert!(h.infra.calls.entries().is_empty(), "docker was not reached");
        h.close().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// `config check` holds `infra.<name>` against the Compose services too, so the
/// misspelled name `exec` refuses is reported where its hint sends the user.
async fn config_check_reports_a_misspelled_compose_service() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let config = "project: demo\ninfra:\n  compose: compose.yaml\nglobal_env:\n  CACHE_URL: \"redis://127.0.0.1:${{ infra.dbb.port }}\"\nservices:\n  api: { run: sleep, ready: started }\n";
        let main = repo(&tmp.path, "r", config);
        std::fs::write(main.join("compose.yaml"), "services: {}\n").expect("compose");
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        let error = h
            .call(Method::ConfigCheck, json!({}), cx(&main))
            .await
            .expect_err("dbb is not declared");
        assert_eq!(error.code, "config_error", "{error:?}");
        assert_eq!(error.data["line"], 5, "{error:?}");
        let message = error.data["message"].as_str().unwrap_or_default();
        assert!(message.contains("global_env.CACHE_URL"), "{message}");
        assert!(message.contains("`dbb`"), "{message}");
        assert!(message.contains("did you mean `db`"), "{message}");
        h.close().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// `infra.hosts` object entries route to the named published port with their
/// `fallback` and `host_header`, like service hosts.
async fn infra_host_objects_keep_port_fallback_and_host_header() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let config = r#"project: demo
infra:
  containers:
    db: { image: "postgres:16", ports: { "5432": 5432 }, per_lane: true }
  hosts:
    db:
      - "db.${{ lane.domain }}"
      - { host: "*.db.${{ lane.domain }}", port: "5432", fallback: true, host_header: upstream }
services:
  api: { run: sleep, ready: started }
"#;
        let main = repo(&tmp.path, "r", config);
        let routes = Arc::new(Recorded::default());
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                routes: Some(routes.clone()),
                ..Setup::default()
            },
        )
        .await;
        h.call(Method::Start, json!({}), cx(&main))
            .await
            .expect("start");
        let published = routes.0.lock().expect("routes").clone();
        let plain = published
            .iter()
            .find(|r| r.host == "db.demo.localhost")
            .expect("plain route");
        assert!(!plain.fallback && !plain.host_header_upstream);
        let wildcard = published
            .iter()
            .find(|r| r.host == "*.db.demo.localhost")
            .expect("object route");
        assert!(
            wildcard.fallback && wildcard.host_header_upstream,
            "{wildcard:?}"
        );
        assert_eq!(wildcard.port, plain.port);
        assert_eq!(wildcard.unit, "db");
        // Status lists the container's proxied URL; the wildcard has none.
        let status = h
            .call(Method::Status, json!({}), cx(&main))
            .await
            .expect("status");
        let lanes: Page<LaneSummary> = serde_json::from_value(status).expect("page");
        let db = lanes.items[0]
            .containers
            .iter()
            .find(|container| container.name == "db")
            .expect("db");
        assert_eq!(db.urls.len(), 1, "{:?}", db.urls);
        assert!(
            db.urls[0].starts_with("https://db.demo.localhost"),
            "{:?}",
            db.urls
        );
        h.call(Method::Stop, json!({}), cx(&main))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// The sampler asks for the lane's own container with its lane and the shared one
/// without; `status` shows the readings on the lane's containers and `metrics`
/// lists them under the lane or `<project> (shared)`.
async fn infra_containers_are_sampled() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "r", CONFIG);
        let docker = Arc::new(FakeDocker::default());
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                metrics: vec![docker.clone()],
                ..Setup::default()
            },
        )
        .await;
        h.call(Method::Start, json!({}), cx(&main))
            .await
            .expect("start");

        let metrics = h
            .call(Method::Metrics, json!({}), cx(&main))
            .await
            .expect("metrics");
        let request = docker
            .requests
            .lock()
            .ok()
            .and_then(|requests| requests.last().cloned())
            .expect("sampled");
        let mut targets: Vec<(String, bool)> = request
            .containers
            .iter()
            .map(|target| (target.id.clone(), target.lane.is_some()))
            .collect();
        targets.sort();
        assert_eq!(
            targets,
            [
                ("demo-cache-1".to_owned(), false),
                ("demo-lane0-db-1".to_owned(), true)
            ]
        );
        let mut containers: Vec<(&str, &str)> = metrics["units"]
            .as_array()
            .expect("units")
            .iter()
            .filter(|unit| unit["kind"] == "container")
            .filter_map(|unit| Some((unit["lane"].as_str()?, unit["unit"].as_str()?)))
            .collect();
        containers.sort_unstable();
        assert_eq!(containers, [("demo (shared)", "cache"), ("demo@0", "db")]);

        let status = h
            .call(Method::Status, json!({}), cx(&main))
            .await
            .expect("status");
        let lanes: Page<LaneSummary> = serde_json::from_value(status).expect("page");
        let db = lanes.items[0]
            .containers
            .iter()
            .find(|container| container.name == "db")
            .expect("db");
        assert_eq!((db.cpu_percent, db.memory_bytes), (Some(2.5), Some(1000)));
        assert!(!db.shared);
        let json: Value = serde_json::to_value(db).expect("json");
        assert_eq!(json["memory_bytes"], 1000);

        h.call(Method::Stop, json!({}), cx(&main))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// Shared containers show in every lane of the project, idle ones included,
/// with `hidden` from `infra.hidden`; a lane's own containers only in that lane.
async fn shared_containers_show_in_every_lane() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let config = CONFIG.replace(
            "infra:\n  containers:\n",
            "infra:\n  hidden: [cache]\n  containers:\n    cache: { image: \"redis:7\", ports: { \"6379\": 6379 } }\n",
        );
        let main = repo(&tmp.path, "r", &config);
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        h.call(Method::Start, json!({}), cx(&main))
            .await
            .expect("start");
        h.call(Method::LaneNew, json!({"name": "idle"}), cx(&main))
            .await
            .expect("second lane");
        let status = h
            .call(Method::Status, json!({}), cx(&main))
            .await
            .expect("status");
        let lanes: Page<LaneSummary> = serde_json::from_value(status).expect("page");
        let names = |reference: &str| -> Vec<(String, bool, bool)> {
            let lane = lanes
                .items
                .iter()
                .find(|lane| lane.reference == reference)
                .expect(reference);
            let mut names: Vec<_> = lane
                .containers
                .iter()
                .map(|c| (c.name.clone(), c.shared, c.hidden))
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            names("demo@0"),
            [("cache".into(), true, true), ("db".into(), false, false)]
        );
        assert_eq!(names("demo@1"), [("cache".into(), true, true)]);
        h.call(Method::Stop, json!({}), cx(&main))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}

/// Unix ms of the fake infra's log line `n`.
fn fake_ms(n: u64) -> u64 {
    1_767_225_600_000 + n * 1000
}

/// The texts of a log page.
fn texts(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|line| line["text"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
/// `infra.logs` reads the lane's container by its Docker name: the last
/// `tail` lines with Docker's timestamps and colors on request; a shared
/// container works from any lane, a lane that never started finds it through
/// the provider, and an unknown name lists the containers there are.
async fn infra_logs_reads_the_lanes_container() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "r", CONFIG);
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        *h.infra.logs.lock().expect("logs") =
            vec!["one".into(), "two".into(), "\x1b[31mthree\x1b[0m".into()];
        h.call(Method::Start, json!({}), cx(&main))
            .await
            .expect("start");

        let page = h
            .call(
                Method::InfraLogs,
                json!({"container": "db", "tail": 2, "styled": true}),
                cx(&main),
            )
            .await
            .expect("logs");
        assert_eq!(texts(&page), ["two", "three"]);
        let items = page["items"].as_array().expect("items");
        assert_eq!(items[0]["unit"], "db");
        assert_eq!(items[0]["seq"], 1);
        assert_eq!(items[0]["timestamp_ms"], fake_ms(1));
        assert!(items[0].get("styled").is_none(), "{page}");
        assert_eq!(items[1]["styled"], "\x1b[31mthree\x1b[0m\x1b[0m");
        assert_eq!(page["truncated"], true);
        assert!(
            h.infra
                .log_requests
                .entries()
                .contains(&"demo-lane0-db-1 tail=Some(2) follow=false".to_owned()),
            "{:?}",
            h.infra.log_requests.entries()
        );

        let plain = h
            .call(Method::InfraLogs, json!({"container": "db"}), cx(&main))
            .await
            .expect("default tail");
        assert_eq!(texts(&plain), ["one", "two", "three"]);
        assert!(plain["items"][2].get("styled").is_none());
        assert_eq!(plain["truncated"], false);

        h.call(Method::LaneNew, json!({"name": "idle"}), cx(&main))
            .await
            .expect("second lane");
        let idle = devlanes_proto::Context {
            lane: Some("demo@1".into()),
            ..cx(&main)
        };
        h.call(
            Method::InfraLogs,
            json!({"container": "cache"}),
            idle.clone(),
        )
        .await
        .expect("shared container");
        h.call(Method::InfraLogs, json!({"container": "db"}), idle)
            .await
            .expect("container found by the provider");
        let requests = h.infra.log_requests.entries();
        assert!(
            requests.iter().any(|r| r.starts_with("demo-cache-1 "))
                && requests.iter().any(|r| r.starts_with("demo-lane1-db-1 ")),
            "{requests:?}"
        );

        let missing = h
            .call(Method::InfraLogs, json!({"container": "nope"}), cx(&main))
            .await
            .expect_err("unknown container");
        assert_eq!(missing.code, "not_found");
        assert_eq!(missing.data["candidates"], json!(["cache", "db"]));
        h.call(Method::Stop, json!({}), cx(&main))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A service with several replicas merges their lines by time, each prefixed
/// with its replica.
async fn infra_logs_merge_replicas() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "r", CONFIG);
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        *h.infra.db_replicas.lock().expect("replicas") = 2;
        *h.infra.logs.lock().expect("logs") = vec!["one".into(), "two".into()];
        h.call(Method::Start, json!({}), cx(&main))
            .await
            .expect("start");
        let page = h
            .call(
                Method::InfraLogs,
                json!({"container": "db", "tail": 3}),
                cx(&main),
            )
            .await
            .expect("logs");
        assert_eq!(texts(&page), ["db-2 | one", "db-1 | two", "db-2 | two"]);
        assert_eq!(page["truncated"], true);
        h.call(Method::Stop, json!({}), cx(&main))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}

/// The next `log` event's line on `frames`.
async fn next_log(frames: &mut tokio::sync::mpsc::Receiver<devlanes_ipc::Frame>) -> Value {
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(10), frames.recv())
            .await
            .expect("a log event in time")
            .expect("session open");
        if let devlanes_ipc::Frame::Control(devlanes_proto::Control::Event(event)) = frame
            && event.event == devlanes_proto::events::LOG
        {
            assert_eq!(event.data["unit"], "db");
            return event.data["line"].clone();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
/// `infra.logs` with `follow` sends the tail, then new lines, and resumes
/// without repeats when the container's stream ends and it runs again.
async fn infra_logs_follow_resumes_after_a_restart() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "r", CONFIG);
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        *h.infra.logs.lock().expect("logs") = vec!["one".into(), "two".into()];
        h.call(Method::Start, json!({}), cx(&main))
            .await
            .expect("start");
        let (session, mut frames) = h.session();
        let follow = h.call_on(
            Method::InfraLogs,
            json!({"container": "db", "tail": 1, "follow": true}),
            cx(&main),
            &session,
        );
        let driver = async {
            let first = next_log(&mut frames).await;
            assert_eq!((&first["text"], &first["seq"]), (&json!("two"), &json!(1)));
            h.infra.push_log("three");
            assert_eq!(next_log(&mut frames).await["text"], "three");
            h.infra.end_logs();
            h.infra.push_log("four");
            let resumed = next_log(&mut frames).await;
            assert_eq!(
                (&resumed["text"], &resumed["seq"]),
                (&json!("four"), &json!(3))
            );
            assert_eq!(resumed["timestamp_ms"], fake_ms(3));
            session.close();
        };
        let (done, ()) = tokio::join!(follow, driver);
        assert_eq!(done.expect("follow")["items"], json!([]));
        let follows = h
            .infra
            .log_requests
            .entries()
            .iter()
            .filter(|r| r.ends_with("follow=true"))
            .count();
        assert_eq!(follows, 2, "{:?}", h.infra.log_requests.entries());
        h.call(Method::Stop, json!({}), cx(&main))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}

/// `ContainerSummary.state` of the lane's `db` container.
async fn db_state(h: &crate::Harness, main: &std::path::Path) -> Option<String> {
    let status = h.call(Method::Status, json!({}), cx(main)).await.ok()?;
    let lanes: Page<LaneSummary> = serde_json::from_value(status).ok()?;
    lanes.items[0]
        .containers
        .iter()
        .find(|c| c.name == "db")
        .and_then(|c| c.state.clone())
}

/// The `cache` container of the lane at `main`: its published port and state.
async fn cache(h: &crate::Harness, main: &std::path::Path) -> Option<(u16, Option<String>)> {
    let status = h.call(Method::Status, json!({}), cx(main)).await.ok()?;
    let lanes: Page<LaneSummary> = serde_json::from_value(status).ok()?;
    let cache = lanes.items[0]
        .containers
        .iter()
        .find(|c| c.name == "cache")?;
    Some((*cache.ports.get("6379")?, cache.state.clone()))
}

/// A container event of the shared `cache`.
fn cache_event(kind: InfraEventKind) -> devlanes_daemon::integrations::InfraEvent {
    devlanes_daemon::integrations::InfraEvent {
        project: "demo".into(),
        lane: None,
        container: "demo-cache-1".into(),
        kind,
        exit_code: None,
    }
}

/// Moves the shared `cache` to its `run`th run, published on `port`.
fn restart_cache(h: &crate::Harness, port: u16, run: u32) {
    *h.infra.cache_port.lock().expect("lock") = Some(port);
    *h.infra.cache_run.lock().expect("lock") = Some(format!("2026-01-01T00:{run:02}:00Z"));
}

/// Whether `status` lists the lane's `cache` on `port` in time.
async fn cache_on(h: &crate::Harness, main: &std::path::Path, port: u16) -> bool {
    crate::eventually(std::time::Duration::from_secs(5), || async {
        cache(h, main).await.filter(|(listed, _)| *listed == port)
    })
    .await
    .is_some()
}

#[tokio::test(flavor = "multi_thread")]
/// A shared container that restarts with a new published port: the lane reads
/// it again, `status` shows it, the service that reads it shows drift and its
/// restart gets the new port. A crash before the refresh reads, a `start`
/// whose `die` was lost and a restart during the read all end on the last
/// run's port. After events were lost, a container that is down keeps its
/// last port and does not hold up a start; its later start counts.
async fn restarted_shared_container_refreshes_ports_and_drift() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let config = CONFIG
            .replace(
                "infra:\n  containers:\n",
                "infra:\n  containers:\n    cache: { image: \"redis:7\", ports: { \"6379\": 6379 } }\n",
            )
            .replace(
                "api: { run: sleep }",
                "api: { run: \"printenv CACHE_PORT; sleep\", env: { CACHE_PORT: \"${{ infra.cache.port }}\" } }\n  web: { run: sleep }",
            );
        let main = repo(&tmp.path, "r", &config);
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                user: crate::pool("10100-10149"),
                ..Setup::default()
            },
        )
        .await;
        h.call(Method::Start, json!({"units": ["api"]}), cx(&main))
            .await
            .expect("start");
        assert_eq!(cache(&h, &main).await.map(|c| c.0), Some(6379));

        *h.infra.cache_down.lock().expect("lock") = true;
        h.infra.resync();
        let down = crate::eventually(std::time::Duration::from_secs(5), || async {
            cache(&h, &main)
                .await
                .filter(|(_, state)| state.as_deref() == Some("exited 0"))
        })
        .await;
        assert_eq!(down.map(|c| c.0), Some(6379), "the last port stays");
        h.call(Method::Start, json!({"units": ["web"]}), cx(&main))
            .await
            .expect("a down container does not fail the start");

        restart_cache(&h, 6380, 1);
        *h.infra.cache_down.lock().expect("lock") = false;
        h.infra.emit(cache_event(InfraEventKind::Started));
        let drifted = crate::eventually(std::time::Duration::from_secs(5), || async {
            let status = h.call(Method::Status, json!({}), cx(&main)).await.ok()?;
            let lanes: Page<LaneSummary> = serde_json::from_value(status).ok()?;
            let api = lanes.items[0].units.iter().find(|u| u.name == "api")?;
            let port = cache(&h, &main).await?.0;
            (port == 6380 && api.drift.is_some()).then_some(())
        })
        .await;
        assert!(drifted.is_some(), "status shows the new port and the drift");

        // It crashes again before the refresh reads it, and starts once more.
        restart_cache(&h, 6381, 2);
        for kind in [
            InfraEventKind::Died,
            InfraEventKind::Started,
            InfraEventKind::Died,
        ] {
            h.infra.emit(cache_event(kind));
        }
        assert!(cache_on(&h, &main, 6381).await);
        restart_cache(&h, 6382, 3);
        h.infra.emit(cache_event(InfraEventKind::Started));
        assert!(cache_on(&h, &main, 6382).await, "a start after a crash counts");

        // A restart whose `die` was lost.
        restart_cache(&h, 6383, 4);
        h.infra.emit(cache_event(InfraEventKind::Started));
        assert!(cache_on(&h, &main, 6383).await, "a start without its die counts");

        // It restarts while its ports are read: they are not kept for the
        // new run, and the restart below reads the ports of that run.
        restart_cache(&h, 6384, 5);
        *h.infra.after_namespace.lock().expect("lock") =
            Some((6385, "2026-01-01T00:06:00Z".into()));
        h.infra.emit(cache_event(InfraEventKind::Started));
        let read = crate::eventually(std::time::Duration::from_secs(5), || async {
            h.infra
                .after_namespace
                .lock()
                .expect("lock")
                .is_none()
                .then_some(())
        })
        .await;
        assert!(read.is_some(), "the refresh read the namespace");

        h.call(Method::Restart, json!({"units": ["api"]}), cx(&main))
            .await
            .expect("restart api");
        let printed = crate::eventually(std::time::Duration::from_secs(5), || async {
            let logs = h
                .call(
                    Method::Logs,
                    json!({"units": ["api"], "tail": 1}),
                    cx(&main),
                )
                .await
                .ok()?;
            logs["items"][0]["text"]
                .as_str()
                .filter(|text| *text == "6385")
                .map(str::to_owned)
        })
        .await;
        assert!(printed.is_some(), "the restarted service reads the new port");
        assert_eq!(cache(&h, &main).await.map(|c| c.0), Some(6385));
        h.call(Method::Stop, json!({}), cx(&main))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}

/// The lane at `main` with `api` running and the shared `cache` stopped
/// outside devlanes, as `status` shows it.
async fn lane_with_stopped_cache(h: &crate::Harness, main: &std::path::Path) {
    h.call(Method::Start, json!({"units": ["api"]}), cx(main))
        .await
        .expect("start");
    assert_eq!(cache(h, main).await.map(|c| c.0), Some(6379));
    *h.infra.cache_down.lock().expect("lock") = true;
    h.infra.resync();
    let down = crate::eventually(std::time::Duration::from_secs(5), || async {
        cache(h, main)
            .await
            .filter(|(_, state)| state.as_deref() == Some("exited 0"))
    })
    .await;
    assert!(down.is_some(), "status shows the stopped cache");
}

/// The config of the shared `cache` with the services `api` and `web`.
fn cache_config() -> String {
    CONFIG
        .replace(
            "infra:\n  containers:\n",
            "infra:\n  containers:\n    cache: { image: \"redis:7\", ports: { \"6379\": 6379 } }\n",
        )
        .replace(
            "api: { run: sleep }",
            "api: { run: sleep }\n  web: { run: sleep }",
        )
}

/// How many times the fake was asked what its containers run.
fn observes(h: &crate::Harness) -> usize {
    h.infra
        .queries
        .entries()
        .iter()
        .filter(|query| *query == "observe")
        .count()
}

/// How many times the fake brought infra up.
fn ups(h: &crate::Harness) -> usize {
    h.infra
        .calls
        .entries()
        .iter()
        .filter(|call| call.starts_with("up"))
        .count()
}

#[tokio::test(flavor = "multi_thread")]
/// A start into a running lane brings back a shared container that stopped
/// outside devlanes, and the next start leaves the infra alone.
async fn start_into_a_running_lane_brings_back_stopped_infra() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "r", &cache_config());
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        lane_with_stopped_cache(&h, &main).await;
        assert_eq!(ups(&h), 1);

        *h.infra.up_revives_cache.lock().expect("lock") = true;
        h.call(Method::Start, json!({"units": ["web"]}), cx(&main))
            .await
            .expect("start web");
        assert_eq!(ups(&h), 2, "the start brought infra up");
        let (_, state) = cache(&h, &main).await.expect("cache listed");
        assert_ne!(state.as_deref(), Some("exited 0"), "status shows it up");

        h.call(Method::Start, json!({"units": ["web"]}), cx(&main))
            .await
            .expect("start web again");
        assert_eq!(ups(&h), 2, "infra that runs is not brought up again");
        h.call(Method::Stop, json!({}), cx(&main))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// Two starts that find the same infra down run one `up` between them.
async fn concurrent_starts_bring_stopped_infra_up_once() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "r", &cache_config());
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        lane_with_stopped_cache(&h, &main).await;
        *h.infra.up_revives_cache.lock().expect("lock") = true;
        let gate = Arc::new(tokio::sync::Notify::new());
        *h.infra.up_gate.lock().expect("lock") = Some(gate.clone());

        let first = h.call(Method::Start, json!({"units": ["web"]}), cx(&main));
        let second = h.call(Method::Start, json!({"units": ["api"]}), cx(&main));
        let before = observes(&h);
        let driver = async {
            // One start waits in `up` and the other has seen the infra down
            // too: one `observe` each before the lock, and one more by the
            // start that holds it. Without the lock the other start would
            // wait at the gate as well, and `notify_waiters` would let its
            // `up` show in the count.
            let reached = crate::eventually(std::time::Duration::from_secs(5), || async {
                (ups(&h) >= 2 && observes(&h) >= before + 3).then_some(())
            })
            .await;
            assert!(reached.is_some(), "both starts saw the infra down");
            gate.notify_waiters();
        };
        let (first, second, ()) = tokio::join!(first, second, driver);
        first.expect("first start");
        second.expect("second start");
        assert_eq!(ups(&h), 2, "one `up` for both starts");
        h.call(Method::Stop, json!({}), cx(&main))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}

/// The host port `status` lists for the lane's `db`.
async fn db_port(h: &crate::Harness, main: &std::path::Path) -> Option<u16> {
    let status = h.call(Method::Status, json!({}), cx(main)).await.ok()?;
    let lanes: Page<LaneSummary> = serde_json::from_value(status).ok()?;
    let db = lanes
        .items
        .first()?
        .containers
        .iter()
        .find(|c| c.name == "db")?;
    db.ports.get("5432").copied()
}

#[tokio::test(flavor = "multi_thread")]
/// A daemon that restarted while a lane's containers kept running lists them
/// with their ports, as the daemon before it did.
async fn restarted_daemon_lists_running_infra() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "r", CONFIG);
        let home = tmp.path.join("home");
        let first = harness(
            &home,
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        first
            .call(Method::Start, json!({}), cx(&main))
            .await
            .expect("start");
        let port = db_port(&first, &main).await.expect("db listed");
        // The crash: the daemon goes away without stopping anything.
        drop(first);
        let second = harness(
            &home,
            Setup {
                infra: true,
                logs: Some(tmp.path.join("logs-after-crash")),
                ..Setup::default()
            },
        )
        .await;
        let listed = crate::eventually(std::time::Duration::from_secs(5), || async {
            db_port(&second, &main).await
        })
        .await;
        assert_eq!(listed, Some(port));
        second.close().await;
    })
    .await
    .expect("timeout");
}

/// A machine at 37% CPU with 4 GiB of 16 GiB available, under warn pressure.
pub(crate) struct FakeMachine;

#[async_trait]
impl devlanes_core::gate::PressureSource for FakeMachine {
    fn name(&self) -> &'static str {
        "fake"
    }
    async fn sample(&self) -> Result<devlanes_core::gate::PressureSample, devlanes_core::Error> {
        Ok(devlanes_core::gate::PressureSample {
            cpu_percent: Some(37.0),
            memory: Some(devlanes_core::gate::MemoryPressure::Warn),
            cpu_stall_percent: None,
        })
    }
    async fn available_memory(&self) -> Result<Option<u64>, devlanes_core::Error> {
        Ok(Some(4 << 30))
    }
    async fn total_memory(&self) -> Result<Option<u64>, devlanes_core::Error> {
        Ok(Some(16 << 30))
    }
}

#[tokio::test(flavor = "multi_thread")]
/// `metrics` sends the machine, lane totals with peaks since the start, the
/// lanes of each container, windows and bucketed histories on request; a
/// container event changes `ContainerSummary.state`.
async fn metrics_carry_system_lanes_and_container_state() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "r", CONFIG);
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                metrics: vec![Arc::new(FakeDocker::default())],
                system: Some(Arc::new(FakeMachine)),
                ..Setup::default()
            },
        )
        .await;
        h.call(Method::Start, json!({}), cx(&main))
            .await
            .expect("start");
        let metrics = h
            .call(
                Method::Metrics,
                json!({"range_ms": 3_600_000, "points": 30}),
                cx(&main),
            )
            .await
            .expect("metrics");
        assert_eq!(metrics["range_ms"], 3_600_000);
        let system = &metrics["system"];
        assert_eq!(system["cpu_percent"], 37.0, "{system}");
        assert_eq!(system["memory_pressure"], "warn");
        assert_eq!(system["available_memory_bytes"], 4_u64 << 30);
        assert_eq!(system["memory_total_bytes"], 16_u64 << 30);
        assert!(system["cpus"].as_u64().is_some_and(|cpus| cpus > 0));
        assert!(!system["history"].as_array().expect("history").is_empty());

        let lane = metrics["lanes"]
            .as_array()
            .expect("lanes")
            .iter()
            .find(|lane| lane["lane"] == "demo@0")
            .expect("lane total");
        assert_eq!(
            lane["memory_bytes"], 1000,
            "per-lane containers count: {lane}"
        );
        assert_eq!(lane["peak_memory_bytes"], 1000, "{lane}");
        assert!(
            lane["windows"].is_array(),
            "past 15 minutes windows come along: {lane}"
        );

        let rows = metrics["units"].as_array().expect("units");
        let cache = rows
            .iter()
            .find(|row| row["unit"] == "cache")
            .expect("cache");
        assert_eq!(cache["lanes"], json!(["demo@0"]));
        let api = rows.iter().find(|row| row["unit"] == "api").expect("api");
        assert_eq!(
            (&api["kind"], &api["role"]),
            (&json!("service"), &json!("service"))
        );

        let short = h
            .call(Method::Metrics, json!({}), cx(&main))
            .await
            .expect("metrics");
        assert_eq!(short["range_ms"], 900_000, "the default is the raw ring");
        assert!(short["lanes"][0].get("windows").is_none());

        assert_eq!(db_state(&h, &main).await.as_deref(), Some("healthy"));
        h.infra.emit(devlanes_daemon::integrations::InfraEvent {
            project: "demo".into(),
            lane: Some(0),
            container: "demo-lane0-db-1".into(),
            kind: InfraEventKind::Died,
            exit_code: Some(137),
        });
        let exited = crate::eventually(std::time::Duration::from_secs(5), || async {
            db_state(&h, &main)
                .await
                .filter(|state| state == "exited 137")
        })
        .await;
        assert!(exited.is_some(), "the event reaches the summary");
        h.call(Method::Stop, json!({}), cx(&main))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}

/// How long a step of the tests below may take.
const SETTLE: std::time::Duration = std::time::Duration::from_secs(20);

/// A project whose `db` container is shared by its lanes.
const SHARED: &str = r#"project: demo
infra:
  containers:
    db: { image: "postgres:16", ports: { pg: 5432 } }
services:
  api: { run: sleep }
"#;

/// `lane clean --yes` of `lane`, from `main`.
fn clean_params(main: &std::path::Path, lane: &str) -> (Value, devlanes_proto::Context) {
    (
        json!({"lane": lane}),
        devlanes_proto::Context {
            yes: true,
            ..cx(main)
        },
    )
}

/// `lane clean --yes` of `lane` from `main`: its result and the provider calls
/// it made.
async fn clean_calls(
    h: &crate::Harness,
    main: &std::path::Path,
    lane: &str,
) -> (Value, Vec<String>) {
    let before = h.infra.calls.entries().len();
    let (params, context) = clean_params(main, lane);
    let cleaned = h
        .call(Method::LaneClean, params, context)
        .await
        .expect("clean");
    (cleaned, h.infra.calls.entries()[before..].to_vec())
}

#[tokio::test(flavor = "multi_thread")]
/// Cleaning a lane while another is left keeps the shared containers; cleaning
/// the project's last lane, which forgets the project and its shared ports,
/// stops them first. That holds for a shared container the file no longer
/// declares while its port block remains, and a project with only `per_lane`
/// containers has nothing shared to stop.
async fn cleaning_the_last_lane_stops_shared_containers() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "r", SHARED);
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        *h.infra.ports_from_spec.lock().expect("knob") = true;
        h.call(Method::Start, json!({}), cx(&main))
            .await
            .expect("start");
        h.call(Method::LaneNew, json!({"name": "review"}), cx(&main))
            .await
            .expect("lane new");
        let (kept, calls) = clean_calls(&h, &main, "review").await;
        assert_eq!(calls, ["remove 1"]);
        assert_eq!(kept.get("shared_infra"), None, "{kept}");
        let (last, calls) = clean_calls(&h, &main, "0").await;
        assert_eq!(calls, ["remove 0", "down", "down done"]);
        assert_eq!(last["shared_infra"], json!({"stopped": ["db"]}), "{last}");

        // The file dropped `db` after it got its port from the shared block.
        let dropped = repo(&tmp.path, "dropped", &SHARED.replace("demo", "dropped"));
        h.call(Method::Start, json!({}), cx(&dropped))
            .await
            .expect("start");
        std::fs::write(
            dropped.join("devlanes.yaml"),
            "project: dropped\nservices:\n  api: { run: sleep }\n",
        )
        .expect("edit");
        h.call(Method::ConfigShow, json!({}), cx(&dropped))
            .await
            .expect("reload");
        let (_, calls) = clean_calls(&h, &dropped, "0").await;
        assert_eq!(calls, ["remove 0", "down", "down done"]);

        let per_lane = repo(&tmp.path, "per-lane", &CONFIG.replace("demo", "lanes"));
        h.call(Method::Start, json!({}), cx(&per_lane))
            .await
            .expect("start");
        let plan = h
            .call(Method::LaneCleanPlan, json!({}), cx(&per_lane))
            .await
            .expect("plan");
        let (_, calls) = clean_calls(&h, &per_lane, "0").await;
        assert_eq!(
            (plan.get("shared_infra"), calls),
            (None, vec!["remove 0".to_owned()])
        );
        h.close().await;
    })
    .await
    .expect("timeout");
}

/// A repository whose `main` has no project file, and its worktree `wt` on
/// `feat/app` with `config` committed at `app/devlanes.yaml`; returns `wt/app`.
fn app_only_in_worktree(parent: &std::path::Path, config: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(parent).expect("mkdir");
    crate::git(parent, &["init", "-q", "-b", "main"]);
    std::fs::write(parent.join("README"), "acme\n").expect("readme");
    crate::git(parent, &["add", "README"]);
    crate::git(parent, &["commit", "-q", "-m", "init"]);
    let wt = parent.join("wt");
    crate::worktree(parent, &wt, "feat/app");
    let app = wt.join("app");
    std::fs::create_dir_all(&app).expect("mkdir app");
    std::fs::write(app.join("devlanes.yaml"), config).expect("config");
    crate::git(&wt, &["add", "app/devlanes.yaml"]);
    crate::git(&wt, &["commit", "-q", "-m", "app"]);
    app
}

/// `infra down --yes` from `dir`: the provider calls it made.
async fn infra_down_calls(h: &crate::Harness, dir: &std::path::Path) -> Vec<String> {
    let before = h.infra.calls.entries().len();
    let context = devlanes_proto::Context {
        yes: true,
        ..cx(dir)
    };
    h.call(Method::InfraDown, json!({}), context)
        .await
        .expect("infra down");
    h.infra.calls.entries()[before..].to_vec()
}

#[tokio::test(flavor = "multi_thread")]
/// With no project file in the primary worktree, the clean of a project's last
/// lane and `infra down` read the lane's own file: nothing to stop when it
/// declares nothing shared, its shared containers stop when it does, and a file
/// that does not load is reported instead of read as missing.
async fn without_a_primary_file_the_lanes_own_file_says_what_to_stop() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        let fixtures = [
            (
                "plain",
                "project: plain\nservices:\n  api: { run: sleep }\n",
            ),
            ("shared", SHARED),
        ];
        for (name, config) in fixtures {
            let shared = name == "shared";
            let app = app_only_in_worktree(&tmp.path.join(name), config);
            let started = h
                .call(Method::Start, json!({}), cx(&app))
                .await
                .expect("start");
            // `<project>@<index>:api`
            let unit = started["started"][0].as_str().expect("started unit");
            let (lane, _) = unit.split_once(':').expect("unit reference");
            let (_, index) = lane.split_once('@').expect("lane reference");
            assert_eq!(infra_down_calls(&h, &app).await, ["down", "down done"]);

            let plan = h
                .call(Method::LaneCleanPlan, json!({}), cx(&app))
                .await
                .expect("plan");
            let (last, calls) = clean_calls(&h, &app, lane).await;
            let mut expected = vec![format!("remove {index}")];
            if shared {
                expected.extend(["down".to_owned(), "down done".to_owned()]);
                assert_eq!(plan["shared_infra"], "stop", "{plan}");
                assert_eq!(last["shared_infra"], json!({"stopped": ["db"]}), "{last}");
            } else {
                assert_eq!(plan.get("shared_infra"), None, "{plan}");
                assert_eq!(last.get("shared_infra"), None, "{last}");
            }
            assert_eq!(calls, expected, "{name}");
            if shared {
                // The way out a skipped stop points to: `infra down` still
                // works once the last clean forgot the project.
                assert_eq!(infra_down_calls(&h, &app).await, ["down", "down done"]);
            }
        }

        // A lane whose own file does not load, with no good load since the
        // daemon started: the clean cannot tell what to stop and says why.
        let broken =
            app_only_in_worktree(&tmp.path.join("broken"), &SHARED.replace("demo", "broken"));
        let started = h
            .call(Method::Start, json!({}), cx(&broken))
            .await
            .expect("start");
        let unit = started["started"][0].as_str().expect("started unit");
        let (lane, _) = unit.split_once(':').expect("unit reference");
        let lane = lane.to_owned();
        h.call(Method::Stop, json!({}), cx(&broken))
            .await
            .expect("stop");
        h.close().await;
        std::fs::write(
            broken.join("devlanes.yaml"),
            "project: broken\nservices: 3\n",
        )
        .expect("break");
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        let (cleaned, _) = clean_calls(&h, &broken, &lane).await;
        assert_eq!(
            cleaned["shared_infra"]["skipped"], "config_error",
            "{cleaned}"
        );
        h.close().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A start of another lane that reaches its infra while the last lane's clean
/// stops the shared containers waits for that stop, so its `up` brings them
/// back instead of running before the `down`; the project is kept for it.
async fn the_last_clean_orders_its_down_before_a_new_start() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "r", SHARED);
        let wt = tmp.path.join("wt");
        crate::worktree(&main, &wt, "feat/wt");
        let h = harness(
            &tmp.path.join("home"),
            Setup {
                infra: true,
                ..Setup::default()
            },
        )
        .await;
        h.call(Method::Start, json!({}), cx(&main))
            .await
            .expect("start");
        let before = h.infra.calls.entries().len();
        let gate = Arc::new(tokio::sync::Notify::new());
        *h.infra.down_gate.lock().expect("gate") = Some(gate.clone());
        let mut events = h.engine.subscribe();
        let (params, context) = clean_params(&main, "0");
        // On a session of its own, whose frames stay open: a dropped receiver
        // reads as a client that left.
        let (session, _frames) = h.session();
        let engine = h.engine.clone();
        let cleaning = tokio::spawn(async move {
            let request = devlanes_proto::Request {
                id: 1,
                method: Method::LaneClean,
                params,
                context,
            };
            devlanes_daemon::Handler::handle(&engine, request, session).await
        });
        let entered = crate::eventually(SETTLE, || async {
            h.infra
                .calls
                .entries()
                .contains(&"down".to_owned())
                .then_some(())
        })
        .await;
        assert!(entered.is_some(), "the clean decided to stop them");

        let starting = h.call(Method::Start, json!({}), cx(&wt));
        tokio::pin!(starting);
        // The infra phase begins before it reaches `up`.
        loop {
            tokio::select! {
                event = events.recv() => {
                    let event = event.expect("event");
                    if event.event == devlanes_proto::events::PHASE
                        && event.data["phase"] == "infra"
                        && event.data["state"] == "started"
                    {
                        break;
                    }
                }
                done = &mut starting => panic!("the start ended first: {done:?}"),
            }
        }
        // `progress` is asked once the work has been pending a while; `up` is
        // asked on the first poll unless something holds it back.
        let waiting = crate::eventually(SETTLE, || async {
            h.infra
                .queries
                .entries()
                .iter()
                .any(|entry| entry.starts_with("progress "))
                .then_some(())
        });
        tokio::pin!(waiting);
        tokio::select! {
            found = &mut waiting => assert!(found.is_some(), "the start waits for its up"),
            done = &mut starting => panic!("the start ended first: {done:?}"),
        }
        assert_eq!(h.infra.calls.entries()[before..], ["remove 0", "down"]);
        gate.notify_one();

        let started = starting.await.expect("start");
        let cleaned = cleaning.await.expect("join").expect("clean");
        assert_eq!(
            cleaned["shared_infra"],
            json!({"stopped": ["db"]}),
            "{cleaned}"
        );
        assert_eq!(
            h.infra.calls.entries()[before..before + 4],
            ["remove 0", "down", "down done", "up 1"],
            "{started}"
        );
        // Once on macOS CI `api` ended up with no record at all. A spawn that
        // failed is in `failures`, with `sleep` journaled twice when it got as
        // far as the runner; one that never happened (a cancelled pacing
        // token, a joined unit gone) leaves no failure and `sleep` once, and
        // the services phase events say whether it was skipped.
        let mut phases = Vec::new();
        loop {
            match events.try_recv() {
                Ok(event) => {
                    if event.event == devlanes_proto::events::PHASE
                        && event.data["lane"] == "demo@1"
                    {
                        phases.push(event.data);
                    }
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        let journal = h.runner.journal.entries();
        let phases = Value::Array(phases);
        let why =
            format!("start: {started}\nrunner: {journal:?}\nphases: {phases}\nclean: {cleaned}");
        assert_eq!(started["started"], json!(["demo@1:api"]), "{why}");
        let page: Page<LaneSummary> = serde_json::from_value(
            h.call(Method::Status, json!({}), cx(&wt))
                .await
                .expect("the project was kept"),
        )
        .expect("page");
        let lane = page
            .items
            .iter()
            .find(|lane| lane.reference == "demo@1")
            .expect("the worktree's lane");
        assert_eq!(lane.state, "running", "{lane:?}\n{why}");
        h.call(Method::Stop, json!({}), cx(&wt))
            .await
            .expect("stop");
        h.close().await;
    })
    .await
    .expect("timeout");
}
