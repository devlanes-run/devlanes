//! Client side of `remote.logs`: the log of one service or task of a
//! connected box.
//!
//! A read without `follow` opens a stream on the box for its first page and
//! closes it. Followers of a unit share one [`Feed`] per box and unit: one
//! stream from the box, a ring of its latest lines for followers that join
//! later, and a broadcast of what comes next. A feed outlives its last
//! follower by [`LINGER`], so a client that reopens the log right away finds
//! it still there, and continues after its last line when the box
//! reconnects. A box holds at most [`MAX_FEEDS`] of them.
//!
//! The box's text is not trusted: lines keep only SGR color sequences, and
//! their plain text no escapes or control characters at all.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

use devlanes_proto::{
    Event, LogLine, Page, RpcError, events,
    remote::{LOGS_STATE_EVENT, LogsParams, label_version},
};
use devlanes_transport::{
    LinkState, LogEntry, LogError, LogEvent, LogRequest, LogStreamError, MAX_TAIL, Registry,
    Session as BoxSession, UNIT_LOGS, UnitKey, UnitKind,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

use super::{HostConn, describe, feed, live, mirror, remote_failed};
use crate::{
    Session,
    engine::{Inner, required},
    model::lock,
};

/// Feeds one box holds at once: one fewer than the streams the box serves
/// one client, so a read without `follow` always finds one.
pub(super) const MAX_FEEDS: usize = devlanes_transport::MAX_LOG_STREAMS - 1;
/// Lines a feed keeps for followers that join later.
const RING_LINES: usize = 1000;
/// Bytes of lines a feed keeps; the newest line stays even when it alone is
/// larger.
const RING_BYTES: usize = 1024 * 1024;
/// How long a feed stays open after its last follower left.
const LINGER: Duration = Duration::from_secs(5);
/// How long a request waits for a box that is reconnecting.
const CONNECT_WAIT: Duration = Duration::from_secs(5);
/// Pause before a feed opens its stream again after it broke on a live
/// session, so a box that keeps failing it is not asked in a loop.
const RETRY: Duration = Duration::from_secs(1);
/// How often a feed or read asks a box again that has no stream left for it.
const FULL_TRIES: u32 = 10;
/// The pause between those tries.
const FULL_RETRY: Duration = Duration::from_millis(200);
/// Items a slow follower may fall behind before it reads the ring instead.
const BROADCAST: usize = 32;
/// Counted for each line on top of its text, as the transport counts entries.
const LINE_OVERHEAD: usize = 64;

/// The feeds of one box, by unit.
#[derive(Default)]
pub(super) struct Feeds(Mutex<HashMap<UnitKey, Arc<Feed>>>);

/// One stream of a unit's log from the box, shared by its followers.
struct Feed {
    key: UnitKey,
    shared: Mutex<Shared>,
    events: broadcast::Sender<Item>,
    /// Followers reading it now. Raised under the [`Feeds`] lock, so a feed
    /// that decided to close under that lock never gains one.
    watchers: watch::Sender<usize>,
    /// Closes a feed without followers to make room for another.
    evicted: CancellationToken,
}

/// What a feed's followers read under its lock.
#[derive(Default)]
struct Shared {
    ring: Ring,
    state: State,
    /// The box sent the first page, so the ring holds the unit's latest lines.
    primed: bool,
    /// Set once the feed ended: `Some(error)` when it failed.
    ended: Option<Option<RpcError>>,
}

/// What a feed broadcasts.
#[derive(Clone)]
enum Item {
    /// Lines of a page from the box: the first one, or after a reconnect the
    /// lines written meanwhile. `true` when the box's log started over, so
    /// followers forget which lines they saw.
    Page(Arc<[LogLine]>, bool),
    /// New lines.
    Lines(Arc<[LogLine]>),
    /// The stream's state changed, or the box skipped lines.
    State(State, Option<u64>),
    /// The feed ended, with an error when it failed.
    End(Option<RpcError>),
}

/// What a feed waits for, as [`LOGS_STATE_EVENT`] names it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Connecting,
    Loading,
    Live,
    WaitingForBox,
}

impl State {
    /// The name [`LOGS_STATE_EVENT`] carries.
    fn name(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Loading => "loading",
            Self::Live => "live",
            Self::WaitingForBox => "waiting_for_box",
        }
    }
}

/// The latest lines of a unit, at most [`RING_LINES`] and [`RING_BYTES`].
#[derive(Default)]
pub(super) struct Ring {
    lines: VecDeque<LogLine>,
    bytes: usize,
}

impl Ring {
    /// Adds `line` as the newest, dropping the oldest lines over the limits.
    pub(super) fn push(&mut self, line: LogLine) {
        self.bytes += weight(&line);
        self.lines.push_back(line);
        while self.lines.len() > RING_LINES || (self.bytes > RING_BYTES && self.lines.len() > 1) {
            if let Some(old) = self.lines.pop_front() {
                self.bytes -= weight(&old);
            }
        }
    }

    /// The sequence number of the newest line.
    fn last(&self) -> Option<u64> {
        self.lines.back().map(|line| line.seq)
    }

    /// The lines newer than `seq`, all of them for `None`.
    fn after(&self, seq: Option<u64>) -> Vec<LogLine> {
        self.lines
            .iter()
            .filter(|line| seq.is_none_or(|seq| line.seq > seq))
            .cloned()
            .collect()
    }
}

/// What `line` counts against [`RING_BYTES`] and a page's `max_bytes`.
fn weight(line: &LogLine) -> usize {
    LINE_OVERHEAD
        + line.text.len()
        + line.styled.as_ref().map_or(0, String::len)
        + line.level.as_ref().map_or(0, String::len)
}

/// `text` with its SGR color sequences (`ESC [ <digits ; :> m`) and tabs,
/// and without every other escape sequence, control character and
/// [`unsafe_char`]: a box must not be able to move the cursor, set the
/// title, write to the clipboard or reorder what is shown around its text.
pub(super) fn sgr_only(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => {
                    let mut params = String::new();
                    let mut last = None;
                    for next in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&next) {
                            last = Some(next);
                            break;
                        }
                        params.push(next);
                    }
                    if last == Some('m')
                        && params
                            .chars()
                            .all(|c| c.is_ascii_digit() || c == ';' || c == ':')
                    {
                        out.push_str("\x1b[");
                        out.push_str(&params);
                        out.push('m');
                    }
                }
                // String sequences (OSC, DCS, SOS, PM, APC) run to BEL or ST.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // Intermediate bytes, then the final one, as in `ESC ( B`.
                Some(next) if ('\x20'..='\x2f').contains(&next) => {
                    for next in chars.by_ref() {
                        if !('\x20'..='\x2f').contains(&next) {
                            break;
                        }
                    }
                }
                Some(_) | None => {}
            },
            '\t' => out.push(c),
            c if c.is_control() || unsafe_char(c) => {}
            c => out.push(c),
        }
    }
    out
}

/// `text` as plain text: [`sgr_only`] without the colors.
pub(super) fn plain(text: &str) -> String {
    devlanes_logs::strip_sgr(&sgr_only(text))
}

/// Characters that reorder the text around them when shown, break lines
/// outside the log's own lines, or hide in it without width.
fn unsafe_char(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

/// A box's log entry as a line of unit `unit`, cleaned of what only colors
/// may keep.
fn line_of(unit: &str, entry: LogEntry) -> LogLine {
    LogLine {
        unit: unit.to_owned(),
        seq: entry.seq,
        timestamp_ms: entry.timestamp_ms,
        text: plain(&entry.text),
        level: entry.level.as_deref().map(feed::clean),
        styled: entry.styled.as_deref().map(sgr_only),
    }
}

/// The filters this daemon applies to a box's lines: the box knows only
/// tails and cursors.
struct Filter {
    grep: Option<regex::Regex>,
    min_level: Option<u8>,
    since: Option<u64>,
    styled: bool,
}

impl Filter {
    /// The filters of `args`; `bad_request` for a pattern, level or time
    /// that does not parse.
    fn new(args: &LogsParams) -> Result<Self, RpcError> {
        let bad = |message: String| RpcError::new("bad_request", json!({"message": message}), 2);
        let grep = args
            .grep
            .as_deref()
            .map(regex::Regex::new)
            .transpose()
            .map_err(|error| bad(format!("grep: {error}")))?;
        let min_level = args
            .level
            .as_deref()
            .map(|level| {
                devlanes_logs::level_rank(level)
                    .ok_or_else(|| bad(format!("unknown level {level}")))
            })
            .transpose()?;
        // A box lane's start is not known here, so `start` sets no bound.
        let since = args
            .since
            .as_deref()
            .filter(|since| *since != "start")
            .map(|since| devlanes_logs::resolve_since(since, super::now_ms()))
            .transpose()
            .map_err(|error| bad(format!("since: {error}")))?;
        Ok(Self {
            grep,
            min_level,
            since,
            styled: args.styled,
        })
    }

    /// Whether any filter drops lines.
    fn active(&self) -> bool {
        self.grep.is_some() || self.min_level.is_some() || self.since.is_some()
    }

    /// `lines` that pass, oldest first, the last `tail` of them when set,
    /// with `styled` only when asked for.
    fn apply<'a>(
        &self,
        lines: impl IntoIterator<Item = &'a LogLine>,
        tail: Option<usize>,
    ) -> Vec<LogLine> {
        let mut kept: Vec<LogLine> = lines
            .into_iter()
            .filter(|line| self.keeps(line))
            .map(|line| LogLine {
                styled: line.styled.clone().filter(|_| self.styled),
                ..line.clone()
            })
            .collect();
        if let Some(tail) = tail
            && kept.len() > tail
        {
            kept.drain(..kept.len() - tail);
        }
        kept
    }

    /// Whether `line` passes every filter.
    fn keeps(&self, line: &LogLine) -> bool {
        self.since.is_none_or(|since| line.timestamp_ms >= since)
            && self.min_level.is_none_or(|minimum| {
                line.level
                    .as_deref()
                    .and_then(devlanes_logs::level_rank)
                    .is_some_and(|level| level >= minimum)
            })
            && self
                .grep
                .as_ref()
                .is_none_or(|grep| grep.is_match(&line.text))
    }
}

/// `box_unknown`: no box of that name is known here.
fn box_unknown(host: &str) -> RpcError {
    RpcError::new(
        "box_unknown",
        json!({
            "host": host,
            "message": format!("this machine knows no box called {host}. Run devlanes remote ls to see the boxes"),
        }),
        4,
    )
}

/// `box_not_connected`: the box's link is in `state` and has no session.
fn box_not_connected(host: &str, state: &str) -> RpcError {
    RpcError::new(
        "box_not_connected",
        json!({
            "host": host,
            "state": state,
            "message": format!("box {host} is not connected. Run devlanes remote connect {host}"),
        }),
        4,
    )
}

/// `box_logs_unsupported`: the box's devlanes cannot send logs.
fn box_logs_unsupported(conn: &HostConn) -> RpcError {
    let host = &conn.name;
    let (_, label) = conn.handshake();
    let version = label_version(&label).map(str::to_owned);
    let runs = match &version {
        Some(version) => format!("devlanes {version}"),
        None => "a devlanes version".to_owned(),
    };
    RpcError::new(
        "box_logs_unsupported",
        json!({
            "host": host,
            "version": version,
            "label": (!label.is_empty()).then_some(&label),
            "message": format!("{host} runs {runs}, which cannot send logs here. Update devlanes on {host}."),
        }),
        4,
    )
}

/// `box_unit_unknown`: the box shares no service or task `unit` in `lane`.
fn box_unit_unknown(host: &str, lane: &str, unit: &str) -> RpcError {
    RpcError::new(
        "box_unit_unknown",
        json!({
            "host": host,
            "lane": lane,
            "unit": unit,
            "message": format!(
                "box {host} has no service or task {unit} in lane {lane}. Run devlanes remote ls to see its units"
            ),
        }),
        3,
    )
}

/// `box_log_streams_full`: this machine reads as many logs from the box as
/// it may.
fn box_log_streams_full(host: &str) -> RpcError {
    RpcError::new(
        "box_log_streams_full",
        json!({
            "host": host,
            "limit": MAX_FEEDS,
            "message": format!(
                "this machine already follows {MAX_FEEDS} logs of box {host}. Close one and retry"
            ),
        }),
        4,
    )
}

/// How a log stream failed.
enum Failure {
    /// The answer stands: the unit, the box or its limits refuse.
    Fatal(RpcError),
    /// The stream or session broke; a reconnect may bring it back.
    Broken(String),
}

/// What a stream error of unit `key` means.
fn failure(conn: &HostConn, key: &UnitKey, error: LogStreamError) -> Failure {
    // Also how the transport reports a box's own `unsupported` answer.
    if matches!(error, LogStreamError::Unsupported) {
        return Failure::Fatal(box_logs_unsupported(conn));
    }
    // Every text here may quote what the box sent.
    let reason = feed::clean(&error.to_string());
    match error.code() {
        Some(LogError::NOT_REGISTERED) => Failure::Fatal(box_unit_unknown(
            &conn.name,
            &mirror::lane_ref(&key.lane),
            &key.name,
        )),
        Some(LogError::TOO_MANY_STREAMS) => Failure::Fatal(box_log_streams_full(&conn.name)),
        // The box's log source was slow, lost its daemon or failed a read;
        // asking again may work.
        Some(LogError::TIMEOUT | UNAVAILABLE | LOG_READ_FAILED) | None => Failure::Broken(reason),
        Some(_) => Failure::Fatal(remote_failed(&conn.name, reason)),
    }
}

/// A box's answer when its log source lost the box daemon mid-stream.
const UNAVAILABLE: &str = "unavailable";
/// A box's answer when its log source failed to read the log.
const LOG_READ_FAILED: &str = "log_read_failed";

/// The service or task `unit` of box lane `lane` (`project@index`) in the
/// box's registry as this machine has it, which never lists hidden units.
fn unit_key(registry: &Registry, lane: &str, unit: &str) -> Option<UnitKey> {
    registry
        .units()
        .find(|info| {
            !info.hidden
                && matches!(info.key.kind, UnitKind::Service | UnitKind::Task)
                && info.key.name == unit
                && mirror::lane_ref(&info.key.lane) == lane
        })
        .map(|info| info.key.clone())
}

/// The sequence number a `before:<unit>#<seq>` cursor of `unit` pages back
/// from.
fn cursor(cursor: &str, unit: &str) -> Result<u64, RpcError> {
    cursor
        .strip_prefix("before:")
        .and_then(|rest| rest.rsplit_once('#'))
        .filter(|(named, _)| *named == unit)
        .and_then(|(_, seq)| seq.parse::<u64>().ok())
        .ok_or_else(|| {
            RpcError::new(
                "bad_request",
                json!({"message": format!(
                    "the cursor of a box log must be before:{unit}#<seq>, as a page's next_cursor"
                )}),
                2,
            )
        })
}

impl Inner {
    /// `remote.logs`: a page of one box unit's log, or with `follow` its
    /// page and new lines as `log` events until the client leaves.
    pub(crate) async fn remote_logs_method(
        self: &Arc<Self>,
        value: Value,
        session: &Session,
    ) -> Result<Value, RpcError> {
        let args: LogsParams = required(value)?;
        if args.follow && args.cursor.is_some() {
            return Err(RpcError::new(
                "bad_request",
                json!({"message": "cursor cannot be combined with follow"}),
                2,
            ));
        }
        let filter = Filter::new(&args)?;
        let conn = lock(&self.remote.hosts)
            .get(&args.host)
            .cloned()
            .ok_or_else(|| box_unknown(&args.host))?;
        let Some(box_session) = conn.session_within(CONNECT_WAIT).await else {
            let state = describe(&conn.state.borrow());
            return Err(box_not_connected(
                &conn.name,
                state["state"].as_str().unwrap_or_default(),
            ));
        };
        // Before the unit: an older box should hear that it needs an update.
        if !box_session.has_feature(UNIT_LOGS) {
            return Err(box_logs_unsupported(&conn));
        }
        let key = unit_key(&conn.registry.current(), &args.lane, &args.unit)
            .ok_or_else(|| box_unit_unknown(&conn.name, &args.lane, &args.unit))?;
        if args.follow {
            follow(&conn, key, &args, &filter, session).await
        } else {
            read(&conn, &box_session, key, &args, &filter).await
        }
    }
}

/// One page of `key`'s log, from a stream opened for it alone.
async fn read(
    conn: &HostConn,
    box_session: &BoxSession,
    key: UnitKey,
    args: &LogsParams,
    filter: &Filter,
) -> Result<Value, RpcError> {
    let unit = key.name.clone();
    let mut request = LogRequest::new(key.clone());
    request.styled = args.styled;
    // Filters pick from as many lines as the box sends, and the tail applies
    // to what they kept.
    if filter.active() {
        request.tail = Some(MAX_TAIL);
    } else {
        request.tail = args.tail;
        request.max_bytes = args.max_bytes;
    }
    if let Some(cursor_text) = &args.cursor {
        request.before = Some(cursor(cursor_text, &unit)?);
    }
    let fail = |error| match failure(conn, &key, error) {
        Failure::Fatal(error) => error,
        Failure::Broken(message) => remote_failed(&conn.name, message),
    };
    let mut tries = 0;
    let (items, truncated) = loop {
        let answer = match box_session.open_logs(request.clone()).await {
            Ok(mut stream) => match stream.next().await {
                Some(Ok(LogEvent::Page {
                    items, truncated, ..
                })) => break (items, truncated),
                Some(Ok(_)) => {
                    return Err(remote_failed(
                        &conn.name,
                        "the box sent lines before the page",
                    ));
                }
                Some(Err(error)) => error,
                None => LogStreamError::Interrupted,
            },
            Err(error) => error,
        };
        // The box's streams are taken, by feeds and other reads: a feed
        // nobody follows any more makes room, and a closed one frees its
        // slot once the box saw it close.
        if answer.code() == Some(LogError::TOO_MANY_STREAMS) && tries < FULL_TRIES {
            tries += 1;
            conn.logs.evict_idle();
            tokio::time::sleep(FULL_RETRY).await;
            continue;
        }
        return Err(fail(answer));
    };
    let lines: Vec<LogLine> = items
        .into_iter()
        .map(|entry| line_of(&unit, entry))
        .collect();
    serde_json::to_value(page_of(&unit, &lines, truncated, filter, args))
        .map_err(|error| crate::registry::internal("encode", error))
}

/// The page of `unit` made of `lines` the box sent, oldest first, and
/// whether the box left older ones out: the filtered lines, cut to `tail`
/// and then to the newest that fit `max_bytes` (the newest stays even when
/// it alone is over), and a cursor to older matches when more may exist.
fn page_of(
    unit: &str,
    lines: &[LogLine],
    box_truncated: bool,
    filter: &Filter,
    args: &LogsParams,
) -> Page<LogLine> {
    let passed = filter.apply(lines, None).len();
    let mut kept = filter.apply(lines, args.tail);
    if let Some(budget) = args.max_bytes {
        let (mut used, mut fit) = (0, 0);
        for line in kept.iter().rev() {
            if fit > 0 && used + weight(line) > budget {
                break;
            }
            used += weight(line);
            fit += 1;
        }
        kept.drain(..kept.len() - fit);
    }
    // Lines older than `since` match nothing, so once the box sent one, the
    // older lines it left out cannot either.
    let past_since = filter
        .since
        .is_some_and(|since| lines.first().is_some_and(|line| line.timestamp_ms < since));
    let truncated = (box_truncated && !past_since) || kept.len() < passed;
    let next_cursor = truncated
        .then(|| kept.first().or(lines.first()).map(|line| line.seq))
        .flatten()
        .map(|seq| format!("before:{unit}#{seq}"));
    Page {
        items: kept,
        truncated,
        next_cursor,
    }
}

/// Follows `key`'s log for the client of `session` until it leaves or the
/// feed ends, sending the page and new lines as `log` events.
async fn follow(
    conn: &Arc<HostConn>,
    key: UnitKey,
    args: &LogsParams,
    filter: &Filter,
    session: &Session,
) -> Result<Value, RpcError> {
    let mut watch = join(conn, key.clone())?;
    let mut out = Follower {
        session,
        host: &conn.name,
        lane: mirror::lane_ref(&key.lane),
        unit: &key.name,
        filter,
        tail: args.tail,
        primed: false,
        last: None,
    };
    let disconnected = session.disconnected();
    let ended = tokio::select! {
        () = disconnected.cancelled() => None,
        ended = out.run(&mut watch) => ended.ok().flatten(),
    };
    match ended {
        Some(error) => Err(error),
        None => Ok(json!({"items": [], "truncated": false, "next_cursor": null})),
    }
}

/// One follower's place in a feed; leaving drops it from the feed's count.
struct Watch {
    feed: Arc<Feed>,
    events: broadcast::Receiver<Item>,
}

impl Drop for Watch {
    /// Counts the follower out, which starts the feed's linger when it was
    /// the last one.
    fn drop(&mut self) {
        self.feed.watchers.send_modify(|count| *count -= 1);
    }
}

/// Joins the feed of `key` on `conn`, opening it when there is none. A box
/// with [`MAX_FEEDS`] feeds first closes one without followers.
fn join(conn: &Arc<HostConn>, key: UnitKey) -> Result<Watch, RpcError> {
    let feed = {
        let mut feeds = lock(&conn.logs.0);
        let feed = match feeds.get(&key) {
            Some(feed) => feed.clone(),
            None => {
                if feeds.len() >= MAX_FEEDS && !evict_idle(&mut feeds) {
                    return Err(box_log_streams_full(&conn.name));
                }
                let feed = Arc::new(Feed {
                    key: key.clone(),
                    shared: Mutex::new(Shared::default()),
                    events: broadcast::channel(BROADCAST).0,
                    watchers: watch::Sender::new(0),
                    evicted: CancellationToken::new(),
                });
                feeds.insert(key, feed.clone());
                tokio::spawn(run_feed(conn.clone(), feed.clone()));
                feed
            }
        };
        feed.watchers.send_modify(|count| *count += 1);
        feed
    };
    let events = feed.events.subscribe();
    Ok(Watch { feed, events })
}

impl Feeds {
    /// Closes one feed nobody follows, if there is one.
    fn evict_idle(&self) {
        evict_idle(&mut lock(&self.0));
    }
}

/// Closes one of `feeds` that nobody follows; false when every one has a
/// follower.
fn evict_idle(feeds: &mut HashMap<UnitKey, Arc<Feed>>) -> bool {
    let Some(idle) = feeds
        .iter()
        .find(|(_, feed)| *feed.watchers.borrow() == 0)
        .map(|(key, _)| key.clone())
    else {
        return false;
    };
    if let Some(idle) = feeds.remove(&idle) {
        idle.evicted.cancel();
    }
    true
}

/// Sends a feed's lines and states to one follower.
struct Follower<'a> {
    session: &'a Session,
    host: &'a str,
    lane: String,
    unit: &'a str,
    filter: &'a Filter,
    tail: Option<usize>,
    /// The follower got its first page.
    primed: bool,
    /// The newest line it was shown or filtered out.
    last: Option<u64>,
}

/// The client left.
struct Gone;

impl Follower<'_> {
    /// Reads `watch` until the feed ends: `Ok(Some(error))` when it failed.
    async fn run(&mut self, watch: &mut Watch) -> Result<Option<RpcError>, Gone> {
        // Subscribed in `join`, before this look, so nothing falls between.
        let (state, page, ended) = {
            let shared = lock(&watch.feed.shared);
            (
                shared.state,
                shared.primed.then(|| shared.ring.after(None)),
                shared.ended.clone(),
            )
        };
        self.state(state, None).await?;
        if let Some(page) = page {
            self.page(&page).await?;
        }
        if let Some(ended) = ended {
            return Ok(ended);
        }
        loop {
            match watch.events.recv().await {
                Ok(Item::Page(lines, _)) if !self.primed => self.page(&lines).await?,
                Ok(Item::Page(lines, restarted)) => {
                    if restarted {
                        self.last = None;
                    }
                    self.lines(&lines).await?;
                }
                Ok(Item::Lines(lines)) => self.lines(&lines).await?,
                Ok(Item::State(state, skipped)) => self.state(state, skipped).await?,
                Ok(Item::End(ended)) => return Ok(ended),
                Err(broadcast::error::RecvError::Lagged(_)) => self.catch_up(watch).await?,
                Err(broadcast::error::RecvError::Closed) => return Ok(None),
            }
        }
    }

    /// After falling behind the broadcast, continues from the ring, telling
    /// the client how many lines it missed when the ring no longer has them.
    async fn catch_up(&mut self, watch: &mut Watch) -> Result<(), Gone> {
        let (lines, primed, oldest) = {
            let shared = lock(&watch.feed.shared);
            watch.events = watch.feed.events.subscribe();
            let oldest = shared.ring.lines.front().map(|line| line.seq);
            (shared.ring.after(self.last), shared.primed, oldest)
        };
        if !self.primed {
            if primed {
                self.page(&lines).await?;
            }
            return Ok(());
        }
        let missed = match (self.last, oldest) {
            (Some(last), Some(oldest)) => oldest.saturating_sub(last + 1),
            _ => 0,
        };
        if missed > 0 {
            self.state(State::Live, Some(missed)).await?;
        }
        self.lines(&lines).await
    }

    /// The first page: the last `tail` lines that pass the filters.
    async fn page(&mut self, lines: &[LogLine]) -> Result<(), Gone> {
        self.primed = true;
        self.last = lines.last().map(|line| line.seq).max(self.last);
        let shown = self.filter.apply(lines, self.tail);
        self.send_lines(shown).await
    }

    /// New lines that pass the filters and were not shown yet.
    async fn lines(&mut self, lines: &[LogLine]) -> Result<(), Gone> {
        let last = self.last;
        let fresh = lines
            .iter()
            .filter(|line| last.is_none_or(|last| line.seq > last));
        let shown = self.filter.apply(fresh, None);
        self.last = lines.last().map(|line| line.seq).max(self.last);
        self.send_lines(shown).await
    }

    /// `lines` as `log` events.
    async fn send_lines(&self, lines: Vec<LogLine>) -> Result<(), Gone> {
        for line in lines {
            self.send(
                events::LOG,
                json!({"unit": self.unit, "line": line, "host": self.host, "lane": self.lane}),
            )
            .await?;
        }
        Ok(())
    }

    /// A [`LOGS_STATE_EVENT`].
    async fn state(&self, state: State, skipped: Option<u64>) -> Result<(), Gone> {
        let mut data = json!({
            "host": self.host,
            "lane": self.lane,
            "unit": self.unit,
            "state": state.name(),
        });
        if let Some(skipped) = skipped {
            data["skipped"] = json!(skipped);
        }
        self.send(LOGS_STATE_EVENT, data).await
    }

    /// One event to the client.
    async fn send(&self, name: &str, data: Value) -> Result<(), Gone> {
        let event = Event {
            seq: 0,
            event: name.into(),
            data,
        };
        self.session.event(event).await.map_err(|_| Gone)
    }
}

impl Feed {
    /// Announces `state` when it changed.
    fn set_state(&self, state: State) {
        let mut shared = lock(&self.shared);
        if shared.state != state {
            shared.state = state;
            let _ = self.events.send(Item::State(state, None));
        }
    }

    /// Keeps and broadcasts the lines of a page, with the page's `resume`, or
    /// of new lines (`None`), that are newer than the ring's. A page makes
    /// the feed live, announced before its lines. A page that resumes below
    /// the ring's newest line means the box's log started over, so the ring
    /// starts over with it.
    fn publish(&self, lines: Vec<LogLine>, page: Option<Option<u64>>) {
        let mut shared = lock(&self.shared);
        let restarted = page
            .flatten()
            .zip(shared.ring.last())
            .is_some_and(|(resume, newest)| resume < newest);
        if restarted {
            shared.ring = Ring::default();
        }
        let newest = shared.ring.last();
        let lines: Arc<[LogLine]> = lines
            .into_iter()
            .filter(|line| newest.is_none_or(|newest| line.seq > newest))
            .collect();
        for line in lines.iter() {
            shared.ring.push(line.clone());
        }
        if page.is_some() {
            shared.primed = true;
            if shared.state != State::Live {
                shared.state = State::Live;
                let _ = self.events.send(Item::State(State::Live, None));
            }
            let _ = self.events.send(Item::Page(lines, restarted));
        } else if !lines.is_empty() {
            let _ = self.events.send(Item::Lines(lines));
        }
    }
}

/// Runs `feed` until the box ends the log or refuses it, the box goes away
/// for good, or no follower came back within [`LINGER`]; then forgets it
/// and tells its followers why.
async fn run_feed(conn: Arc<HostConn>, feed: Arc<Feed>) {
    let ended = tokio::select! {
        () = conn.cancel.cancelled() => Some(box_not_connected(&conn.name, "stopped")),
        () = feed.evicted.cancelled() => None,
        () = linger(&conn, &feed) => None,
        ended = stream(&conn, &feed) => ended,
    };
    {
        let mut feeds = lock(&conn.logs.0);
        if feeds
            .get(&feed.key)
            .is_some_and(|current| Arc::ptr_eq(current, &feed))
        {
            feeds.remove(&feed.key);
        }
    }
    let mut shared = lock(&feed.shared);
    shared.ended = Some(ended.clone());
    let _ = feed.events.send(Item::End(ended));
}

/// Resolves once `feed` had no follower for [`LINGER`], after taking it out
/// of the box's feeds, so no follower joins it afterwards.
async fn linger(conn: &HostConn, feed: &Feed) {
    let mut watchers = feed.watchers.subscribe();
    loop {
        if watchers.wait_for(|count| *count == 0).await.is_err() {
            return;
        }
        let back = tokio::time::timeout(LINGER, watchers.wait_for(|count| *count > 0)).await;
        if back.is_ok() {
            continue;
        }
        let mut feeds = lock(&conn.logs.0);
        if *feed.watchers.borrow() == 0 {
            if feeds
                .get(&feed.key)
                .is_some_and(|current| std::ptr::eq(current.as_ref(), feed))
            {
                feeds.remove(&feed.key);
            }
            return;
        }
    }
}

/// Streams `feed`'s unit from the box, opening the stream again after the
/// last line it got whenever the box reconnects. `None` when the box ended
/// the log, else why it stopped.
async fn stream(conn: &HostConn, feed: &Feed) -> Option<RpcError> {
    let mut last: Option<u64> = None;
    let mut full_tries = 0;
    loop {
        let session = match session(conn, feed).await {
            Ok(session) => session,
            Err(error) => return Some(error),
        };
        feed.set_state(State::Connecting);
        if !session.has_feature(UNIT_LOGS) {
            return Some(box_logs_unsupported(conn));
        }
        let mut request = LogRequest::new(feed.key.clone());
        request.follow = true;
        request.styled = true;
        match last {
            Some(seq) => request.after = Some(seq),
            None => request.tail = Some(MAX_TAIL),
        }
        let broken = match session.open_logs(request).await {
            Ok(mut logs) => {
                feed.set_state(State::Loading);
                loop {
                    match logs.next().await {
                        // A full page after a reconnect leaves newer lines
                        // unread; the box's follow continues after `resume`
                        // and sends them as lines.
                        Some(Ok(LogEvent::Page { items, resume, .. })) => {
                            full_tries = 0;
                            let lines = lines_of(&feed.key, items);
                            last = resume.or(lines.last().map(|line| line.seq)).or(last);
                            feed.publish(lines, Some(resume));
                        }
                        Some(Ok(LogEvent::Lines(items))) => {
                            let lines = lines_of(&feed.key, items);
                            last = last.max(lines.last().map(|line| line.seq));
                            feed.publish(lines, None);
                        }
                        Some(Ok(LogEvent::Skipped { lines })) => {
                            let _ = feed.events.send(Item::State(State::Live, Some(lines)));
                        }
                        Some(Err(error)) => break error,
                        None => return None,
                    }
                }
            }
            Err(error) => error,
        };
        // A feed closed to make room frees its slot on the box only once the
        // box saw it close, so a full box gets a few tries first.
        if broken.code() == Some(LogError::TOO_MANY_STREAMS) && full_tries < FULL_TRIES {
            full_tries += 1;
            tokio::time::sleep(FULL_RETRY).await;
            continue;
        }
        match failure(conn, &feed.key, broken) {
            Failure::Fatal(error) => return Some(error),
            Failure::Broken(reason) => {
                tracing::debug!(host = %conn.name, unit = %feed.key.name, "box log stream broke: {reason}");
                if session.end().is_none() {
                    tokio::time::sleep(RETRY).await;
                }
            }
        }
    }
}

/// `items` as cleaned lines of `key`.
fn lines_of(key: &UnitKey, items: Vec<LogEntry>) -> Vec<LogLine> {
    items
        .into_iter()
        .map(|entry| line_of(&key.name, entry))
        .collect()
}

/// The box's live session, waiting while it reconnects or waits for a
/// sign-in or pairing; `box_not_connected` once its link ended for good.
async fn session(conn: &HostConn, feed: &Feed) -> Result<BoxSession, RpcError> {
    let mut state = conn.state.clone();
    loop {
        {
            let current = state.borrow_and_update();
            if let Some(session) = live(&current) {
                return Ok(session);
            }
            if matches!(*current, LinkState::Failed { .. } | LinkState::Stopped) {
                let state = describe(&current);
                return Err(box_not_connected(
                    &conn.name,
                    state["state"].as_str().unwrap_or_default(),
                ));
            }
        }
        feed.set_state(State::WaitingForBox);
        if state.changed().await.is_err() {
            return Err(box_not_connected(&conn.name, "stopped"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line `seq` with `len` bytes of text.
    fn line(seq: u64, len: usize) -> LogLine {
        LogLine {
            unit: "web".into(),
            seq,
            timestamp_ms: seq,
            text: "x".repeat(len),
            level: None,
            styled: None,
        }
    }

    /// The ring keeps the newest lines within its line and byte limits, and
    /// the newest line even when it alone is over the byte limit.
    #[test]
    fn the_ring_keeps_the_newest_lines_that_fit() {
        let seqs = |ring: &Ring| ring.lines.iter().map(|l| l.seq).collect::<Vec<_>>();
        let mut ring = Ring::default();
        for seq in 0..RING_LINES as u64 + 10 {
            ring.push(line(seq, 1));
        }
        assert_eq!(ring.lines.len(), RING_LINES);
        assert_eq!(ring.lines.front().map(|l| l.seq), Some(10));

        let mut ring = Ring::default();
        let size = RING_BYTES / 4 - LINE_OVERHEAD;
        for seq in 0..6 {
            ring.push(line(seq, size));
        }
        assert_eq!(seqs(&ring), [2, 3, 4, 5]);
        assert_eq!(ring.bytes, RING_BYTES);
        ring.push(line(6, RING_BYTES * 2));
        assert_eq!(seqs(&ring), [6]);
        assert_eq!(ring.after(Some(5)).len(), 1);
        assert!(ring.after(Some(6)).is_empty());
    }

    /// A filtered page over `max_bytes` keeps the newest matches that fit,
    /// and its cursor reads the older ones; a page that reaches past
    /// `since` has nothing older to offer, even when the box had more.
    #[test]
    fn a_filtered_page_keeps_the_newest_matches_and_stops_at_since() {
        let args = |extra: Value| {
            let mut value = json!({"host": "box", "lane": "acme@4", "unit": "web"});
            value
                .as_object_mut()
                .expect("object")
                .extend(extra.as_object().cloned().unwrap_or_default());
            serde_json::from_value::<LogsParams>(value).expect("params")
        };
        let page = |lines: &[LogLine], box_truncated, args: LogsParams| {
            let filter = Filter::new(&args).expect("filter");
            page_of("web", lines, box_truncated, &filter, &args)
        };
        let seqs = |page: &Page<LogLine>| page.items.iter().map(|l| l.seq).collect::<Vec<_>>();
        // Every other line matches; three of them fit the budget.
        let lines: Vec<LogLine> = (10..30)
            .map(|seq| LogLine {
                text: format!(
                    "{} {}",
                    if seq % 2 == 0 { "GET" } else { "tick" },
                    "x".repeat(100)
                ),
                ..line(seq, 0)
            })
            .collect();
        let budget = 3 * weight(&lines[0]) + 10;
        let cut = page(
            &lines,
            false,
            args(json!({"grep": "GET", "max_bytes": budget})),
        );
        assert_eq!(seqs(&cut), [24, 26, 28]);
        assert!(cut.truncated);
        assert_eq!(cut.next_cursor.as_deref(), Some("before:web#24"));

        // The box left older lines out, but the page already starts before `since`.
        let since = page(&lines, true, args(json!({"since": "15"})));
        assert_eq!(seqs(&since).first(), Some(&15));
        assert!(!since.truncated);
        assert_eq!(since.next_cursor, None);
        // Without reaching `since`, older matches may still be on the box.
        let before = page(&lines, true, args(json!({"since": "5"})));
        assert!(before.truncated);
        assert_eq!(before.next_cursor.as_deref(), Some("before:web#10"));
    }

    /// Colors survive; every other escape, control, bidirectional and
    /// invisible character a box could send to a terminal is dropped, and the plain
    /// text keeps nothing but text and tabs.
    #[test]
    fn box_text_keeps_only_colors() {
        let cases = [
            (
                "\x1b[1;31mred\x1b[0m\tok",
                "\x1b[1;31mred\x1b[0m\tok",
                "red\tok",
            ),
            (
                "\x1b[38:2:1:2:3mrgb\x1b[m",
                "\x1b[38:2:1:2:3mrgb\x1b[m",
                "rgb",
            ),
            // Cursor moves, clears and private modes.
            ("a\x1b[2J\x1b[Hb\x1b[?1049hc", "abc", "abc"),
            // A title, a clipboard write and a hyperlink, ended by BEL or ST.
            (
                "\x1b]0;owned\x07x\x1b]52;c;aGk=\x1b\\y\x1b]8;;https://example.invalid\x07z",
                "xyz",
                "xyz",
            ),
            // Charset designations, keypad mode, DCS and lone controls.
            (
                "\x1b(0q\x1b=\x1bPpayload\x1b\\\r\x08\x07\u{9b}31m",
                "q31m",
                "q31m",
            ),
            // Bidirectional overrides reorder what is shown around them.
            ("safe\u{202e}txt.exe\u{2066}", "safetxt.exe", "safetxt.exe"),
            // Line separators and characters without width.
            ("a\u{2028}b\u{2029}c\u{200b}d\u{feff}e", "abcde", "abcde"),
            // An unterminated sequence at the end.
            ("tail\x1b[31", "tail", "tail"),
        ];
        for (input, styled, text) in cases {
            assert_eq!(sgr_only(input), styled, "{input:?}");
            assert_eq!(plain(input), text, "{input:?}");
        }
    }
}
