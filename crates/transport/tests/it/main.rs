//! End-to-end protocol tests over the in-memory transport.

mod connection;
mod peer;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use devlanes_transport::memory::{MemoryTransport, memory_transport};
use devlanes_transport::{
    Backoff, BoxError, BoxInfo, BoxServices, CUT_MARK, ClientInfo, DialTarget, FEATURES,
    LINES_BATCH_BYTES, LaneInfo, LaneKey, Link, LinkState, LogEntry, LogError, LogEvent, LogFeed,
    LogRequest, LogSource, LogStream, LogStreamError, LoopbackDialer, MAX_ENTRY_BYTES,
    MAX_LOG_STREAMS, MAX_PAGE_BYTES, MAX_TAIL, OpenError, PortInfo, Registry, RegistryEvent,
    RegistryFeed, RegistrySnapshot, RegistrySource, RegistryUpdate, RejectReason, ServeError,
    ServeOptions, Session, SessionEnd, SessionOptions, SharedRegistry, SyncError, SyncFeed,
    SyncInput, SyncInputEvent, SyncMessage, SyncSource, Timing, UNIT_LOGS, UnitInfo, UnitKey,
    UnitKind, serve,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

/// Fails the test instead of hanging when a future never completes.
async fn bounded<F: Future<Output = TestResult>>(future: F) -> TestResult {
    tokio::time::timeout(Duration::from_secs(10), future).await?
}

fn fast_timing() -> Timing {
    Timing {
        ping_interval: Duration::from_millis(100),
        ping_timeout: Duration::from_millis(300),
        handshake_timeout: Duration::from_secs(2),
    }
}

fn lane() -> LaneKey {
    LaneKey {
        project: "app".into(),
        lane: "main".into(),
    }
}

fn unit(name: &str, port: u16, hidden: bool) -> UnitInfo {
    UnitInfo {
        key: UnitKey {
            lane: lane(),
            kind: UnitKind::Service,
            name: name.into(),
        },
        hidden,
        state: "running".into(),
        ports: vec![PortInfo {
            name: "default".into(),
            port,
            address: None,
        }],
        hosts: Vec::new(),
    }
}

fn snapshot(units: Vec<UnitInfo>) -> RegistrySnapshot {
    RegistrySnapshot {
        lanes: vec![LaneInfo {
            key: lane(),
            index: 0,
            domain: Some("app.localhost".into()),
        }],
        units,
    }
}

/// Sync source that sends a manifest, one chunk and a deletion.
struct TestSync;

#[async_trait]
impl SyncSource for TestSync {
    async fn subscribe(&self, request: Value, mut input: SyncInput) -> Result<SyncFeed, SyncError> {
        if request["folder"] == "echo" {
            // Collects the client's input up to its end marker, then reports it.
            let feed = async_stream_once(async move {
                let mut values = Vec::new();
                loop {
                    match input.recv().await {
                        Some(SyncInputEvent::Value(value)) => values.push(value),
                        Some(SyncInputEvent::End) => break,
                        None => return Err(SyncError::new("client left without ending input")),
                    }
                }
                Ok(SyncMessage::Manifest(Value::Array(values)))
            });
            return Ok(feed);
        }
        if request["folder"] != "ext" {
            return Err(SyncError::new("unknown folder"));
        }
        let messages = vec![
            Ok(SyncMessage::Manifest(json!({"files": ["a.js"]}))),
            Ok(SyncMessage::Chunk {
                path: "a.js".into(),
                offset: 0,
                data: Bytes::from_static(b"\0binary\xff"),
                last: true,
            }),
            Ok(SyncMessage::Delete {
                path: "old.js".into(),
            }),
        ];
        Ok(futures_util::stream::iter(messages).boxed())
    }
}

/// A feed of the one item `future` yields.
fn async_stream_once(
    future: impl Future<Output = Result<SyncMessage, SyncError>> + Send + 'static,
) -> SyncFeed {
    futures_util::stream::once(future).boxed()
}

/// Log source that records each request. `web` gets a page, one large batch
/// of lines and a skip, then the end; `broken` and `unsupported` fail with
/// those codes, `slow` never answers, `long` gets a page of one line twice
/// the entry cap, and any other unit gets an empty page,
/// then nothing until the stream is dropped.
#[derive(Default)]
struct TestLogs {
    opened: std::sync::Mutex<Vec<LogRequest>>,
}

impl TestLogs {
    /// The requests the box passed on so far.
    fn opened(&self) -> Vec<LogRequest> {
        self.opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// A log line of `web`.
fn log_entry(seq: u64) -> LogEntry {
    LogEntry {
        seq,
        timestamp_ms: 1_700_000_000_000 + seq,
        text: format!("GET /assets/app.js 200 in {seq} ms"),
        level: Some("info".into()),
        styled: None,
    }
}

/// What `web` streams after its page: about 200 KiB of lines in one batch.
fn web_lines() -> Vec<LogEntry> {
    (10..4010).map(log_entry).collect()
}

#[async_trait]
impl LogSource for TestLogs {
    async fn open(&self, request: LogRequest) -> Result<LogFeed, LogError> {
        let name = request.unit.name.clone();
        self.opened
            .lock()
            .map_err(|_| LogError::new("poisoned", "poisoned"))?
            .push(request);
        match name.as_str() {
            "broken" => return Err(LogError::new("log_unreadable", "the log file is gone")),
            "unsupported" => return Err(LogError::new(LogError::UNSUPPORTED, "no logs")),
            "slow" => std::future::pending::<()>().await,
            _ => {}
        }
        if name == "long" {
            let mut line = log_entry(1);
            line.text = "x".repeat(MAX_ENTRY_BYTES * 2);
            let page = LogEvent::Page {
                items: vec![line],
                truncated: false,
                resume: Some(1),
            };
            return Ok(futures_util::stream::iter([Ok(page)]).boxed());
        }
        if name != "web" {
            let page = LogEvent::Page {
                items: Vec::new(),
                truncated: false,
                resume: None,
            };
            let feed = futures_util::stream::once(async { Ok(page) })
                .chain(futures_util::stream::pending());
            return Ok(feed.boxed());
        }
        let events = vec![
            Ok(LogEvent::Page {
                items: (1..4).map(log_entry).collect(),
                truncated: true,
                resume: Some(3),
            }),
            Ok(LogEvent::Lines(web_lines())),
            Ok(LogEvent::Skipped { lines: 4 }),
        ];
        Ok(futures_util::stream::iter(events).boxed())
    }
}

/// A box accepting every memory link with the test services.
struct TestBox {
    transport: MemoryTransport,
    registry: SharedRegistry,
    logs: Arc<TestLogs>,
    task: JoinHandle<()>,
}

impl Drop for TestBox {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn start_box(initial: RegistrySnapshot) -> TestBox {
    let mut options = ServeOptions::new("devlanes-test-box");
    options.timing = fast_timing();
    start_box_with(initial, options, true)
}

/// [`start_box`] with its own serve options, and without a log source
/// unless `with_logs`.
fn start_box_with(initial: RegistrySnapshot, options: ServeOptions, with_logs: bool) -> TestBox {
    let (transport, mut listener) = memory_transport();
    let registry = SharedRegistry::new(initial, 64);
    let logs = Arc::new(TestLogs::default());
    let mut services = BoxServices::new(
        Arc::new(registry.clone()),
        Arc::new(LoopbackDialer),
        Arc::new(TestSync),
        Arc::new(devlanes_transport::NoPairing),
    );
    if with_logs {
        services = services.with_logs(logs.clone());
    }
    let task = tokio::spawn(async move {
        while let Some(link) = listener.accept().await {
            let services = services.clone();
            let options = options.clone();
            tokio::spawn(async move {
                let _ = serve(link, services, options).await;
            });
        }
    });
    TestBox {
        transport,
        registry,
        logs,
        task,
    }
}

/// Names as owned strings.
fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

fn session_options() -> SessionOptions {
    let mut options = SessionOptions::new("devlanes-test-client");
    options.timing = fast_timing();
    options
}

/// Echo server on an ephemeral loopback port, standing in for a service.
async fn echo_server() -> Result<(u16, JoinHandle<()>), std::io::Error> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut read, mut write) = socket.split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });
    Ok((port, task))
}

async fn echo_roundtrip(session: &Session, port: u16) -> TestResult {
    let mut stream = session.open(DialTarget::Port { port }).await?;
    stream.write_all(b"hello through the mux").await?;
    let mut buf = [0u8; 21];
    stream.read_exact(&mut buf).await?;
    assert_eq!(&buf, b"hello through the mux");
    Ok(())
}

/// The client's registry is the box's without its hidden units.
#[tokio::test]
async fn control_stream_delivers_snapshot() -> TestResult {
    bounded(async {
        let initial = snapshot(vec![unit("web", 20000, false), unit("db", 20001, true)]);
        let test_box = start_box(initial.clone());
        let session = Session::connect(&test_box.transport, session_options()).await?;
        assert_eq!(session.server(), "devlanes-test-box");
        let registry = session.registry().current();
        assert_eq!(
            registry,
            Registry::from_snapshot(snapshot(vec![unit("web", 20000, false)]))
        );
        assert_eq!(
            registry
                .mirrored_ports()
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            [20000]
        );
        Ok(())
    })
    .await
}

/// A feature both ends list is used; one only one end lists is not, and a
/// client without features gets none. The box's info reaches the client.
#[tokio::test]
async fn features_are_negotiated_and_box_info_reaches_the_client() -> TestResult {
    bounded(async {
        let mut options = ServeOptions::new("devlanes-test-box");
        options.timing = fast_timing();
        options.features = names(&["shared", "box_only"]);
        options.box_info = BoxInfo {
            https_port: Some(8443),
            ports_range: Some("20000-29999".into()),
        };
        let test_box = start_box_with(snapshot(Vec::new()), options, true);

        let mut with = session_options();
        with.features = names(&["client_only", "shared"]);
        let session = Session::connect(&test_box.transport, with).await?;
        assert_eq!(session.features(), ["shared"]);
        assert!(session.has_feature("shared"));
        assert!(!session.has_feature("box_only"));
        assert!(!session.has_feature("client_only"));
        assert_eq!(session.box_info().https_port, Some(8443));
        assert_eq!(
            session.box_info().ports_range.as_deref(),
            Some("20000-29999")
        );

        let mut without = session_options();
        without.features = Vec::new();
        let session = Session::connect(&test_box.transport, without).await?;
        assert!(session.features().is_empty());
        assert!(!session.has_feature("shared"));
        Ok(())
    })
    .await
}

/// A registry source that records the client it serves and hands out a feed
/// whose updates the test controls.
struct ScriptedRegistry {
    seen: std::sync::Mutex<Option<oneshot::Sender<ClientInfo>>>,
    updates: std::sync::Mutex<Option<mpsc::UnboundedReceiver<Result<RegistryUpdate, BoxError>>>>,
}

#[async_trait]
impl RegistrySource for ScriptedRegistry {
    /// An empty snapshot, then whatever the test sends.
    async fn subscribe(&self, client: &ClientInfo) -> Result<RegistryFeed, BoxError> {
        if let Some(seen) = self.seen.lock().map_err(|e| e.to_string())?.take() {
            let _ = seen.send(client.clone());
        }
        let receiver = self
            .updates
            .lock()
            .map_err(|e| e.to_string())?
            .take()
            .ok_or("subscribed twice")?;
        let updates = futures_util::stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|update| (update, receiver))
        })
        .boxed();
        Ok(RegistryFeed {
            snapshot: RegistrySnapshot::default(),
            updates,
        })
    }
}

/// The box's registry source learns the client's identity and the negotiated
/// features; a feed that fails ends the session on both ends, with the
/// source's error on the box.
#[tokio::test]
async fn a_failing_registry_feed_ends_the_session() -> TestResult {
    bounded(async {
        let (transport, mut listener) = memory_transport();
        let (seen_tx, seen) = oneshot::channel();
        let (updates, receiver) = mpsc::unbounded_channel();
        let services = BoxServices::new(
            Arc::new(ScriptedRegistry {
                seen: std::sync::Mutex::new(Some(seen_tx)),
                updates: std::sync::Mutex::new(Some(receiver)),
            }),
            Arc::new(LoopbackDialer),
            Arc::new(TestSync),
            Arc::new(devlanes_transport::NoPairing),
        );
        let server = tokio::spawn(async move {
            let link = listener.accept().await.ok_or("no link")?;
            let mut options = ServeOptions::new("box");
            options.timing = fast_timing();
            options.features = names(&["shared"]);
            serve(link, services, options)
                .await
                .map_err(|error| error.to_string())
        });
        let mut options = session_options();
        options.client_id = "0123abcd".into();
        options.client_name = "laptop".into();
        options.features = names(&["shared", "other"]);
        let session = Session::connect(&transport, options).await?;
        let client = seen.await?;
        assert_eq!(client.id, "0123abcd");
        assert_eq!(client.name, "laptop");
        assert_eq!(client.label, "devlanes-test-client");
        assert_eq!(client.features, ["shared"]);

        updates.send(Err("the box daemon sent a malformed registry".into()))?;
        let end = tokio::time::timeout(Duration::from_secs(5), session.closed()).await?;
        assert_ne!(end, SessionEnd::Closed, "{end}");
        let result = server.await?;
        let error = result.expect_err("serve failed");
        assert!(error.contains("malformed registry"), "{error}");
        Ok(())
    })
    .await
}

/// A feed that simply ends also ends the session.
#[tokio::test]
async fn a_closed_registry_feed_ends_the_session() -> TestResult {
    bounded(async {
        let (transport, mut listener) = memory_transport();
        let (updates, receiver) = mpsc::unbounded_channel::<Result<RegistryUpdate, BoxError>>();
        let services = BoxServices::new(
            Arc::new(ScriptedRegistry {
                seen: std::sync::Mutex::new(None),
                updates: std::sync::Mutex::new(Some(receiver)),
            }),
            Arc::new(LoopbackDialer),
            Arc::new(TestSync),
            Arc::new(devlanes_transport::NoPairing),
        );
        let server = tokio::spawn(async move {
            let link = listener.accept().await.ok_or("no link")?;
            let mut options = ServeOptions::new("box");
            options.timing = fast_timing();
            let result = serve(link, services, options).await;
            Ok::<_, String>(matches!(result, Err(ServeError::RegistryClosed)))
        });
        let session = Session::connect(&transport, session_options()).await?;
        drop(updates);
        let end = tokio::time::timeout(Duration::from_secs(5), session.closed()).await?;
        assert_ne!(end, SessionEnd::Closed, "{end}");
        assert!(server.await??, "serve ended with RegistryClosed");
        Ok(())
    })
    .await
}

/// A shared registry whose source passes each mirror report to the test.
struct ReportingRegistry {
    inner: SharedRegistry,
    reports: mpsc::UnboundedSender<(String, Value)>,
}

#[async_trait]
impl RegistrySource for ReportingRegistry {
    /// The shared registry's feed.
    async fn subscribe(&self, client: &ClientInfo) -> Result<RegistryFeed, BoxError> {
        self.inner.subscribe(client).await
    }

    /// Hands the report to the test with the client's id.
    async fn report(&self, client: &ClientInfo, report: Value) {
        let _ = self.reports.send((client.id.clone(), report));
    }
}

/// A box serving [`ReportingRegistry`] with `features`, and the reports it receives.
fn reporting_box(
    features: &[&str],
) -> (
    MemoryTransport,
    mpsc::UnboundedReceiver<(String, Value)>,
    JoinHandle<()>,
) {
    let (transport, mut listener) = memory_transport();
    let (reports, received) = mpsc::unbounded_channel();
    let services = BoxServices::new(
        Arc::new(ReportingRegistry {
            inner: SharedRegistry::new(RegistrySnapshot::default(), 4),
            reports,
        }),
        Arc::new(LoopbackDialer),
        Arc::new(TestSync),
        Arc::new(devlanes_transport::NoPairing),
    );
    let mut options = ServeOptions::new("box");
    options.timing = fast_timing();
    options.features = names(features);
    let task = tokio::spawn(async move {
        while let Some(link) = listener.accept().await {
            let services = services.clone();
            let options = options.clone();
            tokio::spawn(async move {
                let _ = serve(link, services, options).await;
            });
        }
    });
    (transport, received, task)
}

/// With `mirror_report` on both ends a client's reports reach the box's
/// registry source in order, a repeat of the last one is not sent again, and
/// a box without the feature gets none and keeps the session.
#[tokio::test]
async fn mirror_reports_reach_the_box_only_when_negotiated() -> TestResult {
    bounded(async {
        let (transport, mut received, task) = reporting_box(devlanes_transport::FEATURES);
        let mut options = session_options();
        options.client_id = "0123abcd".into();
        let session = Session::connect(&transport, options).await?;
        assert!(session.report(json!({"ports": [1]})));
        let (id, report) = received.recv().await.ok_or("no report")?;
        assert_eq!((id.as_str(), report), ("0123abcd", json!({"ports": [1]})));
        assert!(session.report(json!({"ports": [1]})));
        assert!(session.report(json!({"ports": [2]})));
        let (_, report) = received.recv().await.ok_or("no second report")?;
        assert_eq!(report, json!({"ports": [2]}), "the repeat was not sent");
        task.abort();

        let (transport, mut received, task) = reporting_box(&[]);
        let session = Session::connect(&transport, session_options()).await?;
        assert!(!session.report(json!({"ports": [1]})));
        // Two ping rounds: the session outlives an unsent report.
        tokio::time::sleep(fast_timing().ping_interval * 3).await;
        assert_eq!(session.end(), None);
        assert!(
            received.try_recv().is_err(),
            "a box without the feature got a report"
        );
        task.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
async fn registered_port_is_dialed() -> TestResult {
    bounded(async {
        let (port, _echo) = echo_server().await?;
        let test_box = start_box(snapshot(vec![unit("api", port, false)]));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        echo_roundtrip(&session, port).await
    })
    .await
}

#[tokio::test]
async fn stopping_a_unit_closes_its_streams_and_refuses_new_ones() -> TestResult {
    bounded(async {
        let (port, _echo) = echo_server().await?;
        let test_box = start_box(snapshot(vec![unit("api", port, false)]));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        let mut stream = session.open(DialTarget::Port { port }).await?;
        stream.write_all(b"before").await?;
        let mut buf = [0u8; 6];
        stream.read_exact(&mut buf).await?;
        let mut stopped = unit("api", port, false);
        stopped.state = "stopped".into();
        test_box
            .registry
            .publish(RegistryEvent::UnitUpserted { unit: stopped });
        // The open stream ends: reads reach EOF (or fail) instead of hanging.
        let mut rest = Vec::new();
        let ended =
            tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut rest)).await;
        assert!(ended.is_ok(), "stream to a stopped unit stays open");
        let refused = session.open(DialTarget::Port { port }).await;
        assert!(
            matches!(
                refused,
                Err(OpenError::Rejected {
                    reason: RejectReason::NotRunning,
                    ..
                })
            ),
            "{refused:?}"
        );
        Ok(())
    })
    .await
}

/// A port nothing lists and a hidden unit's port are refused with the same
/// reason and message, so probing ports tells a client nothing about hidden
/// units.
#[tokio::test]
async fn unregistered_and_hidden_ports_are_refused_alike() -> TestResult {
    bounded(async {
        let (port, _echo) = echo_server().await?;
        let (hidden_port, _hidden_echo) = echo_server().await?;
        let test_box = start_box(snapshot(vec![unit("db", hidden_port, true)]));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        let refusal = |result: Result<_, OpenError>| match result {
            Err(OpenError::Rejected { reason, message }) => Some((reason, message)),
            _ => None,
        };
        let unregistered = refusal(session.open(DialTarget::Port { port }).await);
        let hidden = refusal(session.open(DialTarget::Port { port: hidden_port }).await);
        assert_eq!(
            unregistered.as_ref().map(|(reason, _)| *reason),
            Some(RejectReason::NotRegistered)
        );
        assert_eq!(hidden, unregistered);
        Ok(())
    })
    .await
}

/// A unit that becomes hidden leaves the client's registry and one that is
/// shown again comes back, while the box keeps refusing a port a hidden unit
/// lists, also when a visible unit lists it too, as if nothing listed it.
/// Hidden units never reach the client, in events or in a resync.
#[tokio::test]
async fn hidden_units_never_reach_the_client() -> TestResult {
    bounded(async {
        let (port, _echo) = echo_server().await?;
        let test_box = start_box(snapshot(vec![unit("api", port, false)]));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        let mut watch = session.registry().subscribe();
        let named = |registry: &Registry, name: &str| registry.units().any(|u| u.key.name == name);

        test_box.registry.publish(RegistryEvent::UnitUpserted {
            unit: unit("api", port, true),
        });
        watch.wait_for(|registry| !named(registry, "api")).await?;
        let refused = session.open(DialTarget::Port { port }).await;
        assert!(
            matches!(
                refused,
                Err(OpenError::Rejected {
                    reason: RejectReason::NotRegistered,
                    ..
                })
            ),
            "{refused:?}"
        );

        test_box.registry.publish(RegistryEvent::UnitUpserted {
            unit: unit("api", port, false),
        });
        watch.wait_for(|registry| named(registry, "api")).await?;
        echo_roundtrip(&session, port).await?;

        // A hidden unit on the same port wins, and the client sees only the
        // others. `marker` tells the client the resync arrived, and the box
        // switches its own copy before it sends one.
        test_box.registry.replace(snapshot(vec![
            unit("api", port, false),
            unit("vault", port, true),
            unit("marker", 1, false),
        ]));
        watch.wait_for(|registry| named(registry, "marker")).await?;
        assert_eq!(session.registry().current().units().count(), 2);
        let refused = session.open(DialTarget::Port { port }).await;
        assert!(
            matches!(
                refused,
                Err(OpenError::Rejected {
                    reason: RejectReason::NotRegistered,
                    ..
                })
            ),
            "{refused:?}"
        );
        assert!(!named(&session.registry().current(), "vault"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn registry_changes_apply_mid_session() -> TestResult {
    bounded(async {
        let (port, _echo) = echo_server().await?;
        let test_box = start_box(snapshot(Vec::new()));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        let mut watch = session.registry().subscribe();
        assert!(session.open(DialTarget::Port { port }).await.is_err());

        test_box.registry.publish(RegistryEvent::UnitUpserted {
            unit: unit("late", port, false),
        });
        watch
            .wait_for(|registry| registry.mirrored_ports().contains_key(&port))
            .await?;
        echo_roundtrip(&session, port).await?;

        test_box.registry.publish(RegistryEvent::UnitRemoved {
            unit: unit("late", port, false).key,
        });
        watch
            .wait_for(|registry| registry.mirrored_ports().is_empty())
            .await?;
        let result = session.open(DialTarget::Port { port }).await;
        assert!(matches!(result, Err(OpenError::Rejected { .. })));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn sync_subscription_carries_manifest_chunks_and_deletions() -> TestResult {
    bounded(async {
        let test_box = start_box(snapshot(Vec::new()));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        let mut sync = session.subscribe_sync(json!({"folder": "ext"})).await?;
        let mut messages = Vec::new();
        while let Some(message) = sync.next().await {
            messages.push(message?);
        }
        assert_eq!(messages.len(), 3);
        assert!(matches!(
            &messages[1],
            SyncMessage::Chunk { path, data, last: true, .. }
                if path == "a.js" && data.as_ref() == b"\0binary\xff"
        ));

        let mut refused = session.subscribe_sync(json!({"folder": "other"})).await?;
        assert!(matches!(refused.next().await, Some(Err(_))));

        // Client input reaches the source in order, and the end marker is explicit.
        let mut echo = session.subscribe_sync(json!({"folder": "echo"})).await?;
        for batch in 0..20 {
            echo.send(json!({"batch": batch})).await?;
        }
        echo.finish_input().await?;
        match echo.next().await {
            Some(Ok(SyncMessage::Manifest(Value::Array(values)))) => {
                assert_eq!(values.len(), 20);
                assert_eq!(values[19], json!({"batch": 19}));
            }
            other => panic!("unexpected {other:?}"),
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn frozen_link_hits_ping_timeout() -> TestResult {
    bounded(async {
        let test_box = start_box(snapshot(Vec::new()));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        let link = test_box.transport.last_link().ok_or("no link")?;
        link.freeze();
        let started = tokio::time::Instant::now();
        assert_eq!(session.closed().await, SessionEnd::PingTimeout);
        // One interval to send the ping plus the timeout, with scheduling slack.
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            session
                .subscribe_sync(json!({"folder": "ext"}))
                .await
                .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn reconnect_replaces_client_state_with_new_snapshot() -> TestResult {
    bounded(async {
        let test_box = start_box(snapshot(vec![unit("old", 20000, false)]));
        let backoff = Backoff::new(Duration::from_millis(20), Duration::from_millis(100));
        let link = Link::spawn(
            Arc::new(test_box.transport.clone()),
            session_options(),
            backoff,
        );
        let first = link.connected().await?;
        assert!(
            link.registry()
                .current()
                .mirrored_ports()
                .contains_key(&20000)
        );

        // Refuse once so the link has to back off, then change state while it is down.
        test_box.transport.refuse(false);
        test_box.transport.last_link().ok_or("no link")?.sever();
        assert_ne!(first.closed().await, SessionEnd::Closed);
        let mut state = link.state();
        state
            .wait_for(|state| matches!(state, LinkState::Retrying { .. }))
            .await?;
        // Disconnected clients keep the last known state so mirrors stay bound.
        assert!(
            link.registry()
                .current()
                .mirrored_ports()
                .contains_key(&20000)
        );
        test_box
            .registry
            .replace(snapshot(vec![unit("new", 20001, false)]));
        test_box.transport.accept();

        let mut watch = link.registry().subscribe();
        watch
            .wait_for(|registry| {
                let ports: Vec<_> = registry.mirrored_ports().keys().copied().collect();
                ports == [20001]
            })
            .await?;
        let second = link.connected().await?;
        assert!(second.end().is_none());
        assert!(test_box.transport.connections() >= 2);
        link.shutdown().await;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn permanent_transport_failure_stops_the_link() -> TestResult {
    bounded(async {
        let test_box = start_box(snapshot(Vec::new()));
        test_box.transport.refuse(true);
        let link = Link::spawn(
            Arc::new(test_box.transport.clone()),
            session_options(),
            Backoff::default(),
        );
        assert!(link.connected().await.is_err());
        assert!(matches!(&*link.state().borrow(), LinkState::Failed { .. }));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn box_closes_silent_client() -> TestResult {
    bounded(async {
        let (transport, mut listener) = memory_transport();
        let registry = SharedRegistry::new(snapshot(Vec::new()), 8);
        let services = BoxServices::new(
            Arc::new(registry),
            Arc::new(LoopbackDialer),
            Arc::new(TestSync),
            Arc::new(devlanes_transport::NoPairing),
        );
        let server = tokio::spawn(async move {
            let link = listener.accept().await.ok_or("no link")?;
            let mut options = ServeOptions::new("box");
            options.timing = fast_timing();
            serve(link, services, options)
                .await
                .map_err(|e| e.to_string())
        });
        let session = Session::connect(&transport, session_options()).await?;
        transport.last_link().ok_or("no link")?.freeze();
        let result = server.await?;
        assert!(result.is_err_and(|e| e.contains("stopped responding")));
        drop(session);
        Ok(())
    })
    .await
}

/// A unit of kind `kind` in the test lane.
fn unit_of(kind: UnitKind, name: &str, hidden: bool) -> UnitInfo {
    let mut info = unit(name, 0, hidden);
    info.key.kind = kind;
    info.ports.clear();
    info
}

/// A request following the log of the service `name`.
fn follow(name: &str) -> LogRequest {
    let mut request = LogRequest::new(unit_of(UnitKind::Service, name, false).key);
    request.follow = true;
    request
}

/// The first event of `stream`, which must be a page.
async fn first_page(stream: &mut LogStream) -> TestResult {
    match stream.next().await {
        Some(Ok(LogEvent::Page { .. })) => Ok(()),
        other => Err(format!("expected a page, got {other:?}").into()),
    }
}

/// The code the box ended `stream` with.
async fn refusal(stream: &mut LogStream) -> Result<(String, String), String> {
    match stream.next().await {
        Some(Err(LogStreamError::Remote(LogError { code, message }))) => Ok((code, message)),
        other => Err(format!("expected a refusal, got {other:?}")),
    }
}

/// The page, every line in batches no larger than a frame's budget, the skip
/// and the end arrive as the source sent them, through compression, and the
/// box lowers a requested tail and page budget above its limits to them.
#[tokio::test]
async fn a_log_stream_carries_the_page_lines_and_skips() -> TestResult {
    bounded(async {
        let test_box = start_box(snapshot(vec![unit("web", 20000, false)]));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        let mut request = follow("web");
        request.tail = Some(5000);
        request.max_bytes = Some(MAX_PAGE_BYTES * 4);
        let mut stream = session.open_logs(request).await?;
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event?);
        }
        let (page, rest) = events.split_first().ok_or("no events")?;
        assert_eq!(
            *page,
            LogEvent::Page {
                items: (1..4).map(log_entry).collect(),
                truncated: true,
                resume: Some(3),
            }
        );
        let (skip, batches) = rest.split_last().ok_or("no skip")?;
        assert_eq!(*skip, LogEvent::Skipped { lines: 4 });
        let mut lines = Vec::new();
        for batch in batches {
            let LogEvent::Lines(batch) = batch else {
                return Err(format!("expected lines, got {batch:?}").into());
            };
            let text: usize = batch.iter().map(|line| line.text.len()).sum();
            assert!(text <= LINES_BATCH_BYTES, "a batch of {text} bytes");
            lines.extend(batch.iter().cloned());
        }
        assert!(batches.len() > 1, "all lines went in one frame");
        assert_eq!(lines, web_lines());
        let opened = test_box.logs.opened();
        assert_eq!(opened.len(), 1);
        assert_eq!(
            (opened[0].tail, opened[0].max_bytes),
            (Some(MAX_TAIL), Some(MAX_PAGE_BYTES))
        );
        Ok(())
    })
    .await
}

/// A hidden service, one that does not exist and a container are refused
/// with the same code and message, and the box's log source never hears of
/// them.
#[tokio::test]
async fn hidden_and_unknown_units_are_refused_alike() -> TestResult {
    bounded(async {
        let test_box = start_box(snapshot(vec![
            unit("vault", 20001, true),
            unit_of(UnitKind::Container, "db", false),
        ]));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        let container = LogRequest::new(unit_of(UnitKind::Container, "db", false).key);
        let mut answers = Vec::new();
        for request in [follow("vault"), follow("nope"), container] {
            let mut stream = session.open_logs(request).await?;
            answers.push(refusal(&mut stream).await?);
        }
        assert_eq!(answers[0].0, LogError::NOT_REGISTERED);
        assert!(
            answers.iter().all(|answer| *answer == answers[0]),
            "{answers:?}"
        );
        assert!(test_box.logs.opened().is_empty());
        Ok(())
    })
    .await
}

/// A service that goes away, a task that becomes hidden and a service whose
/// lane goes away end their streams with the same refusal as a unit that
/// never existed.
#[tokio::test]
async fn log_streams_end_when_their_unit_leaves_or_hides() -> TestResult {
    bounded(async {
        let test_box = start_box(snapshot(vec![
            unit("api", 20000, false),
            unit("worker", 20001, false),
            unit_of(UnitKind::Task, "migrate", false),
        ]));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        let mut api = session.open_logs(follow("api")).await?;
        let mut worker = session.open_logs(follow("worker")).await?;
        let mut task = LogRequest::new(unit_of(UnitKind::Task, "migrate", false).key);
        task.follow = true;
        let mut migrate = session.open_logs(task).await?;
        for stream in [&mut api, &mut worker, &mut migrate] {
            first_page(stream).await?;
        }

        test_box.registry.publish(RegistryEvent::UnitRemoved {
            unit: unit("api", 20000, false).key,
        });
        assert_eq!(refusal(&mut api).await?.0, LogError::NOT_REGISTERED);
        test_box.registry.publish(RegistryEvent::UnitUpserted {
            unit: unit_of(UnitKind::Task, "migrate", true),
        });
        assert_eq!(refusal(&mut migrate).await?.0, LogError::NOT_REGISTERED);
        test_box
            .registry
            .publish(RegistryEvent::LaneRemoved { lane: lane() });
        assert_eq!(refusal(&mut worker).await?.0, LogError::NOT_REGISTERED);
        for stream in [&mut api, &mut worker, &mut migrate] {
            assert!(stream.next().await.is_none());
        }
        Ok(())
    })
    .await
}

/// Opens a stream following `name` once the box has a free slot, retrying
/// while it still counts a closed stream.
async fn open_when_free(session: &Session, name: &str) -> Result<LogStream, String> {
    loop {
        let mut stream = session
            .open_logs(follow(name))
            .await
            .map_err(|error| error.to_string())?;
        match stream.next().await {
            Some(Ok(LogEvent::Page { .. })) => return Ok(stream),
            Some(Err(error)) if error.code() == Some(LogError::TOO_MANY_STREAMS) => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            other => return Err(format!("unexpected {other:?}")),
        }
    }
}

/// A session holds at most eight log streams; the next one is refused, and
/// a stream revoked or closed makes room again.
#[tokio::test]
async fn a_session_holds_a_limited_number_of_log_streams() -> TestResult {
    bounded(async {
        let test_box = start_box(snapshot(vec![
            unit("api", 20000, false),
            unit("worker", 20001, false),
        ]));
        let session = Session::connect(&test_box.transport, session_options()).await?;
        let mut worker = session.open_logs(follow("worker")).await?;
        first_page(&mut worker).await?;
        let mut open = Vec::new();
        for _ in 1..MAX_LOG_STREAMS {
            let mut stream = session.open_logs(follow("api")).await?;
            first_page(&mut stream).await?;
            open.push(stream);
        }
        let mut over = session.open_logs(follow("api")).await?;
        assert_eq!(refusal(&mut over).await?.0, LogError::TOO_MANY_STREAMS);

        test_box.registry.publish(RegistryEvent::UnitRemoved {
            unit: unit("worker", 20001, false).key,
        });
        assert_eq!(refusal(&mut worker).await?.0, LogError::NOT_REGISTERED);
        open.push(open_when_free(&session, "api").await?);
        let mut over = session.open_logs(follow("api")).await?;
        assert_eq!(refusal(&mut over).await?.0, LogError::TOO_MANY_STREAMS);

        open.pop();
        open_when_free(&session, "api").await?;
        Ok(())
    })
    .await
}

/// Against a box without `unit_logs`, because it lists less or has no log
/// source, the client opens nothing and says why.
#[tokio::test]
async fn a_box_without_logs_gets_no_log_stream() -> TestResult {
    bounded(async {
        let without_feature: Vec<String> = FEATURES
            .iter()
            .filter(|name| **name != UNIT_LOGS)
            .map(|name| (*name).to_owned())
            .collect();
        let all = names(FEATURES);
        for (features, with_logs) in [(without_feature, true), (all, false)] {
            let mut options = ServeOptions::new("devlanes-test-box");
            options.timing = fast_timing();
            options.features = features;
            let test_box = start_box_with(
                snapshot(vec![unit("web", 20000, false)]),
                options,
                with_logs,
            );
            let session = Session::connect(&test_box.transport, session_options()).await?;
            assert!(!session.has_feature(UNIT_LOGS), "logs: {with_logs}");
            let result = session.open_logs(follow("web")).await;
            assert!(
                matches!(result, Err(LogStreamError::Unsupported)),
                "{result:?}"
            );
            assert!(test_box.logs.opened().is_empty());
        }
        Ok(())
    })
    .await
}

/// A source's error reaches the client with its code, `unsupported` as
/// `Unsupported`; a source that does not answer in time ends with
/// `timeout`; requests that mix directions are refused before the source
/// hears of them; and a line over the entry cap arrives cut and marked.
#[tokio::test]
async fn log_stream_failures_reach_the_client_with_their_code() -> TestResult {
    bounded(async {
        let mut options = ServeOptions::new("devlanes-test-box");
        options.timing = Timing {
            handshake_timeout: Duration::from_millis(300),
            ..fast_timing()
        };
        let services = ["broken", "unsupported", "slow", "web", "long"];
        let units = services
            .iter()
            .enumerate()
            .map(|(index, name)| unit(name, 20000 + index as u16, false))
            .collect();
        let test_box = start_box_with(snapshot(units), options, true);
        let session = Session::connect(&test_box.transport, session_options()).await?;
        for (name, code) in [("broken", "log_unreadable"), ("slow", LogError::TIMEOUT)] {
            let mut stream = session.open_logs(follow(name)).await?;
            assert_eq!(refusal(&mut stream).await?.0, code, "{name}");
        }
        let mut stream = session.open_logs(follow("unsupported")).await?;
        let result = stream.next().await;
        assert!(
            matches!(result, Some(Err(LogStreamError::Unsupported))),
            "{result:?}"
        );

        let mut both = follow("web");
        (both.follow, both.before, both.after) = (false, Some(9), Some(2));
        let mut back = follow("web");
        back.before = Some(9);
        for request in [both, back] {
            let mut stream = session.open_logs(request).await?;
            assert_eq!(refusal(&mut stream).await?.0, LogError::INVALID_REQUEST);
        }
        assert!(test_box.logs.opened().iter().all(|r| r.unit.name != "web"));

        let mut stream = session
            .open_logs(LogRequest::new(unit("long", 0, false).key))
            .await?;
        match stream.next().await {
            Some(Ok(LogEvent::Page { items, .. })) => {
                let text = &items.first().ok_or("an empty page")?.text;
                assert!(text.len() <= MAX_ENTRY_BYTES && text.ends_with(CUT_MARK));
            }
            other => return Err(format!("expected a page, got {other:?}").into()),
        }
        Ok(())
    })
    .await
}
