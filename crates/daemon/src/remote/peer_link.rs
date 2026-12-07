//! Client side of peer-to-peer connections. [`PeerTransport`] dials a box
//! paired peer to peer. [`PeerAttempts`] bounds how long its link keeps
//! trying.
//!
//! Both wrap [`Transport`] for [`devlanes_transport::Link`], whose reconnect
//! rules are the same for every box. A box paired peer to peer stops being
//! retried after a day away, or after its window for a throwaway box. It
//! also stops at once when the box no longer accepts this machine's key.
//! The store keeps that refusal with the pairing, so a later link for it,
//! as after a restart, fails the same way without dialing until a new
//! pairing replaces it.

use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use devlanes_proto::{
    RpcError,
    remote::{P2P_CODE_PREFIX, PAIRING_CODE_TTL_MS},
};
use devlanes_state::P2pBox;
use devlanes_transport::{
    Alpn, BoxConnection, BoxDuplex, Connection, ConnectionError, P2pCode, PairAnswer, PairRequest,
    PeerAddr, PeerEndpoint, PeerError, PeerId, Transport, TransportError, request_pairing,
};
use futures_util::FutureExt as _;
use serde_json::{Value, json};
use tokio::{sync::OwnedMutexGuard, time::Instant};
use tokio_util::sync::CancellationToken;

use super::feed::clean;
use crate::{engine::Inner, model::lock};

/// How long a box paired peer to peer may stay unreachable before its link
/// stops trying.
pub(super) const RETRY_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// [`RETRY_FOR`] for a throwaway box, which is then forgotten. It is the
/// default of `EngineOptions::ephemeral_window`.
pub(crate) const EPHEMERAL_RETRY_FOR: Duration = Duration::from_secs(60 * 60);

/// The least a link the restore opens tries before it may give up, also
/// when the box was last reached longer ago than its window: the time this
/// machine was off says nothing about the box, and right after a start the
/// network may not be up yet.
pub(super) const RESTORE_GRACE: Duration = Duration::from_secs(10 * 60);

/// The shortest window an ephemeral box gets, whatever is configured. A
/// shorter one would end on one or two attempts: they run up to 2 minutes
/// apart, a dial to a box that is gone takes up to 30 seconds, and after a
/// restart or a sleep [`RESTORE_GRACE`] grants this much anyway.
pub(super) const MIN_EPHEMERAL_WINDOW: Duration = RESTORE_GRACE;

/// Why a link to a box paired peer to peer stopped for good. Not a
/// [`PeerError`]: their texts are about one dial, and wrapping these in one
/// would say twice that the box is not reachable.
#[derive(Debug, thiserror::Error)]
pub(super) enum PeerLinkError {
    /// The box stayed unreachable for its window; `since` says for how
    /// long, as [`Unreached::text`] words it.
    #[error(
        "box {name} has not been reachable {since}, so devlanes stopped trying. Run `devlanes \
         remote connect {name}` once it is back."
    )]
    GaveUp {
        /// The box's name here.
        name: String,
        /// Such as "for 24 hours".
        since: String,
    },
    /// A throwaway box stayed unreachable for its window, so it is
    /// forgotten. The text says nothing of its synced folders: the forget
    /// decides about them after this text is written.
    #[error(
        "box {name} has not been reachable {since}, so devlanes stopped trying and forgets this \
         throwaway box. To use it again, get a new pairing code with `devlanes daemon pair` on \
         the box. Then run `devlanes remote connect <pairing-code>` here."
    )]
    GaveUpEphemeral {
        /// The box's name here.
        name: String,
        /// Such as "for an hour".
        since: String,
    },
    /// The box refused this machine's key, as after `daemon revoke` there.
    #[error(
        "box {name} no longer accepts this machine. To connect again, get a new pairing code \
         with `devlanes daemon pair` on the box. Then run `devlanes remote connect \
         <pairing-code>` here."
    )]
    Refused {
        /// The box's name here.
        name: String,
    },
}

/// Why box `name` cannot be connected while it refuses this machine's key.
pub(super) fn refused_text(name: &str) -> String {
    PeerLinkError::Refused {
        name: name.to_owned(),
    }
    .to_string()
}

/// Longest text a box chose that this daemon passes on in a P2P message,
/// in bytes. More than [`clean`] keeps, which is sized for names and would
/// cut this daemon's own messages around such a text.
const MAX_REASON: usize = 1024;

/// `text`, part of which a box may have chosen (a close reason, a decode
/// error quoting what it sent), without the characters [`clean`] drops,
/// cut to [`MAX_REASON`] bytes. Each character goes through [`clean`], so
/// the two never differ in what they keep. `devlanes-transport-iroh`
/// cleans the close reasons it reports with its own list of format
/// characters, in its `text.rs`; that list and `clean`'s should stay the
/// same.
pub(super) fn clean_reason(text: &str) -> String {
    let mut cleaned = String::new();
    let mut buffer = [0u8; 4];
    for c in text.chars() {
        let kept = clean(c.encode_utf8(&mut buffer));
        if cleaned.len() + kept.len() > MAX_REASON {
            break;
        }
        cleaned.push_str(&kept);
    }
    cleaned
}

/// What [`PeerTransport`] remembers of the last connection it returned.
#[derive(Default)]
struct LastConnection {
    /// The serial of that connection; an older one writes nothing here.
    serial: u64,
    /// The box closed that connection because it refused this machine's key.
    refused: bool,
}

/// Dials one box paired peer to peer, pinned to the key the pairing stored.
///
/// A box that revokes its last paired client closes that client's
/// session as refused and then stops listening, so the next dial finds no
/// listener, which is transient. So every connection this returns reports a
/// refusal it sees back here, and the next [`Transport::connect`] fails as
/// refused, for good, without dialing. Only the record is shared: a strong
/// reference to an earlier connection would keep that QUIC connection open.
pub(super) struct PeerTransport {
    endpoint: Arc<dyn PeerEndpoint>,
    addr: PeerAddr,
    last: Arc<Mutex<LastConnection>>,
}

impl PeerTransport {
    /// Dials `addr` through `endpoint`. A transport for a pairing the box
    /// already `refused`, as the store remembers it across links and
    /// restarts, fails as refused without dialing.
    pub(super) fn new(endpoint: Arc<dyn PeerEndpoint>, addr: PeerAddr, refused: bool) -> Self {
        Self {
            endpoint,
            addr,
            last: Arc::new(Mutex::new(LastConnection { serial: 0, refused })),
        }
    }
}

#[async_trait]
impl Transport for PeerTransport {
    /// A session connection to the box, or [`PeerError::Refused`] without a
    /// dial when the box refused the last one.
    async fn connect(&self) -> Result<BoxConnection, TransportError> {
        if lock(&self.last).refused {
            return Err(PeerError::Refused.into());
        }
        let inner = self.endpoint.connect(&self.addr, Alpn::Tunnel).await?;
        let serial = {
            let mut last = lock(&self.last);
            last.serial += 1;
            last.refused = false;
            last.serial
        };
        Ok(Box::new(Watched {
            inner,
            last: self.last.clone(),
            serial,
        }))
    }
}

/// A connection [`PeerTransport`] returned, which writes a refusal it sees
/// into the transport's record.
///
/// The session asks [`Connection::failure_within`] when the connection
/// closes, on a read error and on a failed handshake, but not when it ends
/// through a failed ping or report write, which can coincide with the
/// box's refusal. Every ending calls [`Connection::shutdown`], so that and
/// [`Connection::closed`] look for the refusal too.
struct Watched {
    inner: BoxConnection,
    last: Arc<Mutex<LastConnection>>,
    serial: u64,
}

impl Watched {
    /// Records `reason` as a refusal when it is the box refusing this
    /// machine's key and this is still the transport's newest connection.
    fn note(&self, reason: Option<&str>) {
        // `contains`: the memory endpoint's reason comes wrapped in yamux's.
        let refused = PeerError::Refused.to_string();
        if reason.is_some_and(|reason| reason.contains(&refused)) {
            let mut last = lock(&self.last);
            if last.serial == self.serial {
                last.refused = true;
            }
        }
    }

    /// Records the failure reason of a connection that is already closed,
    /// without waiting. Runs from `shutdown`, which is not async and may run
    /// from a drop: only a future that is ready is polled, so no timer is
    /// waited on, and nothing runs outside a runtime, where creating one
    /// would panic.
    fn note_if_closed(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        if self.inner.closed().now_or_never().is_none() {
            return;
        }
        if let Some(reason) = self.inner.failure_within(Duration::ZERO).now_or_never() {
            self.note(reason.as_deref());
        }
    }
}

#[async_trait]
impl Connection for Watched {
    /// Opens a stream on the connection.
    async fn open(&self) -> Result<BoxDuplex, ConnectionError> {
        self.inner.open().await
    }

    /// When the box last sent data.
    fn last_inbound(&self) -> Instant {
        self.inner.last_inbound()
    }

    /// The connection's failure reason, recorded when it is a refusal.
    async fn failure_within(&self, limit: Duration) -> Option<String> {
        let reason = self.inner.failure_within(limit).await;
        self.note(reason.as_deref());
        reason
    }

    /// Looks for a refusal before closing: after this side's own close the
    /// box's reason could no longer be told apart.
    fn shutdown(&self) {
        self.note_if_closed();
        self.inner.shutdown();
    }

    /// Resolves once closed, after recording a refusal.
    async fn closed(&self) {
        self.inner.closed().await;
        let reason = self.inner.failure_within(Duration::ZERO).await;
        self.note(reason.as_deref());
    }
}

/// How long before a restored link started its box was last reached, from
/// the stored times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unreached {
    /// The time between that and the start of the link.
    pub(super) away: Duration,
    /// It was the pairing, not a connection.
    pub(super) paired: bool,
}

impl Unreached {
    /// From the box's stored `last_connected` and `paired_at` at `now`,
    /// all Unix milliseconds: the later of the two, since a pairing made
    /// after the last connection reached the box too. A time ahead of the
    /// clock, after the clock stepped back, counts as now.
    pub(super) fn at(last_connected: Option<i64>, paired_at: i64, now: i64) -> Self {
        let (last, paired) = match last_connected {
            Some(connected) if connected > paired_at => (connected, false),
            _ => (paired_at, true),
        };
        let away = u64::try_from(now.saturating_sub(last)).unwrap_or(0);
        Self {
            away: Duration::from_millis(away),
            paired,
        }
    }

    /// Since when the box was not reached, when `more` passed after the
    /// link started: "since it was last connected 3 days ago".
    fn text(self, more: Duration) -> String {
        let what = if self.paired {
            "it was paired"
        } else {
            "it was last connected"
        };
        format!("since {what} {} ago", span(self.away + more))
    }
}

/// `duration` in words, rounded down to whole days from two days, hours
/// from one hour, or minutes.
fn span(duration: Duration) -> String {
    let minutes = duration.as_secs() / 60;
    let (hours, days) = (minutes / 60, minutes / (24 * 60));
    match (days, hours, minutes) {
        (2.., _, _) => format!("{days} days"),
        (_, 1, _) => "an hour".to_owned(),
        (_, 2.., _) => format!("{hours} hours"),
        (_, _, 0..=1) => "a minute".to_owned(),
        _ => format!("{minutes} minutes"),
    }
}

/// Bounds how long the link to a box paired peer to peer keeps trying, around
/// its [`PeerTransport`].
///
/// A failed dial past the deadline, and a refused key at once, become
/// permanent [`PeerLinkError`]s, which end the link `failed`. The deadline
/// is on tokio's clock. The time a box was away before the daemon started
/// comes in through [`PeerAttempts::new`] from stored wall-clock times, and
/// never cuts the link's own attempts below [`RESTORE_GRACE`].
///
/// tokio's clock is std's `Instant`, which on Windows reads
/// `QueryPerformanceCounter` and, by every account of it, keeps counting
/// while the machine sleeps; std leaves it unspecified. So a gap between
/// two attempts much longer than the backoff allows ([`ASLEEP_AFTER`])
/// means the daemon was not running them, and the deadline moves to at
/// least [`RESTORE_GRACE`] after the attempt that follows: the first dial
/// after waking often fails before the network is back. Where the clock
/// stops during sleep no such gap shows, and nothing changes. A daemon that
/// restarts in a loop likewise grants a fresh grace at each start, so such
/// a box is retried for good and never forgotten, which errs on keeping a
/// pairing rather than deleting it.
pub(super) struct PeerAttempts {
    inner: Arc<dyn Transport>,
    name: String,
    ephemeral: bool,
    /// How long the box may stay unreachable.
    window: Duration,
    /// When the next failed dial ends the link; `None` while the last dial
    /// connected, so the box was reachable then.
    deadline: Mutex<Option<Instant>>,
    /// When the last attempt ended, on tokio's clock.
    last_attempt: Mutex<Option<Instant>>,
    /// For a restored link that has not connected yet: when it started, on
    /// tokio's clock and in Unix milliseconds, and how long its box had
    /// been away then, for the give-up text.
    restored: Mutex<Option<(Instant, i64, Unreached)>>,
    /// Set once the link stopped trying because the box stayed away.
    gave_up: Arc<AtomicBool>,
    /// Set once the link stopped because the box refused this machine's key.
    refused: Arc<AtomicBool>,
    /// The daemon's shutdown, which closes the endpoint before it stops
    /// the links ([`PeerAttempts::stops_with`]).
    shutdown: CancellationToken,
}

/// A gap between two attempts longer than this means the daemon was not
/// running them, as across a sleep: twice the longest wait the link's
/// backoff puts between attempts. The backoff comes from
/// `RemoteConnector::backoff()`, which in the binary is
/// `Backoff::default()` (`devlanes_transport`'s `reconnect.rs`), capped
/// at 2 minutes; the type does not expose its cap, so a connector with a
/// longer one needs this number changed.
const ASLEEP_AFTER: Duration = Duration::from_secs(2 * 2 * 60);

impl PeerAttempts {
    /// Tries box `name` through `inner` for [`RETRY_FOR`]. A throwaway box
    /// gets its `ephemeral` window instead, at least
    /// [`MIN_EPHEMERAL_WINDOW`]. A link the restore opened (`restored`) gets
    /// what is left of that since the box was last reached, and at least
    /// [`RESTORE_GRACE`]; one a person started gets it all.
    pub(super) fn new(
        inner: Arc<dyn Transport>,
        name: &str,
        ephemeral: Option<Duration>,
        restored: Option<Unreached>,
    ) -> Self {
        // The floor is applied here too, where the configured value enters,
        // so no caller can make a window end on one or two attempts.
        let window = ephemeral.map_or(RETRY_FOR, |window| window.max(MIN_EPHEMERAL_WINDOW));
        let now = Instant::now();
        let left = match restored {
            Some(unreached) => window.saturating_sub(unreached.away).max(RESTORE_GRACE),
            None => window,
        };
        Self {
            inner,
            name: name.to_owned(),
            ephemeral: ephemeral.is_some(),
            window,
            deadline: Mutex::new(Some(now + left)),
            last_attempt: Mutex::new(None),
            restored: Mutex::new(restored.map(|unreached| {
                let wall = i64::try_from(super::now_ms()).unwrap_or(i64::MAX);
                (now, wall, unreached)
            })),
            gave_up: Arc::default(),
            refused: Arc::default(),
            shutdown: CancellationToken::new(),
        }
    }

    /// Tells the attempts the daemon's `shutdown` token: once it fired, a
    /// dial that finds the endpoint closed waits for the link to stop.
    pub(super) fn stops_with(mut self, shutdown: CancellationToken) -> Self {
        self.shutdown = shutdown;
        self
    }

    /// Set once the link stopped trying because the box stayed away.
    pub(super) fn gave_up(&self) -> Arc<AtomicBool> {
        self.gave_up.clone()
    }

    /// Set once the link stopped because the box refused this machine's key.
    pub(super) fn refused(&self) -> Arc<AtomicBool> {
        self.refused.clone()
    }
}

#[async_trait]
impl Transport for PeerAttempts {
    /// Dials through the inner transport and applies the bounds.
    async fn connect(&self) -> Result<BoxConnection, TransportError> {
        // From the end of the last attempt to the start of this one is only
        // the backoff, however long a dial takes.
        let started = Instant::now();
        let gap = lock(&self.last_attempt).map(|ended| started.saturating_duration_since(ended));
        let result = self.inner.connect().await;
        let now = Instant::now();
        *lock(&self.last_attempt) = Some(now);
        let error = match result {
            Ok(connection) => {
                *lock(&self.deadline) = None;
                *lock(&self.restored) = None;
                return Ok(connection);
            }
            Err(error) => error,
        };
        // Daemon shutdown closes the endpoint for good before it stops the
        // links. The box is not unreachable then and the link has nothing
        // to retry or fail for, so the attempt waits until the link is
        // stopped, which ends it, and the link keeps showing `connecting`;
        // the link's connect timeout bounds the wait if no stop comes. The
        // endpoint answers `Closed` only once its `close` ran, which this
        // daemon does only in shutdown; a `Closed` without the shutdown
        // token, as from a close the daemon did not start or iroh's lookup
        // handles failing on an endpoint closed under it, is an ordinary
        // failed attempt, retried, rather than a wait that may never end.
        if self.shutdown.is_cancelled() && matches!(error.downcast_ref(), Some(PeerError::Closed)) {
            tracing::debug!(host = %self.name, "not dialing a box: the daemon is stopping");
            std::future::pending::<()>().await;
        }
        let name = self.name.clone();
        if matches!(error.downcast_ref(), Some(PeerError::Refused)) {
            self.refused.store(true, Ordering::SeqCst);
            return Err(TransportError::permanent(PeerLinkError::Refused { name }));
        }
        if error.is_permanent() {
            return Err(error);
        }
        let deadline = {
            let mut deadline = lock(&self.deadline);
            // The first failure after a connection starts the window: the
            // box was reached until about then.
            let at = deadline.get_or_insert(now + self.window);
            if gap.is_some_and(|gap| gap > ASLEEP_AFTER) {
                *at = (*at).max(now + RESTORE_GRACE);
            }
            *at
        };
        if now < deadline {
            return Err(error);
        }
        self.gave_up.store(true, Ordering::SeqCst);
        let last = clean_reason(&error.to_string());
        tracing::info!(host = %self.name, error = %last, "stopped trying a box that stayed unreachable");
        let since = match *lock(&self.restored) {
            // The larger of the two clocks, so the text stays true where
            // tokio's stops while the machine sleeps.
            Some((started, wall, unreached)) => {
                let now_wall = i64::try_from(super::now_ms()).unwrap_or(i64::MAX);
                let walled = u64::try_from(now_wall.saturating_sub(wall)).unwrap_or(0);
                unreached.text((now - started).max(Duration::from_millis(walled)))
            }
            // At least the window passed since the first failure, also
            // after a gap that granted more.
            None => format!("for {}", span(self.window)),
        };
        Err(TransportError::permanent(if self.ephemeral {
            PeerLinkError::GaveUpEphemeral { name, since }
        } else {
            PeerLinkError::GaveUp { name, since }
        }))
    }
}

impl Inner {
    /// The bounded transport of box `paired`: a link a person started gets
    /// the whole window, a link the restore opens (`restored`) what is left
    /// of it since the box was last reached ([`Unreached::at`]), at least
    /// [`RESTORE_GRACE`].
    pub(super) async fn peer_attempts(
        &self,
        paired: &P2pBox,
        restored: bool,
    ) -> Result<PeerAttempts, RpcError> {
        let Some(endpoint) = self.integ.peer.clone() else {
            return Err(RpcError::new(
                "not_supported_yet",
                json!({"feature": "peer-to-peer boxes"}),
                1,
            ));
        };
        let Ok(id) = paired.peer_key.parse::<PeerId>() else {
            tracing::warn!(host = %paired.name, "the stored key of a box paired peer to peer is damaged");
            return Err(super::pairing_missing(&paired.name));
        };
        let direct = paired
            .direct_addrs
            .iter()
            .filter_map(|addr| match addr.parse::<SocketAddr>() {
                Ok(addr) => Some(addr),
                Err(_) => {
                    tracing::debug!(host = %paired.name, %addr, "skipping a stored box address that does not parse");
                    None
                }
            })
            .collect();
        let addr = PeerAddr {
            id,
            relay: paired.relay_url.clone(),
            direct,
        };
        let unreached = if restored {
            let last = self
                .store
                .remote_hosts()
                .await
                .map_err(crate::registry::store_error)?
                .into_iter()
                .find(|host| host.name == paired.name && host.transport == super::P2P)
                .and_then(|host| host.last_connected);
            let now = i64::try_from(super::now_ms()).unwrap_or(i64::MAX);
            Some(Unreached::at(last, paired.paired_at, now))
        } else {
            None
        };
        let transport = Arc::new(PeerTransport::new(endpoint, addr, paired.refused));
        let ephemeral = paired.ephemeral.then_some(self.opts.ephemeral_window);
        Ok(
            PeerAttempts::new(transport, &paired.name, ephemeral, unreached)
                .stops_with(self.shutdown.clone()),
        )
    }
}

/// Longest box name this client keeps for a box paired peer to peer, in
/// bytes.
const MAX_NAME: usize = 63;

/// What a pairing dial the box refuses in the handshake means. The box
/// listens, but has no valid pairing code, and its admission says so the
/// same way for every cause.
const NO_P2P_CODE_OPEN: &str = "the box has no valid pairing code. The code expired, was already \
                                used, or the box's daemon restarted since it was printed. Get a \
                                new pairing code with `devlanes daemon pair` on the box";

/// Longest wait before pairing again that a box may ask for, in
/// milliseconds; a longer one is passed on as this.
const MAX_RETRY_AFTER_MS: u64 = 24 * 60 * 60 * 1000;

/// Whether `name` starts with the pairing code prefix, in any case. The CLI
/// would take such a name for a pairing code.
fn looks_like_p2p_code(name: &str) -> bool {
    name.get(..P2P_CODE_PREFIX.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(P2P_CODE_PREFIX))
}

/// Whether `name` may be given for a box paired peer to peer. It takes what
/// `remote.boxes` allows (letters, digits, `-` and `_`), at most
/// [`MAX_NAME`] bytes. It may not start with `-`, which `remote connect`
/// would read as an option, nor with the pairing code prefix.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('-')
        && !looks_like_p2p_code(name)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The name a box that calls itself `answered` gets here: lowercase, every
/// character but letters, digits, `-` and `_` turned into `-`, no `-` at
/// either end, `box-` before a name that starts like a pairing code, cut so that
/// a `-9` suffix still fits in [`MAX_NAME`], and `box` when nothing is
/// left. The box chooses `answered`, so it is never shown or stored as sent.
fn derived_name(answered: &str) -> String {
    let mapped: String = answered
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9' | '-' | '_') => c,
            _ => '-',
        })
        .skip_while(|c| *c == '-')
        .take(MAX_NAME)
        .collect();
    let mut name = if looks_like_p2p_code(&mapped) {
        format!("box-{mapped}")
    } else {
        mapped
    };
    // ASCII only by now, so any byte is a character boundary.
    name.truncate(MAX_NAME - 2);
    let name = name.trim_end_matches('-');
    if name.is_empty() {
        "box".to_owned()
    } else {
        name.to_owned()
    }
}

/// The most a `host` may hold: the longest DNS name, longer than any box
/// name or SSH destination in use.
const MAX_HOST: usize = 253;

/// `bad_p2p_code` for a `host` that holds a pairing code or most of one
/// ([`devlanes_proto::remote::holds_p2p_code`]), or any text longer than
/// [`MAX_HOST`]. Such text holds a secret, so it is never passed to `ssh`,
/// listed as a box, echoed or logged as a host.
pub(super) fn p2p_code_as_host(host: &str) -> Option<RpcError> {
    if devlanes_proto::remote::holds_p2p_code(host) {
        return Some(bad_p2p_code(
            "this looks like a pairing code or part of one, not a box name. To pair, copy the \
             whole pairing code from `devlanes daemon pair` on the box and run `devlanes remote \
             connect <pairing-code>`.",
        ));
    }
    (host.len() > MAX_HOST).then(|| {
        bad_p2p_code(
            "this is longer than any box name or SSH destination. Give the box's name or SSH \
             host.",
        )
    })
}

/// `bad_p2p_code`: text that is not a usable pairing code.
fn bad_p2p_code(message: impl std::fmt::Display) -> RpcError {
    RpcError::new("bad_p2p_code", json!({"message": message.to_string()}), 2)
}

/// `pairing_refused`: the box answered the pairing with a refusal, whose
/// text says what to do, and how long to wait when it said so.
fn pairing_refused(message: &str, retry_after_ms: Option<u64>) -> RpcError {
    let retry_after_ms = retry_after_ms.map(|wait| wait.min(MAX_RETRY_AFTER_MS));
    RpcError::new(
        "pairing_refused",
        json!({"message": clean_reason(message), "retry_after_ms": retry_after_ms}),
        4,
    )
}

/// What already has a box name here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    /// Another box paired peer to peer.
    Paired,
    /// A box reached over SSH or through a command, recorded or connecting.
    Reached,
    /// An entry of `remote.boxes` in the user config.
    Configured,
    /// The folder `sync/<name>`, left by an earlier box. It holds the name
    /// only for a new throwaway pairing, whose forget would delete it.
    Synced,
}

impl Holder {
    /// The `taken_by` field of `box_name_taken`.
    fn code(self) -> &'static str {
        match self {
            Self::Paired => "p2p",
            Self::Reached => "ssh_or_command",
            Self::Configured => "user_config",
            Self::Synced => "synced_folder",
        }
    }

    /// What has the name, after "taken by".
    fn text(self) -> &'static str {
        match self {
            Self::Paired => "another box paired peer to peer",
            Self::Reached => "a box reached over SSH or through a command",
            Self::Configured => "an entry of remote.boxes in the user config",
            Self::Synced => "folders synced from an earlier box",
        }
    }
}

/// `box_name_taken`: `holder` already has box name `name` here. With
/// `p2p_code_used`, the box had already used the pairing code up. The data
/// says so, so that a client that words the error itself asks for a new
/// pairing code.
fn name_taken(name: &str, holder: Holder, p2p_code_used: bool, message: String) -> RpcError {
    let mut data = json!({"name": name, "taken_by": holder.code(), "message": message});
    if p2p_code_used {
        data["p2p_code_used"] = json!(true);
    }
    RpcError::new("box_name_taken", data, 1)
}

/// `box_name_taken` with `taken_by: "synced_folder"`. Its data also has
/// `folder`, the path as `message` prints it. A client needs it whole: a
/// path may hold ". ", which ends a sentence in the message.
fn synced_taken(name: &str, p2p_code_used: bool, message: String, folder: &str) -> RpcError {
    let mut error = name_taken(name, Holder::Synced, p2p_code_used, message);
    error.data["folder"] = json!(folder);
    error
}

/// A box [`Inner::pair_p2p`] paired with, and the connect lock it still
/// holds.
pub(super) struct Paired {
    /// The name the box is kept under.
    pub(super) name: String,
    /// The box was paired with before, so it kept that pairing's name.
    pub(super) kept: bool,
    /// The name the box would have had, when another paired box holds it
    /// and this one got a suffix. It may be this box before its key changed.
    pub(super) held_by_pairing: Option<String>,
    /// [`Remotes::connecting`](super::Remotes), held from writing the row
    /// until the caller opened the link, so no forget or restore runs in
    /// between.
    pub(super) connecting: OwnedMutexGuard<()>,
}

/// The error of a pairing dial that failed, for the box called `label`
/// here. An unreachable box is most often one whose pairing code expired.
/// The box stops listening then, so the text names the code's age too. It
/// is written here in full around the cause, not appended to
/// [`PeerError::Unreachable`]'s own text. It keeps that text's opening
/// words, "the box is not reachable", which the CLI's docs and tests match
/// on.
fn pairing_dial_failed(label: &str, error: &TransportError) -> RpcError {
    let reason = clean_reason(&error.to_string());
    match error.downcast_ref::<PeerError>() {
        Some(PeerError::InvalidId(_)) => bad_p2p_code(reason),
        Some(PeerError::Refused) => pairing_refused(NO_P2P_CODE_OPEN, None),
        Some(PeerError::Unreachable(cause)) => pairing_failed(
            label,
            format!(
                "the box is not reachable ({}). Check that its devlanes daemon is running and \
                 that the pairing code is less than {} minutes old.",
                clean_reason(cause),
                PAIRING_CODE_TTL_MS / 60_000
            ),
        ),
        _ => pairing_failed(label, reason),
    }
}

/// `remote_failed` for a pairing that failed before the box was kept, with
/// `pairing: true`. Its text is about the box in the pairing code, which
/// `remote ls` may not list, so clients show it as it is.
fn pairing_failed(label: &str, message: impl std::fmt::Display) -> RpcError {
    let mut error = super::remote_failed(label, message);
    if let Some(data) = error.data.as_object_mut() {
        data.insert("pairing".into(), Value::Bool(true));
    }
    error
}

/// What [`Inner::forget_pairing`] did.
pub(super) struct Forgot {
    /// Both rows of the pairing were deleted, so the box is forgotten.
    pub(super) deleted: bool,
    /// For a forgotten throwaway box: what happened to its synced folders.
    pub(super) synced: Option<Synced>,
}

/// The last `remote.state` event of box `name`: `stopped`. A box that
/// `forgot` says was forgotten also gets `forgotten: true` and what
/// happened to its synced folders.
pub(super) fn stopped_event(name: &str, forgot: Option<&Forgot>) -> Value {
    let mut event = json!({"host": name, "state": "stopped"});
    if let Some(forgot) = forgot.filter(|forgot| forgot.deleted) {
        event["forgotten"] = json!(true);
        if let (Some(event), Some(Value::Object(fields))) =
            (event.as_object_mut(), forgot.synced.map(Synced::fields))
        {
            event.extend(fields);
        }
    }
    event
}

/// What forgetting a throwaway box did with the folders synced from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Synced {
    /// They were deleted.
    Removed,
    /// There were none.
    Absent,
    /// They stay, for the reason this `kept_synced` code gives.
    Kept(&'static str),
}

impl Synced {
    /// The fields an answer or event about the forget carries.
    pub(super) fn fields(self) -> Value {
        match self {
            Self::Removed => json!({"removed_synced": true}),
            Self::Absent => json!({"removed_synced": false}),
            Self::Kept(reason) => json!({"removed_synced": false, "kept_synced": reason}),
        }
    }
}

/// `kept_synced` reason: another box holds the name, so the folder may be
/// its own.
pub(super) const KEPT_NAME_HELD: &str = "name_held";

/// `kept_synced` reason: deleting the folder failed. The log has why.
pub(super) const KEPT_REMOVAL_FAILED: &str = "removal_failed";

/// Deletes `dir`, the folder a forgotten box's syncs landed in, when it is
/// a plain folder directly in the sync root `root` once both are resolved:
/// never `root` itself, nor a link or junction, nor anything one points
/// at. False when there is no such folder. Blocking.
fn remove_synced_folder(root: &Path, dir: &Path) -> Result<bool, String> {
    let shown = dir.display();
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("{shown}: {error}")),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{shown} is not a plain folder"));
    }
    // Resolved and compared, so a junction the check above misses, or a
    // name that resolves elsewhere, still leaves everything as it is.
    let resolve = |path: &Path| {
        std::fs::canonicalize(path).map_err(|error| format!("{}: {error}", path.display()))
    };
    let (root, resolved) = (resolve(root)?, resolve(dir)?);
    if resolved == root || resolved.parent() != Some(root.as_path()) {
        return Err(format!("{shown} is not directly in the sync folder"));
    }
    // `dir`, not what it resolves to: the deletion does not follow links,
    // also below it, should one replace the folder after the checks.
    crate::files::remove_dir_all(dir).map_err(|error| format!("{shown}: {error}"))?;
    Ok(true)
}

/// The `bad_request` for a name a box cannot be given.
fn bad_name(name: &str) -> RpcError {
    RpcError::new(
        "bad_request",
        json!({
            "message": format!(
                "a box name has at most {MAX_NAME} letters, digits, `-` and `_`, does not start \
                 with `-` and does not start with `{P2P_CODE_PREFIX}`"
            ),
            "name": name,
        }),
        2,
    )
}

impl Inner {
    /// `connect` with a pairing code: pairs with the box in `text` and
    /// stores it. A box paired with before keeps its name and ignores
    /// `given`. A new one is kept under `given`, or under its host name made
    /// safe, with `-2` to `-9` when that is taken. A `given` name another box
    /// has fails before the pairing code is used. The secret goes only to the
    /// key in the pairing code, over the pairing ALPN, on a direct path. It
    /// is neither logged nor stored. A pairing that fails stores nothing.
    /// Text the box chose reaches the error messages cleaned.
    pub(super) async fn pair_p2p(
        self: &Arc<Self>,
        text: &str,
        given: Option<String>,
    ) -> Result<Paired, RpcError> {
        let p2p_code = P2pCode::parse(text).map_err(bad_p2p_code)?;
        let Some(endpoint) = self.integ.peer.clone() else {
            return Err(RpcError::new(
                "not_supported_yet",
                json!({"feature": "peer-to-peer pairing"}),
                1,
            ));
        };
        let key = p2p_code.addr.id.to_string();
        let stored = self.paired_key(&key).await?;
        // A box paired with before keeps its name, so a name given for it
        // is no reason to fail.
        let given = given.filter(|_| stored.is_none());
        if let Some(name) = &given {
            if !valid_name(name) {
                return Err(bad_name(name));
            }
            let throwaway = p2p_code.ephemeral;
            if let Some((holder, spelled)) = self.name_holder(name, &key, throwaway).await? {
                if holder == Holder::Synced {
                    let folder = self.synced_dir_text(name);
                    let message = format!(
                        "folders synced from an earlier box named {name} are in {folder}. Move \
                         them, or choose another name with `--name`."
                    );
                    return Err(synced_taken(name, false, message, &folder));
                }
                let message = if holder == Holder::Paired {
                    // A box whose key file was replaced pairs as a new key,
                    // so its old pairing still holds the name.
                    format!(
                        "the box name {name} is taken by {}. If that was this box before its key \
                         changed, run `devlanes remote disconnect {spelled} --forget` and pair \
                         again with this pairing code. Otherwise choose another name with \
                         `--name`.",
                        holder.text()
                    )
                } else {
                    format!(
                        "the box name {name} is taken by {}. Choose another with `--name`.",
                        holder.text()
                    )
                };
                return Err(name_taken(name, holder, false, message));
            }
        }
        let identity = self.client_identity().await?;
        // Named after the pairing's box until it has a name here.
        let label = stored
            .as_ref()
            .map(|stored| stored.name.clone())
            .or_else(|| given.clone())
            .unwrap_or_else(|| super::p2p_address(&key));
        let connection = match endpoint.connect(&p2p_code.addr, Alpn::Pair).await {
            Ok(connection) => connection,
            Err(error) => return Err(pairing_dial_failed(&label, &error)),
        };
        let request = PairRequest::new(
            &p2p_code.secret,
            identity.id,
            identity.name,
            format!("devlanes {}", devlanes_version::VERSION),
        );
        let answer = request_pairing(connection, request)
            .await
            .map_err(|error| {
                let reason = clean_reason(&error.to_string());
                pairing_failed(&label, format!("pairing with the box failed: {reason}"))
            })?;
        let answered = match answer {
            PairAnswer::Paired { name, .. } => name,
            PairAnswer::Refused {
                message,
                retry_after_ms,
            } => return Err(pairing_refused(&message, retry_after_ms)),
        };
        // The box pinned this machine's key and used the pairing code up.
        // The rest runs in a task of its own, so a request dropped from here
        // on, as by Ctrl-C while it waits for the lock, still keeps the
        // pairing.
        let engine = self.clone();
        let (addr, ephemeral) = (p2p_code.addr.clone(), p2p_code.ephemeral);
        tokio::spawn(async move {
            engine
                .keep_pairing(key, addr, ephemeral, given, answered)
                .await
        })
        .await
        // As other failed tasks report it (`spawn_task`, an internal failure).
        .map_err(|error| crate::registry::internal("spawn_task", error))?
    }

    /// [`Inner::pair_p2p`]'s work after the box paired with this
    /// machine: picks the name and stores the pairing with the box `key` at
    /// `addr`, `answered` being the name the box gave itself.
    async fn keep_pairing(
        self: Arc<Self>,
        key: String,
        addr: PeerAddr,
        ephemeral: bool,
        given: Option<String>,
        answered: String,
    ) -> Result<Paired, RpcError> {
        // Held until the caller opened the link: no other connect takes the
        // name between the check and the row, and no forget of an earlier
        // link deletes the row before the new link reads it.
        let connecting = self.remote.connecting.clone().lock_owned().await;
        // Looked up again under the lock: a pairing or a forget since the
        // first look decides which name rule applies.
        let stored = self.paired_key(&key).await?;
        // A new throwaway box must not take the folder of an earlier box:
        // its forget would delete it. A box paired before owns its folder.
        let folders = ephemeral && stored.is_none();
        let mut held_by_pairing = None;
        let name = match (&stored, given) {
            (Some(stored), _) => stored.name.clone(),
            (None, Some(name)) => match self.name_holder(&name, &key, folders).await? {
                None => name,
                Some((Holder::Synced, _)) => {
                    let folder = self.synced_dir_text(&name);
                    let message = format!(
                        "folders synced from an earlier box named {name} are in {folder}. This \
                         machine kept no pairing, and the box used up the pairing code. Get a new \
                         pairing code with `devlanes daemon pair` on the box. Then move the \
                         folders, or choose another name with `--name`."
                    );
                    return Err(synced_taken(&name, true, message, &folder));
                }
                Some((holder, spelled)) => {
                    let other = if holder == Holder::Paired {
                        format!(
                            "If the other box was this one before its key changed, run `devlanes \
                             remote disconnect {spelled} --forget` first. Otherwise choose \
                             another name with `--name`."
                        )
                    } else {
                        "Then choose another name with `--name`.".to_owned()
                    };
                    return Err(name_taken(
                        &name,
                        holder,
                        true,
                        format!(
                            "the box name {name} was taken by {} while this machine paired with \
                             the box. The box used up the pairing code. Get a new pairing code \
                             with `devlanes daemon pair` on the box. {other}",
                            holder.text()
                        ),
                    ));
                }
            },
            (None, None) => {
                let base = derived_name(&answered);
                let (name, holder) = self.free_name(&base, &key, folders).await?;
                // A box whose key file was replaced pairs as a new key, and
                // its old pairing holds the plain name: the answer says so,
                // so a client can offer to forget it.
                if let Some((Holder::Paired, spelled)) = holder {
                    held_by_pairing = Some(spelled);
                }
                name
            }
        };
        let paired = P2pBox {
            name,
            peer_key: key,
            relay_url: addr.relay.clone(),
            direct_addrs: addr.direct.iter().map(ToString::to_string).collect(),
            ephemeral,
            paired_at: i64::try_from(super::now_ms()).unwrap_or(i64::MAX),
            // The box accepted this machine's key just now, which clears a
            // refusal stored for an earlier pairing.
            refused: false,
        };
        let row = self
            .store
            .add_p2p_box(paired)
            .await
            .map_err(crate::registry::store_error)?;
        tracing::info!(host = %row.name, peer = %addr.id.short(), ephemeral = row.ephemeral, "paired with a box peer to peer");
        Ok(Paired {
            name: row.name,
            kept: stored.is_some(),
            held_by_pairing,
            connecting,
        })
    }

    /// Whether `host` is the name of a box paired peer to peer. A name that
    /// differs from one only in case is not: connecting it fails with
    /// `box_name_ambiguous`, also when it brings a code.
    pub(super) async fn is_peer_box(&self, host: &str) -> Result<bool, RpcError> {
        Ok(self
            .store
            .p2p_box(host.to_owned())
            .await
            .map_err(crate::registry::store_error)?
            .is_some())
    }

    /// Whether `host` is a box paired peer to peer whose refusal of this
    /// machine is stored. A name that is also a `remote.boxes` entry is
    /// not, so connecting it still fails with `box_name_ambiguous`.
    pub(super) async fn refused_pairing(&self, host: &str) -> Result<bool, RpcError> {
        let refused = self
            .store
            .p2p_box(host.to_owned())
            .await
            .map_err(crate::registry::store_error)?
            .is_some_and(|paired| paired.refused);
        Ok(refused && self.configured_box(host).await.is_none())
    }

    /// The stored spelling of the box paired peer to peer that `host` names
    /// in another case. Such a name must not become an SSH destination: on a
    /// file system that ignores case, the two would share a sync directory.
    pub(super) async fn peer_box_spelled(&self, host: &str) -> Result<Option<String>, RpcError> {
        Ok(self
            .store
            .p2p_boxes()
            .await
            .map_err(crate::registry::store_error)?
            .into_iter()
            .find(|paired| paired.name != host && paired.name.eq_ignore_ascii_case(host))
            .map(|paired| paired.name))
    }

    /// The stored pairing with the box whose key is `key`.
    async fn paired_key(&self, key: &str) -> Result<Option<P2pBox>, RpcError> {
        self.store
            .p2p_box_by_key(key.to_owned())
            .await
            .map_err(crate::registry::store_error)
    }

    /// Forgets the throwaway box under `name`, whose link with connect serial
    /// `serial`, for the pairing `pairing`, gave up. It closes that link and
    /// calls [`Inner::forget_pairing`]. A pairing made again since, or a
    /// newer link of the name, keeps everything. The connect lock orders this
    /// against them: pairing holds it from writing its row until the new
    /// link is open. The box keeps its own record of this client until
    /// `daemon revoke` there.
    pub(super) async fn forget_peer_box(
        self: &Arc<Self>,
        name: &str,
        serial: u64,
        pairing: &super::PeerPairing,
    ) {
        if self.shutdown.is_cancelled() {
            return;
        }
        // Held throughout, so a connect or the restore never opens the
        // name halfway through.
        let connecting = self.remote.connecting.lock().await;
        let current = match self.store.p2p_box(name.to_owned()).await {
            Ok(current) => current,
            Err(error) => {
                tracing::warn!(%error, host = %name, "cannot read the pairing to forget");
                return;
            }
        };
        if !current
            .is_some_and(|row| row.peer_key == pairing.key && row.paired_at == pairing.paired_at)
        {
            tracing::debug!(host = %name, "not forgetting a box paired again since its link gave up");
            return;
        }
        let conn = {
            let mut hosts = lock(&self.remote.hosts);
            match hosts.get(name) {
                Some(conn) if conn.serial != serial => return,
                Some(_) => hosts.remove(name),
                None => None,
            }
        };
        if let Some(conn) = conn {
            // Waits for the link and its sync tasks, so nothing writes into
            // the folders the forget deletes.
            conn.close().await;
            self.remote.wake_others(conn.serial);
        }
        let forgot = self.forget_pairing(name, pairing, true).await;
        drop(connecting);
        match (forgot.deleted, forgot.synced) {
            (false, _) => {}
            (true, Some(Synced::Removed)) => {
                tracing::info!(host = %name, "forgot a throwaway box that stayed unreachable and deleted the folders synced from it")
            }
            (true, _) => {
                tracing::info!(host = %name, "forgot a throwaway box that stayed unreachable")
            }
        }
        self.bus.emit(
            devlanes_proto::remote::STATE_EVENT,
            stopped_event(name, Some(&forgot)),
        );
        self.announce_findings();
        self.reconcile_box_ports().await;
        self.reassign();
        self.publish_routes();
    }

    /// `disconnect` with `forget`: closes the link of `name` whatever it is
    /// doing and forgets the box paired peer to peer under that name. A
    /// throwaway box loses its synced folders too, as on a plain disconnect.
    /// Fails with `box_not_p2p` for any other name: a box reached over SSH or
    /// through a command keeps only a token, which the box revokes.
    pub(super) async fn forget_method(self: &Arc<Self>, name: &str) -> Result<Value, RpcError> {
        let connecting = self.remote.connecting.lock().await;
        let Some(row) = self
            .store
            .p2p_box(name.to_owned())
            .await
            .map_err(crate::registry::store_error)?
        else {
            // As `connect` does: a name in another case is refused with the
            // stored spelling, never matched silently.
            if let Some(paired) = self.peer_box_spelled(name).await? {
                return Err(RpcError::new(
                    "box_name_ambiguous",
                    json!({
                        "name": name,
                        "paired_name": paired,
                        "message": format!(
                            "{name} differs only in case from {paired}, a box paired peer to \
                             peer here. To forget it, run `devlanes remote disconnect {paired} \
                             --forget`."
                        ),
                    }),
                    1,
                ));
            }
            return Err(RpcError::new(
                "box_not_p2p",
                json!({
                    "host": name,
                    "message": format!(
                        "{name} is not a box paired peer to peer here, so there is no pairing \
                         to forget. `devlanes remote disconnect {name}` stops connecting to it. \
                         `devlanes daemon revoke` on the box ends its pairing."
                    ),
                }),
                2,
            ));
        };
        let conn = lock(&self.remote.hosts).remove(name);
        if let Some(conn) = conn {
            // Waits for the link and its sync tasks, so nothing writes into
            // the folders the forget removes.
            conn.close().await;
            self.remote.wake_others(conn.serial);
        }
        let pairing = super::PeerPairing {
            key: row.peer_key,
            paired_at: row.paired_at,
        };
        let forgot = self.forget_pairing(name, &pairing, row.ephemeral).await;
        drop(connecting);
        // The link is gone either way, so `stopped` is announced. It says
        // `forgotten` only when the store deleted the pairing: otherwise the
        // pairing is still listed, its folders stay, and the request fails.
        self.bus.emit(
            devlanes_proto::remote::STATE_EVENT,
            stopped_event(name, Some(&forgot)),
        );
        self.announce_findings();
        self.reconcile_box_ports().await;
        self.reassign();
        self.publish_routes();
        if !forgot.deleted {
            return Err(crate::registry::internal(
                "state_error",
                format!(
                    "deleting the pairing of {name} failed. It stays paired, so `devlanes remote \
                     disconnect {name} --forget` can try again."
                ),
            ));
        }
        let mut answer = json!({"disconnected": [name], "forgotten": [name]});
        match forgot.synced {
            Some(Synced::Removed) => answer["removed_synced"] = json!([name]),
            Some(Synced::Kept(reason)) => {
                answer["kept_synced"] = json!([{"host": name, "reason": reason}]);
            }
            Some(Synced::Absent) | None => {}
        }
        tracing::info!(host = %name, "forgot a box paired peer to peer, as asked");
        Ok(answer)
    }

    /// Deletes what forgetting the pairing `pairing` of box `name` deletes,
    /// with the connect lock held and the box's link already closed: its
    /// `p2p` row in `remote_hosts`, its lane choices and that pairing's
    /// `p2p_boxes` row. For an `ephemeral` box it also deletes the folders
    /// synced from it, once both rows are gone. A failure is logged and
    /// stops nothing after it, but a box whose rows stay is not forgotten.
    pub(super) async fn forget_pairing(
        &self,
        name: &str,
        pairing: &super::PeerPairing,
        ephemeral: bool,
    ) -> Forgot {
        // `remote_hosts` first, so a daemon that stops halfway never
        // restores a box whose pairing is gone, and `p2p_boxes` last, so
        // what is left is a pairing `remote ls` lists and that can be
        // connected or forgotten again.
        let record = self
            .store
            .delete_remote_host(name.to_owned(), super::P2P.to_owned())
            .await;
        if let Err(error) = &record {
            tracing::warn!(%error, host = %name, "cannot forget the box's connection record");
        }
        self.forget_choices_of(name).await;
        let row = self
            .store
            .delete_p2p_pairing(name.to_owned(), pairing.key.clone(), pairing.paired_at)
            .await;
        if let Err(error) = &row {
            tracing::warn!(%error, host = %name, "cannot forget the pairing with the box");
        }
        lock(&self.remote.restore_errors).remove(name);
        let deleted = record.is_ok() && row.is_ok();
        // Folders of a box that is still paired stay with it.
        let synced = if ephemeral && deleted {
            Some(self.remove_synced(name, &pairing.key).await)
        } else {
            None
        };
        Forgot { deleted, synced }
    }

    /// Deletes `sync/<name>` under the devlanes home, where the syncs of the
    /// forgotten box `name`, key `key`, landed, unless another box could
    /// own it too. Such a box has the same name in any case: another box
    /// paired peer to peer, a box reached over SSH or through a command, or
    /// a `remote.boxes` entry. A file system that ignores case gives them
    /// one folder.
    async fn remove_synced(&self, name: &str, key: &str) -> Synced {
        match self.name_holder(name, key, false).await {
            Ok(None) => {}
            Ok(Some((holder, spelled))) => {
                tracing::info!(host = %name, other = %spelled, "kept the folders synced from a forgotten box: {} has the same name", holder.text());
                return Synced::Kept(KEPT_NAME_HELD);
            }
            Err(error) => {
                tracing::warn!(code = %error.code, host = %name, "kept the folders synced from a forgotten box: cannot tell whether another box shares them");
                return Synced::Kept(KEPT_NAME_HELD);
            }
        }
        let home = self.opts.home.clone();
        let dir = match super::sync_box_dir(&home, name) {
            Ok(dir) => dir,
            Err(error) => {
                tracing::warn!(host = %name, %error, "kept the folders synced from a forgotten box");
                return Synced::Kept(KEPT_REMOVAL_FAILED);
            }
        };
        let root = home.join("sync");
        let removed = tokio::task::spawn_blocking(move || {
            // A write that was already on a blocking thread when its sync
            // was aborted can still hold a file open, or recreate one.
            let mut result = remove_synced_folder(&root, &dir);
            for _ in 0..4 {
                if result.is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
                result = remove_synced_folder(&root, &dir);
            }
            result
        })
        .await;
        let error = match removed {
            Ok(Ok(true)) => return Synced::Removed,
            Ok(Ok(false)) => return Synced::Absent,
            Ok(Err(error)) => error,
            Err(error) => error.to_string(),
        };
        tracing::warn!(host = %name, %error, "cannot delete the folders synced from a forgotten box");
        Synced::Kept(KEPT_REMOVAL_FAILED)
    }

    /// `base`, or the first of `base-2` to `base-9` no other box here has,
    /// for the box with key `key`, with what holds `base` when a suffix was
    /// needed. When all are taken, `box_name_taken` with `taken_by` the
    /// holder of `base` itself, the name the box asked for. With `folders`,
    /// an existing `sync/<name>` holds a name too.
    async fn free_name(
        &self,
        base: &str,
        key: &str,
        folders: bool,
    ) -> Result<(String, Option<(Holder, String)>), RpcError> {
        let Some((holder, spelled)) = self.name_holder(base, key, folders).await? else {
            return Ok((base.to_owned(), None));
        };
        for candidate in (2..=9).map(|n| format!("{base}-{n}")) {
            if self.name_holder(&candidate, key, folders).await?.is_none() {
                return Ok((candidate, Some((holder, spelled))));
            }
        }
        let forget = if holder == Holder::Paired {
            format!(
                " If {spelled} was this box before its key changed, run `devlanes remote \
                 disconnect {spelled} --forget` first. A new pairing code then pairs it as \
                 {base}."
            )
        } else {
            String::new()
        };
        Err(name_taken(
            base,
            holder,
            true,
            format!(
                "this machine would keep the box as {base}, but {base} and {base}-2 to {base}-9 \
                 are all taken here. It kept no pairing, and the box used up the pairing code. \
                 Get a new pairing code with `devlanes daemon pair` on the box. Then run \
                 `devlanes remote connect <pairing-code> --name NAME` with a free name.{forget}"
            ),
        ))
    }

    /// What already has box name `name` here, in any case, other than the
    /// box with key `key`. That is another box paired peer to peer, a box
    /// reached over SSH or through a command, or an entry of `remote.boxes`
    /// in the user config. `None` when the name is free. Case is ignored
    /// because `Acme` and `acme` share a sync directory on a file system that
    /// ignores case.
    ///
    /// With the holder comes the name as it holds it, which may differ from
    /// `name` in case: a hint to forget it must name that spelling, since
    /// the forget looks the name up as stored.
    ///
    /// With `folders`, an existing `sync/<name>` holds the name too
    /// ([`Holder::Synced`]).
    async fn name_holder(
        &self,
        name: &str,
        key: &str,
        folders: bool,
    ) -> Result<Option<(Holder, String)>, RpcError> {
        let same = |other: &str| other.eq_ignore_ascii_case(name);
        let paired = self
            .store
            .p2p_boxes()
            .await
            .map_err(crate::registry::store_error)?;
        if let Some(paired) = paired
            .into_iter()
            .find(|paired| same(&paired.name) && paired.peer_key != key)
        {
            return Ok(Some((Holder::Paired, paired.name)));
        }
        let recorded = self
            .store
            .remote_hosts()
            .await
            .map_err(crate::registry::store_error)?
            .into_iter()
            .find(|host| same(&host.name) && host.transport != super::P2P)
            .map(|host| host.name);
        let live = || {
            lock(&self.remote.hosts)
                .iter()
                .find(|(other, conn)| same(other) && conn.kind != super::P2P)
                .map(|(other, _)| other.clone())
        };
        if let Some(spelled) = recorded.or_else(live) {
            return Ok(Some((Holder::Reached, spelled)));
        }
        if let Some(entry) = self.configured_box(name).await {
            return Ok(Some((Holder::Configured, entry)));
        }
        if folders && self.synced_dir_exists(name).await {
            return Ok(Some((Holder::Synced, name.to_owned())));
        }
        Ok(None)
    }

    /// Whether `sync/<name>` exists under the devlanes home, as a folder, a
    /// file or a link. A name that has no such path counts as having none.
    async fn synced_dir_exists(&self, name: &str) -> bool {
        let Ok(dir) = super::sync_box_dir(&self.opts.home, name) else {
            return false;
        };
        tokio::task::spawn_blocking(move || std::fs::symlink_metadata(dir).is_ok())
            .await
            .unwrap_or(true)
    }

    /// `sync/<name>` under the devlanes home, for a message.
    fn synced_dir_text(&self, name: &str) -> String {
        super::sync_box_dir(&self.opts.home, name)
            .map(|dir| dir.display().to_string())
            .unwrap_or_else(|_| format!("sync/{name}"))
    }

    /// The key of the `remote.boxes` entry in the user config named `name`
    /// in any case, as the config spells it. Read on a blocking thread,
    /// leniently, so a problem elsewhere in the file hides no entry.
    pub(super) async fn configured_box(&self, name: &str) -> Option<String> {
        let home = self.opts.home.clone();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || {
            let path = home.join("config.yaml");
            if !path.exists() {
                return None;
            }
            devlanes_config::load_user_lenient(&path)
                .0
                .remote
                .boxes
                .into_keys()
                .find(|entry| entry.eq_ignore_ascii_case(&name))
        })
        .await
        .ok()
        .flatten()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use devlanes_transport::{
        Admission, PeerId,
        memory::{MemoryPeers, MemoryTransport, memory_transport},
    };

    use super::*;

    /// The name a box gives itself becomes one `remote connect` takes back:
    /// no control characters, separators or option-like start, and short
    /// enough for a suffix.
    #[test]
    fn a_box_name_is_made_safe() {
        let long = "x".repeat(10_000);
        let rows = [
            ("Acme-Box_2", "acme-box_2"),
            ("acme.local", "acme-local"),
            ("--acme", "acme"),
            ("\u{1b}[31macme\n", "31macme"),
            ("büro", "b-ro"),
            ("../..", "box"),
            ("", "box"),
            ("DLP1-desk", "box-dlp1-desk"),
            (long.as_str(), &long[..61]),
        ];
        for (answered, expected) in rows {
            let name = derived_name(answered);
            assert_eq!(name, expected, "{answered:?}");
            assert!(valid_name(&format!("{name}-9")), "{name}");
        }
        // A given name is held to the same rules.
        for given in ["dlp1desk", "Dlp1", "-acme", "acme box", ""] {
            assert!(!valid_name(given), "{given:?}");
        }
    }

    /// A host that is a pairing code, most of one, one with a mistyped
    /// prefix, or longer than any name, is refused before `ssh` sees it;
    /// names that only start like one, and SSH destinations, go through.
    #[test]
    fn a_p2p_code_is_never_taken_for_a_host() {
        let cut = format!("DLP1{}", "a2b3".repeat(15));
        let whole = format!("dlp1{}", "example".repeat(20));
        let changed = format!("dlp1{}x{}", "a".repeat(60), "!".repeat(5));
        let long = format!("user@{}example.invalid", "host1.".repeat(45));
        let mistyped = format!("dpl1{}", "example".repeat(20));
        for host in [
            cut.as_str(),
            whole.as_str(),
            changed.as_str(),
            long.as_str(),
            mistyped.as_str(),
        ] {
            assert_eq!(
                p2p_code_as_host(host).map(|error| error.code),
                Some("bad_p2p_code".to_owned()),
                "{host}"
            );
        }
        let short = format!("dlp1{}", "a".repeat(59));
        for host in [
            "acme",
            "dlp1box",
            "user@acme.example.invalid",
            short.as_str(),
        ] {
            assert!(p2p_code_as_host(host).is_none(), "{host}");
        }
    }

    /// Lets every peer in, for both ALPNs.
    struct AdmitAll;

    impl Admission for AdmitAll {
        /// Always true.
        fn admit(&self, _: &PeerId, _: Alpn) -> bool {
            true
        }
    }

    /// How a test session ends.
    #[derive(Debug, Clone, Copy)]
    enum Ending {
        /// The session asked why the connection failed.
        AskedWhy,
        /// The session waited for the close.
        AwaitedClose,
        /// The session only closed its side, as after a failed ping write.
        ShutDown,
    }

    /// A box that refused this machine's key and stopped listening fails
    /// the next dial as refused, for good, whichever way the session saw
    /// the close; a box that only stopped listening is unreachable.
    #[tokio::test]
    async fn a_refusal_on_the_last_connection_refuses_the_next_dial() {
        let rows = [
            (Ending::AskedWhy, true, true),
            (Ending::AwaitedClose, true, true),
            (Ending::ShutDown, true, true),
            (Ending::ShutDown, false, false),
        ];
        for (ending, revoked, refused) in rows {
            let peers = MemoryPeers::new();
            let (listener, dialer) = (peers.endpoint(), peers.endpoint());
            listener
                .listen(Some(Arc::new(AdmitAll)))
                .await
                .expect("listen");
            let addr = listener.addr().await.expect("addr");
            let transport = PeerTransport::new(dialer.clone(), addr, false);
            let connection = transport.connect().await.expect("connect");
            if revoked {
                listener.close_peer(&dialer.id().await.expect("id"));
            }
            listener.listen(None).await.expect("stop listening");
            let closed = tokio::time::timeout(Duration::from_secs(5), async {
                match ending {
                    Ending::AskedWhy => {
                        connection.failure_within(Duration::from_secs(5)).await;
                    }
                    Ending::AwaitedClose => connection.closed().await,
                    // Polls the connection through a call that records
                    // nothing until it is gone, then only shuts it down.
                    Ending::ShutDown => {
                        if revoked {
                            while connection.open().await.is_ok() {
                                tokio::task::yield_now().await;
                            }
                        }
                        connection.shutdown();
                    }
                }
            })
            .await;
            assert!(closed.is_ok(), "{ending:?}: the connection never closed");
            let Err(error) = transport.connect().await else {
                panic!("{ending:?}: dialed a box that stopped listening");
            };
            let was_refused = matches!(error.downcast_ref(), Some(PeerError::Refused));
            assert_eq!(was_refused, refused, "{ending:?} {revoked}: {error}");
            assert_eq!(
                error.is_permanent(),
                refused,
                "{ending:?} {revoked}: {error}"
            );
        }
    }

    /// What a scripted dial does: connect for `None`, else fail with the
    /// error the function makes.
    type Outcome = Option<fn() -> TransportError>;

    /// A transport that answers each dial with the next queued outcome,
    /// and once they ran out as an unreachable box.
    struct Scripted {
        outcomes: Mutex<VecDeque<Outcome>>,
        memory: MemoryTransport,
    }

    #[async_trait]
    impl Transport for Scripted {
        /// The next outcome.
        async fn connect(&self) -> Result<BoxConnection, TransportError> {
            let outcome = lock(&self.outcomes)
                .pop_front()
                .unwrap_or(Some(unreachable));
            match outcome {
                Some(error) => Err(error()),
                None => self.memory.connect().await,
            }
        }
    }

    /// Dials `attempts` every 2 minutes, as the longest backoff does, until
    /// a dial ends the link or `limit` passed; how long that took, and the
    /// error that ended it.
    async fn dial_until_stopped(
        attempts: &PeerAttempts,
        limit: Duration,
    ) -> (Duration, Option<TransportError>) {
        let step = Duration::from_secs(2 * 60);
        let mut waited = Duration::ZERO;
        while waited <= limit {
            match attempts.connect().await {
                Err(error) if error.is_permanent() => return (waited, Some(error)),
                _ => {}
            }
            tokio::time::advance(step).await;
            waited += step;
        }
        (waited, None)
    }

    /// A dial that finds no listener.
    fn unreachable() -> TransportError {
        PeerError::Unreachable("no endpoint with that id is listening".into()).into()
    }

    /// A dial the box refused.
    fn refused() -> TransportError {
        PeerError::Refused.into()
    }

    /// What a dial in [`attempts_give_up_once_the_box_stayed_away_too_long`]
    /// ends in.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Ends {
        /// A connection.
        Connected,
        /// A failure that is retried.
        Retried,
        /// A failure that ends the link with this text, and whether it set
        /// `gave_up`.
        Stopped(&'static str, bool),
    }

    /// Failures stay transient until the window since the box was last
    /// reached is over, and the first one after it is permanent with the
    /// give-up text saying since when and sets `gave_up`. A restored link
    /// tries for at least `RESTORE_GRACE` of its own, so a machine that was
    /// off for a weekend connects to a box that is back and gives up only
    /// after the grace on one that is gone. A refused key is permanent at
    /// once and gives up nothing.
    #[tokio::test(start_paused = true)]
    async fn attempts_give_up_once_the_box_stayed_away_too_long() {
        let hour = Duration::from_secs(60 * 60);
        let second = Duration::from_secs(1);
        let weekend = 60 * hour;
        let connected = |away| {
            Some(Unreached {
                away,
                paired: false,
            })
        };
        let paired = |away| Some(Unreached { away, paired: true });
        let fails = Some(unreachable as fn() -> TransportError);
        type Row = (bool, Option<Unreached>, Duration, Outcome, Ends);
        let rows: [Row; 12] = [
            // (ephemeral, restored, then waited, dial, ends)
            (false, None, 23 * hour, fails, Ends::Retried),
            (
                false,
                None,
                24 * hour,
                fails,
                Ends::Stopped("for 24 hours", true),
            ),
            (
                true,
                None,
                hour,
                fails,
                Ends::Stopped(
                    "for an hour, so devlanes stopped trying and forgets this throwaway box",
                    true,
                ),
            ),
            (
                false,
                connected(23 * hour),
                hour - second,
                fails,
                Ends::Retried,
            ),
            (
                false,
                connected(23 * hour),
                hour,
                fails,
                Ends::Stopped("since it was last connected 24 hours ago", true),
            ),
            (
                false,
                connected(weekend),
                Duration::ZERO,
                None,
                Ends::Connected,
            ),
            (
                false,
                connected(weekend),
                Duration::ZERO,
                fails,
                Ends::Retried,
            ),
            (
                false,
                connected(weekend),
                RESTORE_GRACE - second,
                fails,
                Ends::Retried,
            ),
            (
                false,
                connected(weekend),
                RESTORE_GRACE,
                fails,
                Ends::Stopped("since it was last connected 2 days ago", true),
            ),
            (
                true,
                paired(2 * hour),
                RESTORE_GRACE - second,
                fails,
                Ends::Retried,
            ),
            (
                true,
                paired(2 * hour),
                RESTORE_GRACE,
                fails,
                Ends::Stopped(
                    "since it was paired 2 hours ago, so devlanes stopped trying and forgets",
                    true,
                ),
            ),
            (
                false,
                None,
                Duration::ZERO,
                Some(refused),
                Ends::Stopped("no longer accepts", false),
            ),
        ];
        let (memory, _listener) = memory_transport();
        for (ephemeral, restored, waited, dial, ends) in rows {
            let inner = Arc::new(Scripted {
                outcomes: Mutex::new(VecDeque::from([dial])),
                memory: memory.clone(),
            });
            let window = ephemeral.then_some(EPHEMERAL_RETRY_FOR);
            let attempts = PeerAttempts::new(inner, "acme", window, restored);
            tokio::time::advance(waited).await;
            let row = format!("{ephemeral} {restored:?} {waited:?}");
            let gave_up = || attempts.gave_up().load(Ordering::SeqCst);
            match (attempts.connect().await, ends) {
                (Ok(_), Ends::Connected) => assert!(!gave_up(), "{row}"),
                (Err(error), Ends::Retried) => {
                    assert!(!error.is_permanent() && !gave_up(), "{row}: {error}");
                }
                (Err(error), Ends::Stopped(text, stopped)) => {
                    assert!(error.is_permanent(), "{row}: {error}");
                    assert!(error.to_string().contains(text), "{row}: {error}");
                    assert_eq!(gave_up(), stopped, "{row}: {error}");
                }
                (Ok(_), _) => panic!("{row}: connected"),
                (Err(error), Ends::Connected) => panic!("{row}: {error}"),
            }
        }
    }

    /// "Last reached" is the later of the last connection and the pairing,
    /// and a stored time ahead of the clock counts as now.
    #[test]
    fn a_restored_box_counts_from_when_it_was_last_reached() {
        let hour = 60 * 60 * 1000;
        let now = 100 * hour;
        let rows = [
            // (last connected, paired at, away in hours, it was the pairing)
            (Some(now - 23 * hour), now - 30 * hour, 23, false),
            (None, now - 30 * hour, 30, true),
            (Some(now - 30 * hour), now - 2 * hour, 2, true),
            (Some(now + hour), now - 30 * hour, 0, false),
        ];
        for (last, paired_at, hours, paired) in rows {
            let unreached = Unreached::at(last, paired_at, now);
            let expected = Unreached {
                away: Duration::from_secs(hours * 60 * 60),
                paired,
            };
            assert_eq!(unreached, expected, "{last:?} {paired_at}");
        }
    }

    /// A connection moves the deadline: a box reached 23 hours into its
    /// window gets a full day from its first failure after that.
    #[tokio::test(start_paused = true)]
    async fn a_connection_restarts_the_window() {
        let hour = Duration::from_secs(60 * 60);
        let (memory, _listener) = memory_transport();
        let inner = Arc::new(Scripted {
            outcomes: Mutex::new(VecDeque::from([None])),
            memory,
        });
        let restored = Unreached {
            away: 23 * hour,
            paired: false,
        };
        let attempts = PeerAttempts::new(inner, "acme", None, Some(restored));
        assert!(attempts.connect().await.is_ok(), "the box answered");
        tokio::time::advance(2 * hour).await;
        let (after, error) = dial_until_stopped(&attempts, 25 * hour).await;
        let error = error.expect("the link stops");
        assert_eq!(after, 24 * hour, "{error}");
        assert!(error.to_string().contains("for 24 hours"), "{error}");
    }

    /// Hours without a dial, as across a sleep, give the link the grace
    /// from the next failed dial instead of ending it there, and the
    /// give-up after the grace still says at least the window passed.
    #[tokio::test(start_paused = true)]
    async fn a_gap_without_attempts_grants_the_grace() {
        let (memory, _listener) = memory_transport();
        let inner = Arc::new(Scripted {
            outcomes: Mutex::new(VecDeque::new()),
            memory,
        });
        let attempts = PeerAttempts::new(inner, "acme", Some(EPHEMERAL_RETRY_FOR), None);
        let first = attempts.connect().await.err().expect("unreachable");
        assert!(!first.is_permanent(), "{first}");
        tokio::time::advance(Duration::from_secs(3 * 60 * 60)).await;
        let (after, error) = dial_until_stopped(&attempts, 2 * RESTORE_GRACE).await;
        let error = error.expect("the link stops after the grace");
        assert_eq!(after, RESTORE_GRACE, "{error}");
        assert!(
            error
                .to_string()
                .contains("for an hour, so devlanes stopped trying and forgets"),
            "{error}"
        );
        assert!(attempts.gave_up().load(Ordering::SeqCst));
    }

    /// A configured window bounds an ephemeral box and its give-up text
    /// names it; one under the floor counts as the floor, and a restored
    /// link's share is taken from the configured window.
    #[tokio::test(start_paused = true)]
    async fn a_configured_window_bounds_an_ephemeral_box() {
        let minute = Duration::from_secs(60);
        let restored = Some(Unreached {
            away: 14 * minute,
            paired: false,
        });
        // (configured window, restored, when it gives up, text)
        let rows = [
            (20 * minute, None, 20 * minute, "for 20 minutes"),
            (5 * minute, None, MIN_EPHEMERAL_WINDOW, "for 10 minutes"),
            (
                44 * minute,
                restored,
                30 * minute,
                "since it was last connected 44 minutes ago",
            ),
        ];
        let (memory, _listener) = memory_transport();
        for (window, restored, after, text) in rows {
            let inner = Arc::new(Scripted {
                outcomes: Mutex::new(VecDeque::new()),
                memory: memory.clone(),
            });
            let attempts = PeerAttempts::new(inner, "acme", Some(window), restored);
            let (stopped, error) = dial_until_stopped(&attempts, 2 * window).await;
            let error = error.expect("the link stops");
            assert_eq!(stopped, after, "{window:?}: {error}");
            assert!(error.to_string().contains(text), "{window:?}: {error}");
            assert!(attempts.gave_up().load(Ordering::SeqCst), "{window:?}");
        }
    }

    /// A dial on an endpoint closed for shutdown neither fails nor counts
    /// against the box: it waits for the link to stop, even past the
    /// deadline, and gives nothing up. Without a shutdown, where this daemon
    /// never closes the endpoint but a close it did not start would, the
    /// same error is an ordinary failed attempt.
    #[tokio::test(start_paused = true)]
    async fn a_closed_endpoint_neither_fails_nor_gives_up() {
        let closed = || -> TransportError { PeerError::Closed.into() };
        let (memory, _listener) = memory_transport();
        // (the daemon is stopping, time since the link started)
        for (stopping, after) in [
            (true, 2 * EPHEMERAL_RETRY_FOR),
            (false, EPHEMERAL_RETRY_FOR / 2),
        ] {
            let inner = Arc::new(Scripted {
                outcomes: Mutex::new(VecDeque::from([Some(closed as fn() -> TransportError)])),
                memory: memory.clone(),
            });
            let shutdown = CancellationToken::new();
            if stopping {
                shutdown.cancel();
            }
            let attempts = PeerAttempts::new(inner, "acme", Some(EPHEMERAL_RETRY_FOR), None)
                .stops_with(shutdown);
            tokio::time::advance(after).await;
            let waited = tokio::time::timeout(Duration::from_secs(60), attempts.connect()).await;
            match waited {
                Err(_) => assert!(stopping, "a dial outside shutdown waited"),
                Ok(Err(error)) => {
                    assert!(!stopping, "the attempt ended during shutdown: {error}");
                    assert!(!error.is_permanent(), "{error}");
                }
                Ok(Ok(_)) => panic!("connected"),
            }
            assert!(!attempts.gave_up().load(Ordering::SeqCst), "{stopping}");
        }
    }

    /// `span` rounds down at its boundaries.
    #[test]
    fn spans_round_down_to_minutes_hours_and_days() {
        let minute = Duration::from_secs(60);
        let rows = [
            (59 * minute, "59 minutes"),
            (119 * minute, "an hour"),
            (47 * 60 * minute, "47 hours"),
        ];
        for (duration, text) in rows {
            assert_eq!(span(duration), text, "{duration:?}");
        }
    }

    /// Runs nothing: the engines below only hold boxes.
    struct NoUnits;

    #[async_trait]
    impl crate::integrations::UnitRunner for NoUnits {
        /// Refuses.
        async fn spawn(
            &self,
            _: devlanes_core::LaunchSpec,
        ) -> Result<Arc<dyn crate::integrations::ManagedUnit>, devlanes_core::Error> {
            Err(devlanes_core::Error::Unsupported("units".into()))
        }
    }

    /// A window for throwaway boxes that no test reaches. The paused clock
    /// moves on while the store answers on its own thread, so under load a
    /// one-hour window can end in the middle of a test. A link that gives
    /// up then forgets its box behind the test's back.
    const NO_GIVE_UP: Duration = Duration::from_secs(400 * 24 * 60 * 60);

    /// An engine in `home` whose throwaway boxes may stay away for
    /// `window`, dialing on a memory endpoint where no box listens, so
    /// every dial of a paired box is unreachable.
    async fn engine(home: &Path, window: Duration) -> crate::Engine {
        let mut opts = crate::EngineOptions::new(home, home.join("d.sock"));
        opts.watch = false;
        opts.ephemeral_window = window;
        let store = devlanes_state::Store::open(home.join("state.db"))
            .await
            .expect("store");
        let mut integ = crate::integrations::Integrations::with_runner(Arc::new(NoUnits));
        integ.peer = Some(MemoryPeers::new().endpoint());
        crate::Engine::new(opts, store, integ, CancellationToken::new())
    }

    /// Stores a pairing with box `name` (key `key` repeated to 64 digits), a
    /// `p2p` connection record and a lane choice for it, and a file synced
    /// from it; returns the pairing.
    async fn pair(
        inner: &Inner,
        name: &str,
        key: char,
        ephemeral: bool,
    ) -> super::super::PeerPairing {
        let paired = inner
            .store
            .add_p2p_box(P2pBox {
                name: name.into(),
                peer_key: key.to_string().repeat(64),
                relay_url: None,
                direct_addrs: Vec::new(),
                ephemeral,
                paired_at: 1_000,
                refused: false,
            })
            .await
            .expect("pairing");
        let record = devlanes_state::RemoteHost {
            name: name.into(),
            transport: super::super::P2P.into(),
            address: name.into(),
            daemon_version: None,
            last_connected: None,
            wanted: true,
        };
        inner
            .store
            .upsert_remote_host(record)
            .await
            .expect("record");
        let choice = devlanes_state::RemoteLaneChoice {
            lane: format!("{name}app@0"),
            host: name.into(),
            chosen_at: 1_000,
        };
        inner
            .store
            .set_remote_lane_choice(choice)
            .await
            .expect("choice");
        let synced = synced_file(inner, name);
        std::fs::create_dir_all(synced.parent().expect("parent")).expect("dirs");
        std::fs::write(&synced, "from the box").expect("file");
        super::super::PeerPairing {
            key: paired.peer_key,
            paired_at: paired.paired_at,
        }
    }

    /// Where a file synced from box `name` lands.
    fn synced_file(inner: &Inner, name: &str) -> std::path::PathBuf {
        inner
            .opts
            .home
            .join("sync")
            .join(name)
            .join("app/0/data/notes.txt")
    }

    /// Which of the pairing, the connection record and the lane choice of
    /// box `name` are still stored, and whether its synced file is.
    async fn kept(inner: &Inner, name: &str) -> [bool; 4] {
        let store = &inner.store;
        [
            store.p2p_box(name.into()).await.expect("boxes").is_some(),
            store
                .remote_hosts()
                .await
                .expect("hosts")
                .iter()
                .any(|host| host.name == name),
            store
                .remote_lane_choices()
                .await
                .expect("choices")
                .iter()
                .any(|choice| choice.host == name),
            synced_file(inner, name).exists(),
        ]
    }

    /// Opens a link to box `name` as `remote connect NAME` does.
    async fn connect(inner: &Arc<Inner>, name: &str) {
        let (session, _frames) = crate::Session::local(1);
        let _ = inner
            .connect_method(json!({"host": name, "background": true}), &session)
            .await;
        assert!(
            lock(&inner.remote.hosts).contains_key(name),
            "{name} has a link"
        );
    }

    /// An ephemeral box that stops answering is forgotten once the
    /// configured window passed, with its connection record, lane choices
    /// and synced folder, and the `failed` text says so. Another box keeps
    /// all of its own, and the name is free again.
    #[tokio::test(start_paused = true)]
    async fn a_throwaway_box_that_stays_away_is_forgotten() {
        let home = tempfile::tempdir().expect("home");
        let minute = Duration::from_secs(60);
        let engine = engine(home.path(), 20 * minute).await;
        let inner = engine.inner.clone();
        pair(&inner, "acme", 'e', true).await;
        pair(&inner, "other", 'f', false).await;
        let mut bus = engine.subscribe();
        let started = Instant::now();
        connect(&inner, "acme").await;
        let mut waited = Duration::ZERO;
        // The store answers on a thread of its own, and the paused clock
        // moves on while it does, so how late the loop sees the forget
        // depends on load. Only the lower bound is checked here. The
        // give-up text below shows the configured window was used.
        while kept(&inner, "acme").await != [false; 4] && waited < 6 * 60 * minute {
            tokio::time::sleep(minute).await;
            waited = started.elapsed();
        }
        assert_eq!(kept(&inner, "acme").await, [false; 4]);
        assert!(waited >= 20 * minute, "forgotten after {waited:?}");
        assert_eq!(kept(&inner, "other").await, [true; 4]);
        assert!(inner.opts.home.join("sync").is_dir(), "the sync root stays");
        assert!(!lock(&inner.remote.hosts).contains_key("acme"));
        let (mut text, mut last) = (None, None);
        loop {
            match bus.try_recv() {
                Ok(event) if event.event == devlanes_proto::remote::STATE_EVENT => {
                    if event.data["state"] == "failed" {
                        text = Some(event.data["error"].to_string());
                    }
                    if event.data["host"] == "acme" {
                        last = Some(event.data);
                    }
                }
                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        assert!(
            text.as_deref()
                .is_some_and(|text| text.contains("for 20 minutes")),
            "{text:?}"
        );
        let stopped =
            json!({"host": "acme", "state": "stopped", "forgotten": true, "removed_synced": true});
        assert_eq!(last, Some(stopped));
        let holder = inner.name_holder("acme", &"a".repeat(64), true).await;
        assert_eq!(holder.expect("holder"), None, "the name is free");
    }

    /// A forget waiting for the connect lock while the box is paired again
    /// leaves the new pairing and everything of the box alone, as does one
    /// for a link that a newer one replaced, and one during shutdown.
    #[tokio::test(start_paused = true)]
    async fn a_forget_spares_a_box_paired_again_or_relinked() {
        let home = tempfile::tempdir().expect("home");
        let engine = engine(home.path(), NO_GIVE_UP).await;
        let inner = engine.inner.clone();
        let first = pair(&inner, "acme", 'e', true).await;

        let held = inner.remote.connecting.lock().await;
        let queued = tokio::spawn({
            let (inner, first) = (inner.clone(), first.clone());
            async move { inner.forget_peer_box("acme", 0, &first).await }
        });
        tokio::task::yield_now().await;
        let mut again = inner
            .store
            .p2p_box("acme".into())
            .await
            .expect("row")
            .expect("paired");
        again.paired_at = first.paired_at + 1;
        inner.store.add_p2p_box(again).await.expect("paired again");
        drop(held);
        queued.await.expect("forget");
        assert_eq!(kept(&inner, "acme").await, [true; 4], "paired again");

        // Another box took the name, paired at the same moment.
        let again = inner
            .store
            .p2p_box("acme".into())
            .await
            .expect("row")
            .expect("paired");
        let deleted = inner
            .store
            .delete_p2p_pairing("acme".into(), again.peer_key.clone(), again.paired_at)
            .await;
        deleted.expect("unpaired");
        let other = P2pBox {
            peer_key: "f".repeat(64),
            paired_at: first.paired_at,
            ..again
        };
        inner.store.add_p2p_box(other).await.expect("another box");
        inner.forget_peer_box("acme", 0, &first).await;
        assert_eq!(kept(&inner, "acme").await, [true; 4], "another key");
        let other = inner
            .store
            .p2p_box("acme".into())
            .await
            .expect("row")
            .expect("paired");
        let deleted = inner
            .store
            .delete_p2p_pairing("acme".into(), other.peer_key, other.paired_at)
            .await;
        deleted.expect("unpaired");
        pair(&inner, "acme", 'e', true).await;

        // An ordinary pairing from here, so the link has no forget of its
        // own that could race the calls below.
        let current = pair(&inner, "acme", 'e', false).await;
        connect(&inner, "acme").await;
        let serial = lock(&inner.remote.hosts)["acme"].serial;
        inner.forget_peer_box("acme", serial + 1, &current).await;
        assert_eq!(kept(&inner, "acme").await, [true; 4], "a newer link");
        assert!(lock(&inner.remote.hosts).contains_key("acme"));

        inner.shutdown.cancel();
        inner.forget_peer_box("acme", serial, &current).await;
        assert_eq!(kept(&inner, "acme").await, [true; 4], "shutdown");
    }

    /// `disconnect` forgets a throwaway box, linked, listed or unwanted. It
    /// deletes the box's synced folder unless a `remote.boxes` entry of the
    /// same name in another case could own it. The answer gives the reason
    /// for a kept folder. An ordinary box keeps all.
    #[tokio::test(start_paused = true)]
    async fn disconnecting_a_throwaway_box_forgets_it() {
        let home = tempfile::tempdir().expect("home");
        std::fs::write(
            home.path().join("config.yaml"),
            "remote:\n  boxes:\n    Shared:\n      command: [devlanes-no-such-program]\n",
        )
        .expect("config");
        let engine = engine(home.path(), NO_GIVE_UP).await;
        let inner = engine.inner.clone();
        // (name, key, ephemeral, linked, wanted, what stays: pairing,
        // record, choice, file)
        let rows = [
            ("temp", 'a', true, true, true, [false, false, false, false]),
            (
                "listed",
                'b',
                true,
                false,
                true,
                [false, false, false, false],
            ),
            (
                "unwanted",
                'f',
                true,
                false,
                false,
                [false, false, false, false],
            ),
            (
                "shared",
                'c',
                true,
                false,
                true,
                [false, false, false, true],
            ),
            ("kept", 'd', false, true, true, [true, true, false, true]),
        ];
        for (name, key, ephemeral, linked, wanted, stays) in rows {
            pair(&inner, name, key, ephemeral).await;
            if linked {
                connect(&inner, name).await;
            }
            if !wanted {
                let unwanted = inner.store.set_remote_host_wanted(name.into(), false).await;
                unwanted.expect("unwanted");
            }
            let listed = inner.host_list().await.expect("remote ls");
            let item = listed["items"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["host"] == name))
                .cloned()
                .unwrap_or_default();
            assert_eq!(item["ephemeral"] == true, ephemeral, "{name}: {item}");
            let answer = inner
                .disconnect_method(json!({"host": name}))
                .await
                .expect("disconnect");
            let named = |when: bool| when.then(|| json!([name]));
            assert_eq!(
                answer.get("forgotten").cloned(),
                named(ephemeral),
                "{answer}"
            );
            let removed = answer.get("removed_synced").cloned();
            assert_eq!(removed, named(ephemeral && !stays[3]), "{answer}");
            let held =
                (ephemeral && stays[3]).then(|| json!([{"host": name, "reason": "name_held"}]));
            assert_eq!(answer.get("kept_synced").cloned(), held, "{answer}");
            assert_eq!(kept(&inner, name).await, stays, "{name}");
        }
        // Without a name, every box: a linked throwaway one is forgotten, and
        // its last event says so. An ordinary one only stops.
        pair(&inner, "every", 'e', true).await;
        connect(&inner, "every").await;
        pair(&inner, "plain", '9', false).await;
        connect(&inner, "plain").await;
        let mut bus = engine.subscribe();
        let answer = inner
            .disconnect_method(json!({}))
            .await
            .expect("disconnect all");
        assert_eq!(answer["forgotten"], json!(["every"]), "{answer}");
        assert_eq!(kept(&inner, "every").await, [false; 4]);
        let mut last = std::collections::BTreeMap::new();
        while let Ok(event) = bus.try_recv() {
            if event.event == devlanes_proto::remote::STATE_EVENT {
                last.insert(event.data["host"].to_string(), event.data);
            }
        }
        let every =
            json!({"host": "every", "state": "stopped", "forgotten": true, "removed_synced": true});
        assert_eq!(last.get("\"every\""), Some(&every));
        let plain = json!({"host": "plain", "state": "stopped"});
        assert_eq!(last.get("\"plain\""), Some(&plain));
    }

    /// `disconnect --forget` whose store delete fails answers the error,
    /// keeps the throwaway box's folders and announces a plain `stopped`,
    /// never `forgotten`, since the pairing is still listed.
    #[tokio::test]
    async fn a_failed_forget_is_not_announced_as_forgotten() {
        use diesel::{Connection, RunQueryDsl};
        let home = tempfile::tempdir().expect("home");
        let engine = engine(home.path(), NO_GIVE_UP).await;
        let inner = engine.inner.clone();
        pair(&inner, "acme", 'e', true).await;
        let db = home.path().join("state.db");
        let mut c = diesel::SqliteConnection::establish(db.to_str().expect("path")).expect("db");
        diesel::sql_query(
            "CREATE TRIGGER keep_p2p_boxes BEFORE DELETE ON p2p_boxes \
             BEGIN SELECT RAISE(ABORT, 'kept for the test'); END",
        )
        .execute(&mut c)
        .expect("trigger");
        drop(c);
        let mut bus = engine.subscribe();
        let failed = inner
            .disconnect_method(json!({"host": "acme", "forget": true}))
            .await
            .expect_err("the delete fails");
        assert_eq!(failed.code, "state_error", "{failed:?}");
        // Still paired, with the folders synced from it.
        let [paired, _, _, folder] = kept(&inner, "acme").await;
        assert!(paired && folder);
        let mut states = Vec::new();
        loop {
            match bus.try_recv() {
                Ok(event) if event.event == devlanes_proto::remote::STATE_EVENT => {
                    states.push(event.data);
                }
                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        assert_eq!(states, [json!({"host": "acme", "state": "stopped"})]);
    }

    /// `connect` with `once` to a throwaway box paired peer to peer that is
    /// unreachable fails with the dial's error. The failure forgets nothing.
    /// A plain `connect` then opens a link that keeps retrying.
    #[tokio::test(start_paused = true)]
    async fn a_failed_attempt_by_hand_forgets_nothing() {
        let home = tempfile::tempdir().expect("home");
        let engine = engine(home.path(), NO_GIVE_UP).await;
        let inner = engine.inner.clone();
        pair(&inner, "acme", 'e', true).await;
        let (session, _frames) = crate::Session::local(1);
        let failed = inner
            .connect_method(
                json!({"host": "acme", "background": true, "once": true}),
                &session,
            )
            .await
            .expect_err("the box is unreachable");
        assert_eq!(failed.code, "remote_failed", "{failed:?}");
        let message = failed.data["message"].as_str().unwrap_or_default();
        assert!(message.contains("not reachable"), "{failed:?}");
        // The clock is paused, so it moves only once every task is idle: a
        // forget the failure started has finished by the time this returns.
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(kept(&inner, "acme").await, [true; 4]);

        let retrying = inner
            .connect_method(json!({"host": "acme", "background": true}), &session)
            .await
            .expect("a plain connect");
        assert_eq!(retrying["state"], "reconnecting", "{retrying}");
    }

    /// A new throwaway pairing does not take a name whose `sync/<name>`
    /// exists, as left by an earlier box or by a deletion that failed: a
    /// derived name moves on, and a given name is refused. A box paired
    /// before keeps its name and folder, and an ordinary pairing ignores
    /// folders.
    #[tokio::test]
    async fn a_throwaway_pairing_leaves_an_earlier_folder_alone() {
        // A home whose path holds ". ", which would end a sentence in the
        // message: `folder` carries the path whole.
        let home = tempfile::Builder::new()
            .prefix("j. doe")
            .tempdir()
            .expect("home");
        let engine = engine(home.path(), NO_GIVE_UP).await;
        let inner = engine.inner.clone();
        let id = MemoryPeers::new().endpoint().id().await.expect("id");
        let addr = PeerAddr {
            id,
            relay: None,
            direct: Vec::new(),
        };
        pair(&inner, "old", 'b', true).await;
        // A deletion that failed halfway leaves part of a folder.
        std::fs::create_dir_all(home.path().join("sync/acme/app")).expect("leftover");
        // (key, throwaway, given name, name kept or error code)
        let rows = [
            ('c', true, None, Ok("acme-2")),
            ('d', true, Some("acme"), Err("box_name_taken")),
            ('b', true, Some("old"), Ok("old")),
            ('e', false, None, Ok("acme")),
        ];
        for (key, throwaway, given, expected) in rows {
            let key = key.to_string().repeat(64);
            let given = given.map(str::to_owned);
            let kept = inner
                .clone()
                .keep_pairing(key, addr.clone(), throwaway, given, "acme".into())
                .await
                .map(|paired| paired.name);
            match (kept, expected) {
                (Ok(name), Ok(expected)) => assert_eq!(name, expected),
                (Err(error), Err(code)) => {
                    assert_eq!(error.code, code, "{error:?}");
                    assert_eq!(error.data["taken_by"], "synced_folder", "{error:?}");
                    let message = error.data["message"].as_str().unwrap_or_default();
                    let folder = home.path().join("sync").join("acme").display().to_string();
                    assert!(folder.contains(". "), "{folder}");
                    assert_eq!(error.data["folder"], folder.as_str(), "{error:?}");
                    assert!(message.contains(&folder), "{message}");
                }
                (kept, expected) => panic!("{kept:?} where {expected:?} was due"),
            }
        }
        assert!(
            synced_file(&inner, "old").exists(),
            "a re-pair keeps its folder"
        );
    }

    /// The folder of a forgotten box goes only when it is a plain folder
    /// directly in the sync root: a link or junction to elsewhere, the root
    /// itself and a name that climbs out are refused, and what they point
    /// at stays.
    #[test]
    fn only_a_plain_folder_in_the_sync_root_is_removed() {
        let home = tempfile::tempdir().expect("home");
        let root = home.path().join("sync");
        let outside = home.path().join("outside");
        std::fs::create_dir_all(root.join("acme/app")).expect("box folder");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::write(outside.join("keep.txt"), "mine").expect("file");
        link_folder(&outside, &root.join("linked"));

        assert_eq!(remove_synced_folder(&root, &root.join("acme")), Ok(true));
        assert!(!root.join("acme").exists() && root.is_dir());
        assert_eq!(remove_synced_folder(&root, &root.join("gone")), Ok(false));
        for refused in [root.join("linked"), root.clone(), home.path().to_owned()] {
            assert!(
                remove_synced_folder(&root, &refused).is_err(),
                "{}",
                refused.display()
            );
        }
        assert!(outside.join("keep.txt").exists() && root.join("linked").exists());
        assert!(super::super::sync_box_dir(home.path(), "..").is_err());
    }

    /// Makes `link` a symbolic link to the folder `target`, a junction on
    /// Windows, which needs no privilege.
    fn link_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("symlink");
        #[cfg(windows)]
        {
            let cmd = devlanes_sys_windows::file::system_directory()
                .expect("system directory")
                .join("cmd.exe");
            let status = std::process::Command::new(cmd)
                .args(["/d", "/c", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .status()
                .expect("mklink");
            assert!(status.success(), "mklink");
        }
    }
}
