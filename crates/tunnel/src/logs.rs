//! Unit logs served to clients, read from the box daemon's `logs`.
//!
//! The transport has already checked that the client may read the unit. Each
//! stream asks the daemon for one exact unit by its full reference
//! (`project@index:unit`), so neither a cwd nor a glob or tag decides what is
//! read. The page is one `logs` request; following is a second `logs` request
//! on the same connection that continues after the page's last line, so no
//! line falls between them. Lines are read from the daemon only as fast as the
//! transport takes them: the daemon waits on its own bounded queue meanwhile
//! and reads them from its log files later, so it never drops any.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use devlanes_client::{Client, Frame, Paths};
use devlanes_proto::{Context, Control, LogLine, Method, Outcome, Page, RpcError, events};
use devlanes_transport::{
    LINES_BATCH_BYTES, LogEntry, LogError, LogEvent, LogFeed, LogRequest, LogSource, UnitKey,
};
use futures_util::{FutureExt, StreamExt, stream};
use serde_json::{Value, json};

/// Code of a stream the box daemon could not serve for another reason than
/// an unknown unit, such as a stopped daemon or a failed read.
pub(crate) const READ_FAILED: &str = "log_read_failed";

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
    /// Reads the first page; with `follow`, starts following right after it.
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
        let mut daemon = Client::connect(&self.paths)
            .await
            .map_err(|error| failed(format!("box daemon: {error}")))?;
        let data = daemon
            .request(
                Method::Logs,
                page_params(&request, &reference),
                Context::default(),
            )
            .await
            .map_err(daemon_error)?;
        let page: Page<LogLine> = serde_json::from_value(data)
            .map_err(|error| failed(format!("the box daemon sent a malformed page: {error}")))?;
        let items: Vec<LogEntry> = page.items.into_iter().map(entry).collect();
        let last = items.last().map(|item| item.seq).or(request.after);
        let first = LogEvent::Page {
            items,
            truncated: page.truncated,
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
        Ok(head.chain(follow(daemon)).boxed())
    }
}

/// The daemon's reference of `unit`, `project@index:unit`. A name the daemon
/// would read as a glob or a tag is refused like an unknown unit, so a
/// stream never reads more than the one unit the transport authorized.
fn reference(unit: &UnitKey) -> Result<String, LogError> {
    let plain = |part: &str| {
        !part.is_empty()
            && !part.starts_with('+')
            && !part.contains(['*', '?', '[', ']', '{', '}', ':', '@', ','])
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

/// A daemon line as the transport's entry.
fn entry(line: LogLine) -> LogEntry {
    LogEntry {
        seq: line.seq,
        timestamp_ms: line.timestamp_ms,
        text: line.text,
        level: line.level,
        styled: line.styled,
    }
}

/// A [`READ_FAILED`] error.
fn failed(message: String) -> LogError {
    LogError::new(READ_FAILED, message)
}

/// The client's error for a failed daemon request.
fn daemon_error(error: devlanes_client::Error) -> LogError {
    match error {
        devlanes_client::Error::Rpc(error) => rpc_error(error),
        error => failed(format!("box daemon: {error}")),
    }
}

/// The client's error for the daemon's refusal.
fn rpc_error(error: RpcError) -> LogError {
    if UNKNOWN.contains(&error.code.as_str()) {
        tracing::debug!(code = %error.code, data = %error.data, "the box daemon does not know a unit a client reads");
        return LogError::new(
            LogError::NOT_REGISTERED,
            "unit is not registered on this box",
        );
    }
    failed(format!("box daemon: {} ({})", error.code, error.data))
}

/// What the next frame of a follow brought.
enum Next {
    Line(LogEntry),
    /// Anything else the connection carries, such as another event.
    Other,
    /// The daemon ended the follow: cleanly, or with the error.
    End(Option<LogError>),
}

/// Reads the next frame of the follow on `daemon`. Cancel-safe: it only
/// awaits [`Client::next_frame`], which keeps a partly read frame buffered.
async fn next(daemon: &mut Client) -> Next {
    match daemon.next_frame().await {
        Ok(Frame::Control(Control::Event(event))) if event.event == events::LOG => {
            match serde_json::from_value::<LogLine>(event.data["line"].clone()) {
                Ok(line) => Next::Line(entry(line)),
                Err(error) => Next::End(Some(failed(format!(
                    "the box daemon sent a malformed line: {error}"
                )))),
            }
        }
        Ok(Frame::Control(Control::Response(response))) => match response.result {
            Outcome::Ok { .. } => Next::End(None),
            Outcome::Error { error } => Next::End(Some(rpc_error(error))),
        },
        Ok(_) => Next::Other,
        Err(error) => Next::End(Some(failed(format!("box daemon: {error}")))),
    }
}

/// What a line counts against [`LINES_BATCH_BYTES`].
fn weight(entry: &LogEntry) -> usize {
    entry.text.len() + entry.styled.as_ref().map_or(0, String::len)
}

/// A follow still reading, and how it ended once the daemon ended it.
struct Following {
    daemon: Client,
    ended: Option<Option<LogError>>,
}

/// New lines of the follow on `daemon`: each item batches the lines that are
/// ready together, up to [`LINES_BATCH_BYTES`]. Nothing is read while the
/// transport does not ask for the next item.
fn follow(daemon: Client) -> impl futures_util::Stream<Item = Result<LogEvent, LogError>> {
    let start = Following {
        daemon,
        ended: None,
    };
    stream::unfold(Some(start), |state| async move {
        let mut following = state?;
        if let Some(ended) = following.ended.take() {
            return ended.map(|error| (Err(error), None));
        }
        let first = loop {
            match next(&mut following.daemon).await {
                Next::Line(line) => break line,
                Next::Other => {}
                Next::End(error) => return error.map(|error| (Err(error), None)),
            }
        };
        let mut used = weight(&first);
        let mut lines = vec![first];
        while used < LINES_BATCH_BYTES {
            match next(&mut following.daemon).now_or_never() {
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

    /// The daemon's line `seq` of `web`, with colors.
    fn line(seq: u64) -> Value {
        json!({
            "unit": "web", "seq": seq, "timestamp_ms": 1000 + seq, "text": format!("line {seq}"),
            "level": null, "styled": format!("\u{1b}[32mline {seq}\u{1b}[0m"),
        })
    }

    /// The box reads the page by the unit's full reference, then follows
    /// from right after the page's last line on the same connection, so no
    /// line is lost or repeated between them; colors pass through.
    #[tokio::test]
    async fn a_followed_log_continues_after_its_page() -> TestResult {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir()?;
            let paths = test_daemon::home(dir.path())?;
            let (daemon, mut requests) = test_daemon::script_all(&paths, |request| {
                if request.params["follow"] == true {
                    let events = (3..=4)
                        .map(|seq| Event {
                            seq: 0,
                            event: events::LOG.into(),
                            data: json!({"unit": "web", "line": line(seq)}),
                        })
                        .collect();
                    return (events, None);
                }
                let page =
                    json!({"items": [line(1), line(2)], "truncated": true, "next_cursor": null});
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
            let seqs = |items: &[LogEntry]| items.iter().map(|item| item.seq).collect::<Vec<_>>();
            assert_eq!(
                (seqs(&items), truncated, resume),
                (vec![1, 2], true, Some(2))
            );
            assert_eq!(
                items[0].styled.as_deref(),
                Some("\u{1b}[32mline 1\u{1b}[0m")
            );
            let mut followed = Vec::new();
            while followed.len() < 2 {
                match feed.next().await {
                    Some(Ok(LogEvent::Lines(lines))) => followed.extend(lines),
                    other => return Err(format!("expected lines, got {other:?}").into()),
                }
            }
            assert_eq!(seqs(&followed), [3, 4]);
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
    /// cursors. A unit the daemon does not know, and a name it would read as
    /// a glob, get the same `not_registered` the transport gives a hidden
    /// unit; other daemon failures keep their own code.
    #[tokio::test]
    async fn cursors_and_refusals_map_to_the_daemon() -> TestResult {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir()?;
            let paths = test_daemon::home(dir.path())?;
            let (daemon, mut requests) = test_daemon::script_all(&paths, |request| {
                let error = |code| Outcome::Error {
                    error: RpcError::new(code, json!({}), 3),
                };
                let outcome = match request.params["units"][0].as_str() {
                    Some("acme@4:gone") => error("not_found"),
                    Some("acme@4:broken") => error("log_query_failed"),
                    _ => Outcome::Ok {
                        data: json!({"items": [], "truncated": false, "next_cursor": null}),
                    },
                };
                (Vec::new(), Some(outcome))
            })
            .await?;
            let logs = DaemonLogs::new(paths, Arc::default());
            let mut before = LogRequest::new(unit("web"));
            before.before = Some(10);
            before.tail = Some(20);
            let mut after = LogRequest::new(unit("web"));
            after.after = Some(5);
            for (request, cursor) in [(before, "before:web#10"), (after, "web#5")] {
                let mut feed = logs.open(request).await?;
                assert!(matches!(feed.next().await, Some(Ok(LogEvent::Page { .. }))));
                assert!(feed.next().await.is_none(), "a page without follow ends");
                let sent = requests.recv().await.ok_or("no request")?;
                assert_eq!(sent.params["cursor"], cursor);
            }
            for (name, code) in [
                ("gone", LogError::NOT_REGISTERED),
                ("web*", LogError::NOT_REGISTERED),
                ("broken", READ_FAILED),
            ] {
                let Err(error) = logs.open(LogRequest::new(unit(name))).await else {
                    return Err(format!("{name} was served").into());
                };
                assert_eq!(error.code, code, "{name}: {error}");
            }
            let asked: Vec<_> = std::iter::from_fn(|| requests.try_recv().ok())
                .map(|request| request.params["units"][0].clone())
                .collect();
            assert_eq!(
                asked,
                [json!("acme@4:gone"), json!("acme@4:broken")],
                "a glob never reaches the daemon"
            );
            daemon.abort();
            Ok(())
        })
        .await?
    }
}
