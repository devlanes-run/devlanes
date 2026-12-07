//! Unit logs served to clients, read from the box daemon's `logs`.
//!
//! The transport has already checked that the client may read the unit. Each
//! stream asks the daemon for one exact unit by its full reference
//! (`project@index:unit`), so neither a cwd nor a glob or tag decides what is
//! read, and lines of any other unit are dropped. The page is one `logs`
//! request; following is a second `logs` request on the same connection that
//! continues after the page's last line, so no line falls between them. Lines
//! are read from the daemon only as fast as the transport takes them: the
//! daemon waits on its own bounded queue meanwhile and reads them from its log
//! files later, so it never drops any. Daemon errors reach the client as their
//! code only; the details, which can name paths and other projects, stay in
//! the box's trace.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use devlanes_client::{Client, Frame, Paths};
use devlanes_proto::{Context, Control, LogLine, Method, Outcome, Page, RpcError, events};
use devlanes_transport::{
    LINES_BATCH_BYTES, LogEntry, LogError, LogEvent, LogFeed, LogRequest, LogSource, UnitKey,
};
use futures_util::{FutureExt, StreamExt, TryStreamExt, stream};
use serde_json::{Value, json};

/// Code of a stream the box daemon failed for another reason than an
/// unknown unit or a lost connection, such as a log it could not read.
pub(crate) const READ_FAILED: &str = "log_read_failed";

/// Code of a stream whose box daemon could not be reached or went away; the
/// client may open it again later.
pub(crate) const UNAVAILABLE: &str = "unavailable";

/// Page lines when the client names no `tail`; the transport's page budget
/// may cut it further.
const DEFAULT_TAIL: usize = devlanes_transport::MAX_TAIL;

/// Daemon error codes that mean the unit, its lane or its project is not
/// there (anymore); the client hears the transport's `not_registered`.
const UNKNOWN: [&str; 4] = [
    "not_found",
    "invalid_reference",
    "project_not_started",
    "units_required",
];

/// [`LogSource`] over the box daemon's socket.
pub(crate) struct DaemonLogs {
    paths: Paths,
    /// The connected client's name from its handshake, for the box's trace.
    client: Arc<Mutex<String>>,
}

impl DaemonLogs {
    /// Reads the daemon behind `paths`; `client` holds the name of the client
    /// these services serve, once its handshake set it.
    pub(crate) fn new(paths: Paths, client: Arc<Mutex<String>>) -> Self {
        Self { paths, client }
    }
}

#[async_trait]
impl LogSource for DaemonLogs {
    /// Checks the unit's name and returns at once; the feed asks the daemon
    /// for the first page, then with `follow` follows right after it.
    async fn open(&self, request: LogRequest) -> Result<LogFeed, LogError> {
        let reference = reference(&request.unit)?;
        let client = self
            .client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        tracing::info!(
            client = %client,
            unit = %reference,
            follow = request.follow,
            "a client opened a unit log"
        );
        let paths = self.paths.clone();
        Ok(stream::once(read(paths, request, reference))
            .try_flatten()
            .boxed())
    }
}

/// Reads the first page of `request` from the daemon behind `paths` and,
/// with `follow`, starts following after it.
async fn read(paths: Paths, request: LogRequest, reference: String) -> Result<LogFeed, LogError> {
    let mut daemon = Client::connect(&paths)
        .await
        .map_err(|error| unavailable(&error))?;
    let data = daemon
        .request(
            Method::Logs,
            page_params(&request, &reference),
            Context::default(),
        )
        .await
        .map_err(daemon_error)?;
    let page: Page<LogLine> = serde_json::from_value(data).map_err(|error| {
        tracing::warn!(%error, unit = %reference, "the box daemon sent a malformed log page");
        LogError::new(READ_FAILED, "the box daemon sent a malformed page")
    })?;
    let name = request.unit.name.clone();
    let items: Vec<LogEntry> = page
        .items
        .into_iter()
        .filter_map(|line| own(line, &name))
        .collect();
    let truncated = match request.after {
        // A forward read's `truncated` says newer lines remain; the client
        // asks whether older ones exist.
        Some(after) => after > 0 || items.first().is_some_and(|item| item.seq > 1),
        None => page.truncated,
    };
    let last = items.last().map(|item| item.seq).or(request.after);
    let first = LogEvent::Page {
        items,
        truncated,
        resume: last,
    };
    let head = stream::once(async move { Ok(first) });
    if !request.follow {
        return Ok(head.boxed());
    }
    let params = follow_params(&request, &reference, last);
    daemon
        .begin_request(Method::Logs, params, Context::default())
        .await
        .map_err(daemon_error)?;
    Ok(head.chain(follow(daemon, name)).boxed())
}

/// The daemon's reference of `unit`, `project@index:unit`. A name the daemon
/// would read as a glob, a tag or a cursor is refused like an unknown unit,
/// so a stream never reads more than the one unit the transport authorized.
fn reference(unit: &UnitKey) -> Result<String, LogError> {
    let plain = |part: &str| {
        !part.is_empty()
            && !part.starts_with('+')
            && !part.contains(['*', '?', '[', ']', '{', '}', ':', '@', ',', '\\', '#'])
    };
    if !plain(&unit.lane.project) || !plain(&unit.lane.lane) || !plain(&unit.name) {
        return Err(LogError::new(
            LogError::NOT_REGISTERED,
            "unit is not registered on this box",
        ));
    }
    Ok(format!(
        "{}@{}:{}",
        unit.lane.project, unit.lane.lane, unit.name
    ))
}

/// `logs` params of the first page: the newest `tail` lines, or with `before`
/// those older than it, or with `after` the first `tail` lines newer than it.
fn page_params(request: &LogRequest, reference: &str) -> Value {
    let name = &request.unit.name;
    let lines = request.tail.unwrap_or(DEFAULT_TAIL).max(1);
    let mut params = json!({
        "units": [reference],
        "max_bytes": request.max_bytes,
        "styled": request.styled,
    });
    match (request.before, request.after) {
        (Some(before), _) => {
            params["cursor"] = json!(format!("before:{name}#{before}"));
            params["tail"] = json!(lines);
        }
        (None, Some(after)) => {
            params["cursor"] = json!(format!("{name}#{after}"));
            params["head"] = json!(lines);
        }
        (None, None) => params["tail"] = json!(lines),
    }
    params
}

/// `logs` params that follow after `last`, the newest line the client has;
/// without one the unit had no lines yet and following starts at its first.
fn follow_params(request: &LogRequest, reference: &str, last: Option<u64>) -> Value {
    let mut params = json!({
        "units": [reference],
        "follow": true,
        "styled": request.styled,
    });
    if let Some(last) = last {
        params["cursor"] = json!(format!("{}#{last}", request.unit.name));
    }
    params
}

/// The daemon's line as the transport's entry, when it belongs to the unit
/// `name`; a line of any other unit is dropped.
fn own(line: LogLine, name: &str) -> Option<LogEntry> {
    if line.unit != name {
        tracing::warn!(unit = %name, other = %line.unit, "dropped a line of another unit from a unit log");
        return None;
    }
    Some(LogEntry {
        seq: line.seq,
        timestamp_ms: line.timestamp_ms,
        text: line.text,
        level: line.level,
        styled: line.styled,
    })
}

/// An [`UNAVAILABLE`] error for a daemon that could not be reached or went
/// away; `error` stays on the box.
fn unavailable(error: &dyn std::fmt::Display) -> LogError {
    tracing::debug!(%error, "lost the box daemon while serving a unit log");
    LogError::new(UNAVAILABLE, "the box daemon is not available")
}

/// The client's error for a failed daemon request.
fn daemon_error(error: devlanes_client::Error) -> LogError {
    match error {
        devlanes_client::Error::Rpc(error) => rpc_error(error),
        error => unavailable(&error),
    }
}

/// The client's error for the daemon's refusal: its code, never its data.
fn rpc_error(error: RpcError) -> LogError {
    tracing::debug!(code = %error.code, data = %error.data, "the box daemon refused a unit log");
    if UNKNOWN.contains(&error.code.as_str()) {
        return LogError::new(
            LogError::NOT_REGISTERED,
            "unit is not registered on this box",
        );
    }
    LogError::new(READ_FAILED, format!("box daemon: {}", error.code))
}

/// What the next frame of a follow brought.
enum Next {
    Line(LogEntry),
    /// Anything else the connection carries, such as another event or a
    /// line of another unit.
    Other,
    /// The daemon ended the follow, which it does only when it fails or goes
    /// away.
    End(LogError),
}

/// Reads the next frame of the follow of `name` on `daemon`. Cancel-safe: it
/// only awaits [`Client::next_frame`], which keeps a partly read frame
/// buffered.
async fn next(daemon: &mut Client, name: &str) -> Next {
    match daemon.next_frame().await {
        Ok(Frame::Control(Control::Event(event))) if event.event == events::LOG => {
            match serde_json::from_value::<LogLine>(event.data["line"].clone()) {
                Ok(line) => own(line, name).map_or(Next::Other, Next::Line),
                Err(error) => {
                    tracing::warn!(%error, unit = %name, "the box daemon sent a malformed log line");
                    Next::End(LogError::new(
                        READ_FAILED,
                        "the box daemon sent a malformed line",
                    ))
                }
            }
        }
        Ok(Frame::Control(Control::Response(response))) => match response.result {
            Outcome::Ok { .. } => Next::End(unavailable(&"the follow ended")),
            Outcome::Error { error } => Next::End(rpc_error(error)),
        },
        Ok(_) => Next::Other,
        Err(error) => Next::End(unavailable(&error)),
    }
}

/// What a line counts against [`LINES_BATCH_BYTES`].
fn weight(entry: &LogEntry) -> usize {
    entry.text.len() + entry.styled.as_ref().map_or(0, String::len)
}

/// A follow still reading, and its error once the daemon ended it.
struct Following {
    daemon: Client,
    name: String,
    ended: Option<LogError>,
}

/// New lines of the follow of `name` on `daemon`: each item batches the
/// lines that are ready together, up to [`LINES_BATCH_BYTES`]. Nothing is
/// read while the transport does not ask for the next item.
fn follow(
    daemon: Client,
    name: String,
) -> impl futures_util::Stream<Item = Result<LogEvent, LogError>> {
    let start = Following {
        daemon,
        name,
        ended: None,
    };
    stream::unfold(Some(start), |state| async move {
        let mut following = state?;
        if let Some(error) = following.ended.take() {
            return Some((Err(error), None));
        }
        let first = loop {
            match next(&mut following.daemon, &following.name).await {
                Next::Line(line) => break line,
                Next::Other => {}
                Next::End(error) => return Some((Err(error), None)),
            }
        };
        let mut used = weight(&first);
        let mut lines = vec![first];
        while used < LINES_BATCH_BYTES {
            match next(&mut following.daemon, &following.name).now_or_never() {
                None => break,
                Some(Next::Line(line)) => {
                    used += weight(&line);
                    lines.push(line);
                }
                Some(Next::Other) => {}
                Some(Next::End(error)) => {
                    following.ended = Some(error);
                    break;
                }
            }
        }
        Some((Ok(LogEvent::Lines(lines)), Some(following)))
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use devlanes_proto::Event;
    use devlanes_transport::{LaneKey, UnitKind};

    use super::*;
    use crate::test_daemon::{self, TestResult};

    /// The service `name` of lane `acme@4`.
    fn unit(name: &str) -> UnitKey {
        UnitKey {
            lane: LaneKey {
                project: "acme".into(),
                lane: "4".into(),
            },
            kind: UnitKind::Service,
            name: name.into(),
        }
    }

    /// The daemon's line `seq` of `unit`, with colors.
    fn line_of(unit: &str, seq: u64) -> Value {
        json!({
            "unit": unit, "seq": seq, "timestamp_ms": 1000 + seq, "text": format!("line {seq}"),
            "level": null, "styled": format!("\u{1b}[32mline {seq}\u{1b}[0m"),
        })
    }

    /// The daemon's line `seq` of `web`.
    fn line(seq: u64) -> Value {
        line_of("web", seq)
    }

    /// A `log` event carrying `line`.
    fn log_event(line: Value) -> Event {
        Event {
            seq: 0,
            event: events::LOG.into(),
            data: json!({"unit": line["unit"], "line": line}),
        }
    }

    /// The sequence numbers of `items`.
    fn seqs(items: &[LogEntry]) -> Vec<u64> {
        items.iter().map(|item| item.seq).collect()
    }

    /// The first event of the feed `logs` opens for `request`.
    async fn first(
        logs: &DaemonLogs,
        request: LogRequest,
    ) -> Result<LogEvent, Box<dyn std::error::Error + Send + Sync>> {
        let mut feed = logs.open(request).await?;
        Ok(feed.next().await.ok_or("the feed was empty")??)
    }

    /// The box reads the page by the unit's full reference, then follows
    /// from right after the page's last line on the same connection, so no
    /// line is lost or repeated between them; colors pass through, and lines
    /// of another unit are dropped. A daemon that ends the follow leaves the
    /// client a code it may retry on.
    #[tokio::test]
    async fn a_followed_log_continues_after_its_page() -> TestResult {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir()?;
            let paths = test_daemon::home(dir.path())?;
            let (daemon, mut requests) = test_daemon::script_all(&paths, |request| {
                if request.params["follow"] == true {
                    let lines = [line(3), line_of("db", 9), line(4)];
                    let done = Outcome::Ok { data: json!({}) };
                    return (lines.into_iter().map(log_event).collect(), Some(done));
                }
                let items = [line(1), line_of("db", 7), line(2)];
                let page = json!({"items": items, "truncated": true, "next_cursor": null});
                (Vec::new(), Some(Outcome::Ok { data: page }))
            })
            .await?;
            let logs = DaemonLogs::new(paths, Arc::default());
            let mut request = LogRequest::new(unit("web"));
            request.tail = Some(50);
            request.follow = true;
            request.styled = true;
            let mut feed = logs.open(request).await?;
            let Some(Ok(LogEvent::Page {
                items,
                truncated,
                resume,
            })) = feed.next().await
            else {
                return Err("the feed did not start with a page".into());
            };
            assert_eq!(
                (seqs(&items), truncated, resume),
                (vec![1, 2], true, Some(2))
            );
            assert_eq!(
                items[0].styled.as_deref(),
                Some("\u{1b}[32mline 1\u{1b}[0m")
            );
            let mut followed = Vec::new();
            let ended = loop {
                match feed.next().await {
                    Some(Ok(LogEvent::Lines(lines))) => followed.extend(lines),
                    Some(Err(error)) => break error,
                    other => return Err(format!("expected lines, got {other:?}").into()),
                }
            };
            assert_eq!(seqs(&followed), [3, 4]);
            assert_eq!(ended.code, UNAVAILABLE, "{ended}");
            assert!(feed.next().await.is_none(), "the feed ends after its error");
            let page = requests.recv().await.ok_or("no page request")?;
            assert_eq!(page.method, Method::Logs);
            assert_eq!(
                page.params,
                json!({"units": ["acme@4:web"], "tail": 50, "max_bytes": null, "styled": true})
            );
            let follow = requests.recv().await.ok_or("no follow request")?;
            assert_eq!(
                follow.params,
                json!({"units": ["acme@4:web"], "follow": true, "styled": true, "cursor": "web#2"})
            );
            daemon.abort();
            Ok(())
        })
        .await?
    }

    /// `before` reads older lines and `after` newer ones, by the daemon's
    /// cursors, and every page's `truncated` says whether older lines exist.
    /// A unit the daemon does not know, and a name it would read as a glob,
    /// tag or cursor, get the same `not_registered` the transport gives a
    /// hidden unit; other daemon failures keep only their code, never the
    /// daemon's details.
    #[tokio::test]
    async fn cursors_and_refusals_map_to_the_daemon() -> TestResult {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir()?;
            let paths = test_daemon::home(dir.path())?;
            let (daemon, mut requests) = test_daemon::script_all(&paths, |request| {
                let error = |code| Outcome::Error {
                    error: RpcError::new(code, json!({"path": "/home/dev/secret-project"}), 3),
                };
                let page = |items: Vec<Value>, truncated: bool| Outcome::Ok {
                    data: json!({"items": items, "truncated": truncated, "next_cursor": null}),
                };
                let outcome = match request.params["units"][0].as_str() {
                    Some("acme@4:gone") => error("not_found"),
                    Some("acme@4:broken") => error("log_query_failed"),
                    // A forward read that fills its page says newer lines remain.
                    _ => match request.params["cursor"].as_str() {
                        Some("web#0") => page(vec![line(1), line(2)], true),
                        Some("web#5") => page(vec![line(6)], false),
                        Some("web#9") => page(Vec::new(), false),
                        _ => page(vec![line(4)], true),
                    },
                };
                (Vec::new(), Some(outcome))
            })
            .await?;
            let logs = DaemonLogs::new(paths, Arc::default());
            let request = |before: Option<u64>, after: Option<u64>| {
                let mut request = LogRequest::new(unit("web"));
                request.before = before;
                request.after = after;
                request
            };
            for (request, cursor, truncated, resume) in [
                (request(Some(10), None), "before:web#10", true, Some(4)),
                (request(None, Some(0)), "web#0", false, Some(2)),
                (request(None, Some(5)), "web#5", true, Some(6)),
                (request(None, Some(9)), "web#9", true, Some(9)),
            ] {
                let LogEvent::Page {
                    truncated: got,
                    resume: from,
                    ..
                } = first(&logs, request).await?
                else {
                    return Err("not a page".into());
                };
                assert_eq!((got, from), (truncated, resume), "{cursor}");
                let sent = requests.recv().await.ok_or("no request")?;
                assert_eq!(sent.params["cursor"], cursor);
            }
            for (name, code) in [
                ("gone", LogError::NOT_REGISTERED),
                ("broken", READ_FAILED),
                ("web*", LogError::NOT_REGISTERED),
                ("+backend", LogError::NOT_REGISTERED),
                ("web#3", LogError::NOT_REGISTERED),
                ("a\\b", LogError::NOT_REGISTERED),
            ] {
                let Err(error) = first(&logs, LogRequest::new(unit(name))).await else {
                    return Err(format!("{name} was served").into());
                };
                let error = error.downcast::<LogError>().map_err(|e| e.to_string())?;
                assert_eq!(error.code, code, "{name}: {error}");
                assert!(!error.message.contains("secret"), "{name}: {error}");
            }
            let asked: Vec<_> = std::iter::from_fn(|| requests.try_recv().ok())
                .map(|request| request.params["units"][0].clone())
                .collect();
            assert_eq!(
                asked,
                [json!("acme@4:gone"), json!("acme@4:broken")],
                "refused names never reach the daemon"
            );
            daemon.abort();
            Ok(())
        })
        .await?
    }
}
