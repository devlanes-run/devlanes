//! Unit log streams from the box, with [`crate::UNIT_LOGS`].
//!
//! The client names one service or task by its exact [`UnitKey`]. The box
//! serves it only while its registry shows that unit to the client: a hidden
//! unit is refused like an unknown one, and a stream ends when its unit goes
//! away or becomes hidden. Reading the log belongs to the box's [`LogSource`];
//! the transport authorizes, clamps sizes, batches lines and compresses them.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream::BoxStream;
use futures_util::{FutureExt, SinkExt, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::registry::{Registry, UnitKey, UnitKind};
use crate::session::SessionError;
use crate::sync::{AbortOnDrop, MIN_COMPRESSED, deflate, inflate};
use crate::transport::BoxDuplex;
use crate::wire::{self, Channel, LogFrame, PayloadEncoding, WireError};

/// Most lines a page holds; a larger `tail` is lowered to this.
pub const MAX_TAIL: usize = 1000;

/// Most log bytes a page holds; a larger `max_bytes` is lowered to this.
pub const MAX_PAGE_BYTES: usize = 256 * 1024;

/// Log bytes per `Lines` frame: new lines that are ready together go in one
/// frame up to this size, and a larger batch is split.
pub const LINES_BATCH_BYTES: usize = 64 * 1024;

/// Log streams one client session may hold open at once.
pub const MAX_LOG_STREAMS: usize = 8;

/// Most bytes of each text field of an entry the box sends; a longer field is
/// cut and ends in [`CUT_MARK`].
pub const MAX_ENTRY_BYTES: usize = 64 * 1024;

/// What a field cut at [`MAX_ENTRY_BYTES`] ends with.
pub const CUT_MARK: char = '…';

/// Payload bytes a frame may carry, leaving room for its header under the
/// frame limit.
const MAX_PAYLOAD: usize = crate::wire::MAX_FRAME_LEN - 64 * 1024;

/// Counted for each entry on top of its text, for the JSON around it, so many
/// short lines cannot make a frame much larger than its budget.
const ENTRY_OVERHEAD: usize = 64;

/// How long the box tries to tell a client why its stream ends; a client that
/// stopped reading gets nothing.
const FAREWELL_TIMEOUT: Duration = Duration::from_secs(5);

/// Frames decoded ahead of a client that reads slowly. Beyond this the reader
/// stops, the stream's window fills and the box waits.
const CLIENT_QUEUE: usize = 2;

/// What a client asks for when it opens a log stream.
///
/// Without `before` or `after` the page holds the newest lines. `before`
/// pages back from a sequence number and cannot follow; `after` resumes after
/// one and may. The box refuses `before` together with `after` or `follow`
/// with [`LogError::INVALID_REQUEST`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRequest {
    /// The exact unit: a service or a task the box's registry shows.
    pub unit: UnitKey,
    /// The last N lines for the first page, at most [`MAX_TAIL`]; the source
    /// picks a default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<usize>,
    /// Page lines older than this sequence number, for scrollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    /// Lines newer than this sequence number, for resuming after a reconnect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
    /// Byte budget of the first page, at most [`MAX_PAGE_BYTES`], which the
    /// box sets when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
    /// After the page, send new lines until the client leaves.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub follow: bool,
    /// Also send [`LogEntry::styled`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub styled: bool,
}

impl LogRequest {
    /// The source's default page of `unit`, without following.
    pub fn new(unit: UnitKey) -> Self {
        Self {
            unit,
            tail: None,
            before: None,
            after: None,
            max_bytes: None,
            follow: false,
            styled: false,
        }
    }

    /// Why the box refuses this request whatever its unit, if it does.
    pub(crate) fn invalid(&self) -> Option<LogError> {
        let reason = match (self.before, self.after, self.follow) {
            (Some(_), Some(_), _) => "`before` and `after` cannot be combined",
            (Some(_), None, true) => "`before` pages back and cannot follow",
            _ => return None,
        };
        Some(LogError::new(LogError::INVALID_REQUEST, reason))
    }

    /// The request with `tail` and `max_bytes` within the box's limits.
    fn clamped(mut self) -> Self {
        self.tail = self.tail.map(|tail| tail.min(MAX_TAIL));
        self.max_bytes = Some(
            self.max_bytes
                .map_or(MAX_PAGE_BYTES, |max| max.min(MAX_PAGE_BYTES)),
        );
        self
    }
}

/// One log line of a unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// The box's sequence number of the line, kept across rotation.
    pub seq: u64,
    /// When the line was written, in Unix milliseconds.
    pub timestamp_ms: u64,
    /// The line without terminal escapes.
    pub text: String,
    /// The detected level, such as `error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// `text` with its SGR color sequences, when asked for and the line had any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub styled: Option<String>,
}

impl LogEntry {
    /// The entry with each text field cut to [`MAX_ENTRY_BYTES`].
    fn capped(mut self) -> Self {
        cap(&mut self.text, false);
        if let Some(level) = &mut self.level {
            cap(level, false);
        }
        if let Some(styled) = &mut self.styled {
            cap(styled, true);
        }
        self
    }

    /// What the entry counts against page and batch budgets.
    fn weight(&self) -> usize {
        ENTRY_OVERHEAD
            + self.text.len()
            + self.level.as_ref().map_or(0, String::len)
            + self.styled.as_ref().map_or(0, String::len)
    }
}

/// Cuts `field` to at most [`MAX_ENTRY_BYTES`] on a character boundary and
/// marks the cut with [`CUT_MARK`]. A `styled` field also loses an escape
/// sequence the cut split, and gets a reset, as a whole line ends in one.
fn cap(field: &mut String, styled: bool) {
    if field.len() <= MAX_ENTRY_BYTES {
        return;
    }
    let reset = if styled { "\x1b[0m" } else { "" };
    let mut end = MAX_ENTRY_BYTES - CUT_MARK.len_utf8() - reset.len();
    while !field.is_char_boundary(end) {
        end -= 1;
    }
    if styled
        && let Some(escape) = field[..end].rfind('\x1b')
        && !field[escape..end].contains('m')
    {
        end = escape;
    }
    field.truncate(end);
    field.push(CUT_MARK);
    field.push_str(reset);
}

/// One item of a log stream, as the box's source yields it and the client
/// receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEvent {
    /// Stored lines, oldest first; the first item of every stream.
    Page {
        /// The lines.
        items: Vec<LogEntry>,
        /// Older lines exist than the page holds; ask with `before` set to
        /// the first item's `seq` for them.
        truncated: bool,
        /// The sequence number following continues after; ask with `after`
        /// set to it to resume.
        resume: Option<u64>,
    },
    /// New lines while following, oldest first.
    Lines(Vec<LogEntry>),
    /// The source dropped this many lines it could not deliver in time.
    Skipped {
        /// How many lines are missing.
        lines: u64,
    },
}

/// A log source failure, or the box's refusal, forwarded with its code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct LogError {
    /// Machine-readable reason, such as [`LogError::NOT_REGISTERED`].
    pub code: String,
    /// Human-readable description.
    pub message: String,
}

impl LogError {
    /// The unit is unknown, hidden, not a service or task, or went away or
    /// became hidden while streaming. One code for all, so a client cannot
    /// tell a hidden unit from one that does not exist.
    pub const NOT_REGISTERED: &str = "not_registered";
    /// The session already has [`MAX_LOG_STREAMS`] log streams open.
    pub const TOO_MANY_STREAMS: &str = "too_many_streams";
    /// The box cannot send logs. The client reports it as
    /// [`LogStreamError::Unsupported`].
    pub const UNSUPPORTED: &str = "unsupported";
    /// The request combines fields that do not go together ([`LogRequest`]).
    pub const INVALID_REQUEST: &str = "invalid_request";
    /// The box's log source did not start the stream in time.
    pub const TIMEOUT: &str = "timeout";
    /// A frame would exceed the frame limit; the stream ends.
    pub const TOO_LARGE: &str = "too_large";
    /// The box's log source is not reachable right now, or went away while
    /// streaming; opening the stream again later may work.
    pub const UNAVAILABLE: &str = "unavailable";

    /// Builds an error from a code and a message.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    /// The box's answer for a unit the client may not read.
    pub(crate) fn not_registered() -> Self {
        Self::new(Self::NOT_REGISTERED, "unit is not registered on this box")
    }
}

/// Events of one log stream; ending it ends the stream normally.
pub type LogFeed = BoxStream<'static, Result<LogEvent, LogError>>;

/// Box-side supplier of unit logs, implemented by the box daemon.
#[async_trait]
pub trait LogSource: Send + Sync {
    /// Starts a feed for `request`. Its unit already passed authorization and
    /// its `tail` and `max_bytes` are within the box's limits. The feed starts
    /// with one [`LogEvent::Page`]; with `follow` it goes on with lines and
    /// may stay idle for as long as the unit writes nothing. The transport
    /// drops it when the client leaves or the unit stops being shared.
    ///
    /// Must return promptly, with the feed or an error: reading the page
    /// belongs in the feed. A call still running after the handshake limit
    /// ([`crate::Timing::handshake_timeout`]) is dropped and the client gets
    /// [`LogError::TIMEOUT`].
    async fn open(&self, request: LogRequest) -> Result<LogFeed, LogError>;
}

/// Whether the client may read the log of `unit`: a service or task the
/// box's registry lists and does not hide.
pub(crate) fn shared(registry: &Registry, unit: &UnitKey) -> bool {
    matches!(unit.kind, UnitKind::Service | UnitKind::Task)
        && registry.unit(unit).is_some_and(|info| !info.hidden)
}

/// Tells the client why its log stream ends before it started, then closes it.
pub(crate) async fn refuse(mut channel: Channel<BoxDuplex>, error: LogError) {
    let frame = LogFrame::Error {
        code: error.code,
        message: error.message,
    };
    let _ = tokio::time::timeout(FAREWELL_TIMEOUT, async {
        wire::send(&mut channel, &frame).await?;
        channel.close().await
    })
    .await;
}

/// Serves one authorized log stream until the feed ends, the client leaves
/// or `revoked` fires because the unit stopped being shared. The source gets
/// `open_timeout` to start the feed.
pub(crate) async fn serve_stream(
    channel: Channel<BoxDuplex>,
    request: LogRequest,
    source: std::sync::Arc<dyn LogSource>,
    revoked: CancellationToken,
    open_timeout: Duration,
) {
    let request = request.clamped();
    let budget = request.max_bytes.unwrap_or(MAX_PAGE_BYTES);
    let (mut sink, mut client) = channel.split();
    // The client sends nothing after its request, so its stream ending, by a
    // close or a reset, is how a client that left shows on an idle stream.
    let gone = async { while let Some(Ok(_)) = client.next().await {} };
    tokio::pin!(gone);
    let pump = async {
        let mut feed = tokio::time::timeout(open_timeout, source.open(request))
            .await
            .map_err(|_| {
                LogError::new(
                    LogError::TIMEOUT,
                    "the box's log source did not answer in time",
                )
            })??;
        let mut ahead = None;
        loop {
            let item = match ahead.take() {
                Some(item) => item,
                None => feed.next().await,
            };
            match item {
                Some(Ok(LogEvent::Page {
                    items,
                    truncated,
                    resume,
                })) => {
                    let items = items.into_iter().map(LogEntry::capped).collect();
                    let (items, cut) = clamp_page(items, budget);
                    let (encoding, payload) = encode(&items).await?;
                    let frame = LogFrame::Page {
                        truncated: truncated || cut,
                        resume,
                        encoding,
                    };
                    wire::send_with_payload(&mut sink, &frame, payload).await?;
                }
                Some(Ok(LogEvent::Lines(mut lines))) => {
                    // Batches the source already has ready go out together.
                    while weight(&lines) < LINES_BATCH_BYTES {
                        match feed.next().now_or_never() {
                            Some(Some(Ok(LogEvent::Lines(more)))) => lines.extend(more),
                            Some(other) => {
                                ahead = Some(other);
                                break;
                            }
                            None => break,
                        }
                    }
                    let lines = lines.into_iter().map(LogEntry::capped).collect();
                    for batch in split_lines(lines) {
                        let (encoding, payload) = encode(&batch).await?;
                        wire::send_with_payload(&mut sink, &LogFrame::Lines { encoding }, payload)
                            .await?;
                    }
                }
                Some(Ok(LogEvent::Skipped { lines })) => {
                    wire::send(&mut sink, &LogFrame::Skipped { lines }).await?;
                }
                Some(Err(error)) => return Err(Ended::Source(error)),
                None => {
                    wire::send(&mut sink, &LogFrame::End).await?;
                    return Ok(());
                }
            }
        }
    };
    let ended = tokio::select! {
        biased;
        () = revoked.cancelled() => Err(Ended::Source(LogError::not_registered())),
        () = &mut gone => return,
        ended = pump => ended,
    };
    let farewell = match ended {
        Ok(()) => None,
        Err(Ended::Source(error)) => Some(LogFrame::Error {
            code: error.code,
            message: error.message,
        }),
        Err(Ended::Wire(error)) => {
            tracing::debug!("log stream ended: {error}");
            return;
        }
    };
    let _ = tokio::time::timeout(FAREWELL_TIMEOUT, async {
        if let Some(frame) = farewell {
            wire::send(&mut sink, &frame).await?;
        }
        sink.close().await
    })
    .await;
}

/// Why a log stream stopped before its feed ended.
enum Ended {
    /// The source failed, or the box refused the unit; the client is told.
    Source(LogError),
    /// Writing to the client failed; it is gone.
    Wire(WireError),
}

impl From<LogError> for Ended {
    /// A failure the client is told about.
    fn from(error: LogError) -> Self {
        Self::Source(error)
    }
}

impl From<WireError> for Ended {
    /// A write that failed because the client is gone.
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

/// What `entries` count against a budget.
fn weight(entries: &[LogEntry]) -> usize {
    entries.iter().map(LogEntry::weight).sum()
}

/// The newest entries of a page that fit `budget` bytes and [`MAX_TAIL`]
/// lines, and whether older ones were left out. The newest line stays even
/// when it alone is over the budget, so scrollback can always move on.
fn clamp_page(mut items: Vec<LogEntry>, budget: usize) -> (Vec<LogEntry>, bool) {
    let mut used = 0;
    let mut keep = 0;
    for entry in items.iter().rev() {
        let weight = entry.weight();
        if keep == MAX_TAIL || (keep > 0 && used + weight > budget) {
            break;
        }
        used += weight;
        keep += 1;
    }
    let cut = items.len() - keep;
    items.drain(..cut);
    (items, cut > 0)
}

/// `lines` in order, in batches of at most [`LINES_BATCH_BYTES`]; a line over
/// that goes alone.
fn split_lines(lines: Vec<LogEntry>) -> Vec<Vec<LogEntry>> {
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut used = 0;
    for entry in lines {
        let weight = entry.weight();
        if !batch.is_empty() && used + weight > LINES_BATCH_BYTES {
            batches.push(std::mem::take(&mut batch));
            used = 0;
        }
        used += weight;
        batch.push(entry);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

/// `entries` as the JSON payload of a frame, as zstd when that is smaller.
/// Fails with [`LogError::TOO_LARGE`] when the payload would not fit a frame,
/// which capped entries within the budgets do not reach.
async fn encode(entries: &[LogEntry]) -> Result<(PayloadEncoding, Bytes), LogError> {
    let too_large = |detail: String| LogError::new(LogError::TOO_LARGE, detail);
    let json = serde_json::to_vec(entries)
        .map_err(|error| too_large(format!("log lines could not be encoded: {error}")))?;
    let json = Bytes::from(json);
    let compressed = if json.len() >= MIN_COMPRESSED {
        deflate(json.clone()).await
    } else {
        None
    };
    let (encoding, payload) = match compressed {
        Some(compressed) => (
            PayloadEncoding::Zstd {
                size: json.len() as u64,
            },
            compressed,
        ),
        None => (PayloadEncoding::Raw, json),
    };
    if payload.len() > MAX_PAYLOAD {
        return Err(too_large(format!(
            "{} bytes of log lines do not fit in a frame",
            payload.len()
        )));
    }
    Ok((encoding, payload))
}

/// The entries of a frame's payload, decompressed on the blocking pool when
/// they came compressed.
async fn decode(encoding: PayloadEncoding, payload: Bytes) -> Result<Vec<LogEntry>, String> {
    let parse = |json: &[u8]| {
        serde_json::from_slice(json).map_err(|error| format!("is not a list of lines: {error}"))
    };
    match encoding {
        PayloadEncoding::Raw => parse(&payload),
        PayloadEncoding::Zstd { size } => {
            tokio::task::spawn_blocking(move || parse(&inflate(&payload, size)?))
                .await
                .unwrap_or_else(|error| Err(format!("could not be decompressed: {error}")))
        }
    }
}

/// Failure of a log stream as seen by the client.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LogStreamError {
    /// The box cannot send logs: it does not list [`crate::UNIT_LOGS`], so
    /// nothing was opened, or it answered [`LogError::UNSUPPORTED`].
    #[error("the box runs a devlanes version that cannot send logs")]
    Unsupported,
    /// The session could not open the stream.
    #[error(transparent)]
    Session(#[from] SessionError),
    /// The box refused the unit or its log source failed; see
    /// [`LogError::code`].
    #[error("box log error: {0}")]
    Remote(#[from] LogError),
    /// The stream broke or carried invalid frames.
    #[error(transparent)]
    Wire(#[from] WireError),
    /// The stream ended without an end marker, usually because the session died.
    #[error("log stream interrupted")]
    Interrupted,
    /// A frame's lines did not decode.
    #[error("log frame {0}")]
    BadFrame(String),
}

impl LogStreamError {
    /// The box's code for a [`LogStreamError::Remote`] failure.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Remote(error) => Some(&error.code),
            _ => None,
        }
    }
}

/// Client side of a log stream: a [`Stream`] of events that ends after the
/// box's end marker or the first error. Dropping it closes the stream on the
/// box.
pub struct LogStream {
    events: mpsc::Receiver<Result<LogEvent, LogStreamError>>,
    _reader: AbortOnDrop,
}

impl std::fmt::Debug for LogStream {
    /// Names the type only; the queue and the reader task have no useful `Debug`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogStream").finish_non_exhaustive()
    }
}

impl LogStream {
    /// Reads a stream whose open frame was already sent.
    pub(crate) fn new(channel: Channel<BoxDuplex>) -> Self {
        let (events, receiver) = mpsc::channel(CLIENT_QUEUE);
        let reader = tokio::spawn(read_frames(channel, events));
        Self {
            events: receiver,
            _reader: AbortOnDrop(reader),
        }
    }
}

impl Stream for LogStream {
    type Item = Result<LogEvent, LogStreamError>;

    /// The next event the reader decoded; `None` once the stream ended.
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().events.poll_recv(cx)
    }
}

/// Decodes the box's frames into `events` until the end marker, the first
/// error or the receiver going away.
async fn read_frames(
    channel: Channel<BoxDuplex>,
    events: mpsc::Sender<Result<LogEvent, LogStreamError>>,
) {
    // The write half stays open while reading: closing it reads as leaving.
    let (_sink, mut stream) = channel.split();
    loop {
        let event = match wire::recv::<_, LogFrame>(&mut stream).await {
            Ok(Some((frame, payload))) => match frame {
                LogFrame::Page {
                    truncated,
                    resume,
                    encoding,
                } => decode(encoding, payload)
                    .await
                    .map(|items| LogEvent::Page {
                        items,
                        truncated,
                        resume,
                    })
                    .map_err(LogStreamError::BadFrame),
                LogFrame::Lines { encoding } => decode(encoding, payload)
                    .await
                    .map(LogEvent::Lines)
                    .map_err(LogStreamError::BadFrame),
                LogFrame::Skipped { lines } => Ok(LogEvent::Skipped { lines }),
                LogFrame::Error { code, .. } if code == LogError::UNSUPPORTED => {
                    Err(LogStreamError::Unsupported)
                }
                LogFrame::Error { code, message } => Err(LogError { code, message }.into()),
                LogFrame::End => return,
            },
            Ok(None) => Err(LogStreamError::Interrupted),
            Err(error) => Err(error.into()),
        };
        let failed = event.is_err();
        if events.send(event).await.is_err() || failed {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry of `len` text bytes.
    fn entry(seq: u64, len: usize) -> LogEntry {
        LogEntry {
            seq,
            timestamp_ms: 0,
            text: "x".repeat(len),
            level: None,
            styled: None,
        }
    }

    /// A page keeps its newest lines within the byte budget and the line
    /// limit, and always at least the newest line.
    #[test]
    fn pages_keep_the_newest_lines_that_fit() {
        let seqs = |items: &[LogEntry]| items.iter().map(|e| e.seq).collect::<Vec<_>>();
        let lines: Vec<LogEntry> = (0..10)
            .map(|seq| entry(seq, 1000 - ENTRY_OVERHEAD))
            .collect();
        let (kept, cut) = clamp_page(lines.clone(), 3500);
        assert_eq!((seqs(&kept), cut), (vec![7, 8, 9], true));
        let (kept, cut) = clamp_page(lines.clone(), 10_000);
        assert_eq!((kept.len(), cut), (10, false));
        let (kept, cut) = clamp_page(lines, 10);
        assert_eq!((seqs(&kept), cut), (vec![9], true));
        let many: Vec<LogEntry> = (0..MAX_TAIL as u64 + 5).map(|seq| entry(seq, 1)).collect();
        let (kept, cut) = clamp_page(many, usize::MAX);
        assert_eq!((kept.len(), kept[0].seq, cut), (MAX_TAIL, 5, true));
    }

    /// Fields over the cap are cut on a character boundary and end in the
    /// mark; a styled field drops the escape the cut split and ends in a
    /// reset. Fields within the cap stay as they are.
    #[test]
    fn long_fields_are_cut_and_marked() {
        let mut long = entry(1, 0);
        // `é` is two bytes, so the cut lands inside one unless it moves back.
        long.text = "é".repeat(MAX_ENTRY_BYTES);
        let colored = "\x1b[32mok\x1b[0m ".repeat(MAX_ENTRY_BYTES / 4);
        long.styled = Some(colored.clone());
        let capped = long.capped();
        assert!(capped.text.len() <= MAX_ENTRY_BYTES);
        assert!(capped.text.ends_with(CUT_MARK));
        assert!(
            capped
                .text
                .trim_end_matches(CUT_MARK)
                .chars()
                .all(|c| c == 'é')
        );
        let styled = capped.styled.unwrap_or_default();
        assert!(styled.len() <= MAX_ENTRY_BYTES);
        let body = styled
            .strip_suffix(&format!("{CUT_MARK}\x1b[0m"))
            .unwrap_or_else(|| panic!("no mark and reset: {:?}", &styled[styled.len() - 20..]));
        assert!(colored.starts_with(body), "the kept part changed");
        let escape = body.rfind('\x1b').unwrap_or(0);
        assert!(body[escape..].contains('m'), "a split escape was kept");
        let short = entry(2, 10);
        assert_eq!(short.clone().capped(), short);
    }

    /// Compressible lines go as zstd and decode back as they were.
    #[tokio::test]
    async fn compressed_lines_round_trip() -> Result<(), String> {
        let lines: Vec<LogEntry> = (0..500).map(|seq| entry(seq, 80)).collect();
        let (encoding, payload) = encode(&lines).await.map_err(|error| error.to_string())?;
        assert!(
            matches!(encoding, PayloadEncoding::Zstd { .. }),
            "{encoding:?}"
        );
        assert_eq!(decode(encoding, payload).await?, lines);
        Ok(())
    }

    /// Lines that would not fit a frame even compressed are refused with
    /// `too_large` instead of failing the write.
    #[tokio::test]
    async fn frames_over_the_limit_are_too_large() {
        // Text zstd cannot shrink much (xorshift over printable characters).
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        // 94 symbols carry about 6.5 bits each, so zstd keeps over 80%.
        let text: String = (0..crate::wire::MAX_FRAME_LEN * 3 / 2)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                char::from(b'!' + (state % 94) as u8)
            })
            .collect();
        let mut line = entry(1, 0);
        line.text = text;
        let result = encode(&[line]).await;
        assert!(
            matches!(&result, Err(error) if error.code == LogError::TOO_LARGE),
            "{:?}",
            result.map(|(encoding, _)| encoding)
        );
    }

    /// `before` pages back, so it goes with neither `after` nor `follow`.
    #[test]
    fn requests_that_mix_directions_are_invalid() {
        let base = LogRequest::new(UnitKey {
            lane: crate::LaneKey {
                project: "acme".into(),
                lane: "0".into(),
            },
            kind: UnitKind::Service,
            name: "web".into(),
        });
        let with = |before, after, follow| LogRequest {
            before,
            after,
            follow,
            ..base.clone()
        };
        for (request, valid) in [
            (with(Some(5), None, false), true),
            (with(None, Some(5), true), true),
            (with(None, None, true), true),
            (with(Some(5), Some(2), false), false),
            (with(Some(5), None, true), false),
        ] {
            let invalid = request.invalid();
            assert_eq!(invalid.is_none(), valid, "{request:?}");
            if let Some(error) = invalid {
                assert_eq!(error.code, LogError::INVALID_REQUEST);
            }
        }
    }
}
