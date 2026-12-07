//! `remote.logs` on a client daemon, against boxes served over the memory
//! transport with a fake log source. A child of `remote`, whose engine
//! helper it reuses.
//!
//! The boxes' units have no ports, so these clients bind nothing; their port
//! range 30000-30099 is only there for the engine.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use devlanes_daemon::{
    Handler as _, Session,
    integrations::{RemoteConnector, RemotePrompter, RemoteTransport},
};
use devlanes_ipc::Frame;
use devlanes_proto::{Context, Control, Method, Request, RpcError, events::LOG, remote};
use devlanes_transport::{
    Backoff, BoxServices, FEATURES, LaneInfo, LaneKey, LogEntry, LogError, LogEvent, LogFeed,
    LogRequest, LogSource, LoopbackDialer, NoPairing, NoSync, RegistrySnapshot, ServeOptions,
    SharedRegistry, UNIT_LOGS, UnitInfo, UnitKey, UnitKind,
    memory::{MemoryTransport, memory_transport},
    serve,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::{
    sync::{broadcast, mpsc},
    task::JoinHandle,
};

use super::{SOON, engine_with};
use crate::{Harness, LIMIT, eventually, temp};

/// The box lane every unit is in, `acme@4` here.
fn lane() -> LaneKey {
    LaneKey {
        project: "acme".into(),
        lane: "4".into(),
    }
}

/// A unit of kind `kind` named `name`.
fn unit(kind: UnitKind, name: &str, hidden: bool) -> UnitInfo {
    UnitInfo {
        key: UnitKey {
            lane: lane(),
            kind,
            name: name.into(),
        },
        hidden,
        state: "running".into(),
        ports: Vec::new(),
        hosts: Vec::new(),
    }
}

/// Counts a follow feed while the box serves it.
struct Open(Arc<AtomicUsize>);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A log source whose lines the test writes, paging as the box daemon's
/// does. Every unit shares them, which is all these tests need.
struct FakeLogs {
    written: Mutex<Vec<LogEntry>>,
    new: broadcast::Sender<LogEntry>,
    /// Every request, in order.
    opened: Mutex<Vec<LogRequest>>,
    /// Follow feeds the box serves now.
    following: Arc<AtomicUsize>,
    /// Lines of a page without `tail`.
    page: usize,
}

impl FakeLogs {
    fn new() -> Arc<Self> {
        Self::paging(100)
    }

    /// A source whose pages without `tail` hold `page` lines.
    fn paging(page: usize) -> Arc<Self> {
        Arc::new(Self {
            written: Mutex::new(Vec::new()),
            new: broadcast::channel(4096).0,
            opened: Mutex::new(Vec::new()),
            following: Arc::default(),
            page,
        })
    }

    /// Writes line `text`, numbered from 1.
    fn write(&self, text: &str) {
        let mut written = self.written.lock().expect("written");
        let seq = written.len() as u64 + 1;
        let entry = LogEntry {
            seq,
            timestamp_ms: 1_700_000_000_000 + seq,
            text: text.into(),
            level: Some("info".into()),
            styled: None,
        };
        written.push(entry.clone());
        let _ = self.new.send(entry);
    }

    /// The follow requests so far.
    fn follows(&self) -> Vec<LogRequest> {
        let opened = self.opened.lock().expect("opened");
        opened.iter().filter(|r| r.follow).cloned().collect()
    }
}

#[async_trait::async_trait]
impl LogSource for FakeLogs {
    /// A page after `after` holds the first lines after it, any other page
    /// the last ones. `truncated` means older lines exist, and `resume` is
    /// the page's last line, or `after` for an empty page. A follow then
    /// sends every line after `resume`.
    async fn open(&self, request: LogRequest) -> Result<LogFeed, LogError> {
        self.opened.lock().expect("opened").push(request.clone());
        let limit = request.tail.unwrap_or(self.page);
        let (page, backlog, new) = {
            let written = self.written.lock().expect("written");
            let range: Vec<LogEntry> = written
                .iter()
                .filter(|e| request.after.is_none_or(|after| e.seq > after))
                .filter(|e| request.before.is_none_or(|before| e.seq < before))
                .cloned()
                .collect();
            let items: Vec<LogEntry> = if request.after.is_some() {
                range.into_iter().take(limit).collect()
            } else {
                let skip = range.len().saturating_sub(limit);
                range[skip..].to_vec()
            };
            let floor = items
                .first()
                .map(|e| e.seq)
                .or(request.after.map(|after| after + 1))
                .or(request.before)
                .unwrap_or(u64::MAX);
            let resume = items.last().map(|e| e.seq).or(request.after);
            let backlog: Vec<LogEntry> = written
                .iter()
                .filter(|e| resume.is_none_or(|resume| e.seq > resume))
                .cloned()
                .collect();
            let page = LogEvent::Page {
                truncated: written.iter().any(|e| e.seq < floor),
                items,
                resume,
            };
            (page, backlog, self.new.subscribe())
        };
        if !request.follow {
            return Ok(futures_util::stream::iter([Ok(page)]).boxed());
        }
        self.following.fetch_add(1, Ordering::SeqCst);
        let open = Open(self.following.clone());
        let last = backlog.last().map(|e| e.seq);
        let backlog = (!backlog.is_empty()).then_some(Ok(LogEvent::Lines(backlog)));
        let lines = futures_util::stream::unfold((new, open), move |(mut new, open)| async move {
            loop {
                let entry = new.recv().await.ok()?;
                // Lines the backlog already carried.
                if last.is_none_or(|last| entry.seq > last) {
                    return Some((Ok(LogEvent::Lines(vec![entry])), (new, open)));
                }
            }
        });
        Ok(futures_util::stream::iter([Ok(page)])
            .chain(futures_util::stream::iter(backlog))
            .chain(lines)
            .boxed())
    }
}

/// A box on a memory transport, serving every client.
struct FakeBox {
    transport: MemoryTransport,
    task: JoinHandle<()>,
}

impl Drop for FakeBox {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Serves `units` with `logs` as the log source (none: the box has no
/// logs), listing `features`, as devlanes `version`.
fn serve_box(
    units: Vec<UnitInfo>,
    logs: Option<Arc<FakeLogs>>,
    features: &[&str],
    version: &str,
) -> FakeBox {
    let (transport, mut listener) = memory_transport();
    let registry = SharedRegistry::new(
        RegistrySnapshot {
            lanes: vec![LaneInfo {
                key: lane(),
                index: 4,
                domain: None,
            }],
            units,
        },
        64,
    );
    let mut services = BoxServices::new(
        Arc::new(registry),
        Arc::new(LoopbackDialer),
        Arc::new(NoSync),
        Arc::new(NoPairing),
    );
    if let Some(logs) = logs {
        services = services.with_logs(logs);
    }
    let mut options = ServeOptions::new(format!("devlanes {version}"));
    options.features = features.iter().map(|f| (*f).to_owned()).collect();
    let task = tokio::spawn(async move {
        while let Some(stream) = listener.accept().await {
            tokio::spawn(serve(stream, services.clone(), options.clone()));
        }
    });
    FakeBox { transport, task }
}

/// Hands out each box's memory transport by name, retrying fast.
struct Boxes(BTreeMap<String, MemoryTransport>);

#[async_trait::async_trait]
impl RemoteConnector for Boxes {
    async fn transport(
        &self,
        host: &str,
        _: Arc<dyn RemotePrompter>,
        _: bool,
    ) -> Result<RemoteTransport, RpcError> {
        let transport = self.0.get(host).cloned().expect("a test box");
        Ok(RemoteTransport {
            transport: Arc::new(transport),
            kind: "memory",
        })
    }

    fn backoff(&self) -> Backoff {
        Backoff::new(Duration::from_millis(50), Duration::from_millis(200))
    }
}

/// A client engine connected to each of `boxes`.
async fn client(tmp: &crate::Temp, boxes: &[(&str, &FakeBox)]) -> Harness {
    let connector = Boxes(
        boxes
            .iter()
            .map(|(name, side)| ((*name).to_owned(), side.transport.clone()))
            .collect(),
    );
    let h = engine_with(
        &tmp.path.join("client"),
        "30000-30099",
        Some(Arc::new(connector)),
        None,
    )
    .await;
    for (name, _) in boxes {
        let connected = h
            .call(
                Method::Connect,
                json!({"host": name, "background": true}),
                Context::default(),
            )
            .await
            .expect("connect");
        assert_eq!(connected["state"], "connected", "{connected}");
    }
    h
}

/// `remote.logs` params for `unit` of box `host`.
fn params(host: &str, unit: &str) -> Value {
    json!({"host": host, "lane": "acme@4", "unit": unit})
}

/// A `remote.logs` follow in flight.
struct Follow {
    session: Session,
    frames: mpsc::Receiver<Frame>,
    call: JoinHandle<Result<Value, RpcError>>,
}

impl Follow {
    /// Starts following with `params` plus `follow: true`.
    fn start(h: &Harness, mut params: Value) -> Self {
        params["follow"] = json!(true);
        let (session, frames) = h.session();
        let request = Request {
            id: 1,
            method: Method::RemoteLogs,
            params,
            context: Context::default(),
        };
        let engine = h.engine.clone();
        let on = session.clone();
        let call = tokio::spawn(async move { engine.handle(request, on).await });
        Self {
            session,
            frames,
            call,
        }
    }

    /// The texts of the next `count` lines, skipping other events.
    async fn lines(&mut self, count: usize) -> Vec<String> {
        let mut texts = Vec::new();
        while texts.len() < count {
            let frame = tokio::time::timeout(SOON, self.frames.recv())
                .await
                .expect("a line in time")
                .expect("an open session");
            if let Frame::Control(Control::Event(event)) = frame
                && event.event == LOG
            {
                assert_eq!(event.data["host"], "box", "{}", event.data);
                texts.push(
                    event.data["line"]["text"]
                        .as_str()
                        .expect("text")
                        .to_owned(),
                );
            }
        }
        texts
    }

    /// Reads until a `remote.logs.state` of `state`.
    async fn state(&mut self, state: &str) {
        loop {
            let frame = tokio::time::timeout(SOON, self.frames.recv())
                .await
                .expect("the state in time")
                .expect("an open session");
            if let Frame::Control(Control::Event(event)) = frame
                && event.event == remote::LOGS_STATE_EVENT
                && event.data["state"] == state
            {
                return;
            }
        }
    }

    /// The sequence numbers of the lines up to line `last`, and how many
    /// lines `remote.logs.state` said were skipped meanwhile.
    async fn until(&mut self, last: u64) -> (Vec<u64>, u64) {
        let (mut seqs, mut skipped) = (Vec::new(), 0);
        while seqs.last() != Some(&last) {
            let frame = tokio::time::timeout(SOON, self.frames.recv())
                .await
                .expect("a line in time")
                .expect("an open session");
            let Frame::Control(Control::Event(event)) = frame else {
                continue;
            };
            if event.event == LOG {
                seqs.push(event.data["line"]["seq"].as_u64().expect("seq"));
            } else if event.event == remote::LOGS_STATE_EVENT {
                skipped += event.data["skipped"].as_u64().unwrap_or(0);
            }
        }
        (seqs, skipped)
    }

    /// Leaves, as a client that disconnects, and returns the answer.
    async fn leave(self) -> Result<Value, RpcError> {
        self.session.disconnected().cancel();
        tokio::time::timeout(SOON, self.call)
            .await
            .expect("the follow ends")
            .expect("the call task")
    }
}

/// A read pages back with its cursor and filters what the box sent. Two
/// followers share one stream from the box, a late one starts from the
/// feed's ring, and the stream stays open for a while after the last one
/// left, for a follower that comes right back, then closes.
#[tokio::test(flavor = "multi_thread")]
async fn followers_share_one_box_stream_that_lingers() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let logs = FakeLogs::new();
        for text in ["boot", "GET /one", "GET /two"] {
            logs.write(text);
        }
        let side = serve_box(
            vec![unit(UnitKind::Service, "web", false)],
            Some(logs.clone()),
            FEATURES,
            "0.20.0",
        );
        let h = client(&tmp, &[("box", &side)]).await;
        let read = |extra: Value| {
            let mut p = params("box", "web");
            p.as_object_mut()
                .expect("params")
                .extend(extra.as_object().expect("extra").clone());
            h.call(Method::RemoteLogs, p, Context::default())
        };
        let texts = |page: &Value| -> Vec<String> {
            page["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|line| line["text"].as_str().expect("text").to_owned())
                .collect()
        };

        let page = read(json!({"tail": 2})).await.expect("page");
        assert_eq!(texts(&page), ["GET /one", "GET /two"], "{page}");
        assert_eq!(page["next_cursor"], "before:web#2", "{page}");
        let older = read(json!({"cursor": page["next_cursor"]}))
            .await
            .expect("older");
        assert_eq!(texts(&older), ["boot"], "{older}");
        assert_eq!(older["truncated"], false, "{older}");
        let matched = read(json!({"grep": "GET", "tail": 1})).await.expect("grep");
        assert_eq!(texts(&matched), ["GET /two"], "{matched}");
        assert_eq!(matched["next_cursor"], "before:web#3", "{matched}");
        let forward = read(json!({"cursor": "web#1"})).await.expect_err("forward");
        assert_eq!(forward.code, "bad_request", "{forward:?}");

        let mut first = Follow::start(
            &h,
            json!({"host": "box", "lane": "acme@4", "unit": "web", "tail": 2}),
        );
        // `live` comes before the page's lines.
        first.state("live").await;
        assert_eq!(first.lines(2).await, ["GET /one", "GET /two"]);
        let mut second = Follow::start(
            &h,
            json!({"host": "box", "lane": "acme@4", "unit": "web", "grep": "boot"}),
        );
        assert_eq!(second.lines(1).await, ["boot"]);
        logs.write("GET /three");
        logs.write("boot again");
        assert_eq!(first.lines(2).await, ["GET /three", "boot again"]);
        assert_eq!(second.lines(1).await, ["boot again"]);
        assert_eq!(logs.follows().len(), 1, "one stream from the box");

        first.leave().await.expect("first leaves");
        second.leave().await.expect("second leaves");
        let mut back = Follow::start(&h, params("box", "web"));
        assert_eq!(
            back.lines(5).await.len(),
            5,
            "the ring still holds every line"
        );
        assert_eq!(
            logs.follows().len(),
            1,
            "a follower back within the linger reuses it"
        );
        back.leave().await.expect("leaves again");
        let closed = eventually(Duration::from_secs(15), || async {
            (logs.following.load(Ordering::SeqCst) == 0).then_some(())
        })
        .await;
        assert!(closed.is_some(), "the box stream closes after the linger");
        h.close().await;
    })
    .await
    .expect("timeout");
}

/// A follow waits while the box reconnects and then continues after the
/// last line it got, without repeating or losing lines, also when more
/// lines were written meanwhile than the box's page after a cursor holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_follow_continues_after_the_box_reconnects() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let logs = FakeLogs::paging(2);
        logs.write("one");
        logs.write("two");
        let side = serve_box(
            vec![unit(UnitKind::Task, "migrate", false)],
            Some(logs.clone()),
            FEATURES,
            "0.20.0",
        );
        let h = client(&tmp, &[("box", &side)]).await;
        let mut follow = Follow::start(&h, params("box", "migrate"));
        follow.state("live").await;
        assert_eq!(follow.lines(2).await, ["one", "two"]);

        // Kept away until the follow saw it go, however fast a retry is.
        side.transport.refuse(false);
        side.transport.last_link().expect("a link").sever();
        follow.state("waiting_for_box").await;
        let written = ["three", "four", "five", "six", "seven"];
        for text in written {
            logs.write(text);
        }
        side.transport.accept();
        follow.state("live").await;
        logs.write("eight");
        let mut expected = written.to_vec();
        expected.push("eight");
        assert_eq!(follow.lines(expected.len()).await, expected);
        let follows = logs.follows();
        assert_eq!(follows.len(), 2, "{follows:?}");
        assert_eq!(follows[1].after, Some(2), "{follows:?}");
        follow.leave().await.expect("leaves");
        h.close().await;
    })
    .await
    .expect("timeout");
}

/// A follower that reads slower than the box writes falls behind the feed,
/// continues from its ring and hears how many lines the ring no longer
/// had: it never gets a line twice or out of order.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_follower_catches_up_from_the_ring() {
    const LINES: u64 = 3000;
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let logs = FakeLogs::new();
        let side = serve_box(
            vec![unit(UnitKind::Service, "web", false)],
            Some(logs.clone()),
            FEATURES,
            "0.20.0",
        );
        let h = client(&tmp, &[("box", &side)]).await;
        let mut slow = Follow::start(&h, params("box", "web"));
        slow.state("live").await;
        let mut quick = Follow::start(&h, params("box", "web"));
        quick.state("live").await;
        // In small groups, each its own broadcast item, which the quick one
        // reads before the next. The slow one reads nothing until all lines
        // went past it.
        for group in (1..=LINES).collect::<Vec<_>>().chunks(5) {
            for n in group {
                logs.write(&format!("line {n}"));
            }
            quick.until(*group.last().expect("a line")).await;
        }
        let (seqs, skipped) = slow.until(LINES).await;
        assert!(
            seqs.windows(2).all(|pair| pair[0] < pair[1]),
            "out of order"
        );
        assert!(skipped > 0, "the slow follower fell behind the ring");
        assert_eq!(seqs.len() as u64 + skipped, LINES);
        slow.leave().await.expect("leaves");
        quick.leave().await.expect("leaves");
        h.close().await;
    })
    .await
    .expect("timeout");
}

/// What a request for a box, a unit or a box version that cannot be read
/// answers, read or followed, and the most logs one box follows at once.
#[tokio::test(flavor = "multi_thread")]
async fn box_logs_refusals_say_why() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let logs = FakeLogs::new();
        let mut units: Vec<UnitInfo> = (0..9)
            .map(|n| unit(UnitKind::Service, &format!("svc{n}"), false))
            .collect();
        units.push(unit(UnitKind::Service, "vault", true));
        units.push(unit(UnitKind::Container, "db", false));
        let side = serve_box(units.clone(), Some(logs.clone()), FEATURES, "0.20.0");
        let older: Vec<&str> = FEATURES
            .iter()
            .copied()
            .filter(|f| *f != UNIT_LOGS)
            .collect();
        let old = serve_box(units.clone(), Some(logs.clone()), &older, "0.17.1");
        let bare = serve_box(units, None, FEATURES, "0.20.0");
        let h = client(&tmp, &[("box", &side), ("old", &old), ("bare", &bare)]).await;

        for (host, unit, code) in [
            ("ghost", "svc0", "box_unknown"),
            ("box", "vault", "box_unit_unknown"),
            ("box", "nope", "box_unit_unknown"),
            ("box", "db", "box_unit_unknown"),
            ("old", "svc0", "box_logs_unsupported"),
            ("bare", "svc0", "box_logs_unsupported"),
        ] {
            let read = h
                .call(Method::RemoteLogs, params(host, unit), Context::default())
                .await;
            let follow = Follow::start(&h, params(host, unit))
                .call
                .await
                .expect("the call task");
            for answer in [read, follow] {
                let error = answer.expect_err(code);
                assert_eq!(
                    (host, unit, error.code.as_str()),
                    (host, unit, code),
                    "{error:?}"
                );
                assert!(error.data["message"].is_string(), "{error:?}");
            }
        }
        let old_error = h
            .call(
                Method::RemoteLogs,
                params("old", "svc0"),
                Context::default(),
            )
            .await
            .expect_err("unsupported");
        assert_eq!(old_error.data["version"], "0.17.1", "{old_error:?}");

        // Seven follows leave the box's eighth stream to reads.
        let mut follows = Vec::new();
        for n in 0..7 {
            let mut follow = Follow::start(&h, params("box", &format!("svc{n}")));
            follow.state("live").await;
            follows.push(follow);
        }
        h.call(
            Method::RemoteLogs,
            params("box", "svc8"),
            Context::default(),
        )
        .await
        .expect("a read while seven logs are followed");
        let full = Follow::start(&h, params("box", "svc8"))
            .call
            .await
            .expect("call");
        let full = full.expect_err("full");
        assert_eq!(
            (full.code.as_str(), &full.data["limit"]),
            ("box_log_streams_full", &json!(7))
        );
        follows
            .pop()
            .expect("a follow")
            .leave()
            .await
            .expect("leaves");
        let mut replacing = Follow::start(&h, params("box", "svc8"));
        replacing.state("live").await;
        replacing.leave().await.expect("leaves");
        for follow in follows {
            follow.leave().await.expect("leaves");
        }
        h.close().await;
    })
    .await
    .expect("timeout");
}
