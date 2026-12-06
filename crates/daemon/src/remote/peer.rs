//! Box side of peer-to-peer connections: clients that paired with a pairing
//! code (`remote.pair` with `p2p_code`) and the endpoint that serves them.
//!
//! The endpoint's [`Admission`] decides in the handshake, before any
//! stream: a session ([`Alpn::Tunnel`]) only from a key pinned in
//! `p2p_clients`, a pairing connection ([`Alpn::Pair`]) from any key while
//! a pairing code is valid. Wrong secrets pause nothing. A pairing
//! connection gets one bounded request and one answer
//! ([`answer_pairing`]). Only a key the box pinned reaches
//! [`devlanes_transport::serve`], and there [`PeerGate`] serves it only
//! under the client id it paired with.
//!
//! The box listens while it has a client paired peer to peer or a pairing
//! code is valid, and never binds the endpoint otherwise. The rule is
//! checked when the daemon starts, when a pairing code is minted or used,
//! when a client is revoked, and when the last pairing code expires.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use devlanes_proto::remote::{CLIENT_ID_PREFIX, RemoteClient, is_random_id};
use devlanes_state::{P2pClient, Store};
use devlanes_transport::{
    Admission, Alpn, BoxError, BoxInfo, BoxServerConnection, ClientInfo, PairAnswer, PairDesk,
    PairRequest, PairingCheck, PairingClaim, PairingGate, PairingReason, PeerEndpoint, PeerError,
    PeerId, PeerIncoming, ServeOptions, Timing, answer_pairing,
};
use serde_json::{Value, json};
use tokio::{
    sync::Semaphore,
    task::{AbortHandle, JoinHandle},
};

use super::{
    feed::clean,
    identity, now_ms,
    pairing::{self, Codes},
};
use crate::{engine::Inner, integrations::BoxServing, model::lock};

/// Pairing connections answered at once. Any key may open one while a
/// pairing code is valid, so more are dropped at once instead of queued.
const PAIRING_SLOTS: usize = 4;

/// How long a pairing may take before its pairing code is used up. It
/// covers reading the user config, the first handshake label, which may run
/// `loginctl`, and waiting for a change of the listening rule or a bind.
/// Past it the client is refused and the pairing code stays valid.
const DECIDE_WAIT: Duration = Duration::from_secs(3);

/// Wrong secrets logged one line each per [`WRONG_SECRET_WINDOW`]; the rest
/// are counted.
const LOGGED_WRONG_SECRETS: u32 = 3;
/// The window [`LOGGED_WRONG_SECRETS`] counts in.
const WRONG_SECRET_WINDOW: Duration = Duration::from_secs(10 * 60);

/// What a client is told for a wrong, expired or used secret. It does not
/// tell them apart, so a guesser learns nothing from it.
const WRONG_P2P_CODE: &str = "the pairing code is wrong, expired or already used. Get a new one \
                              with `devlanes daemon pair` on the box";

/// What a client is told when its request has no usable client id.
const NO_CLIENT_ID: &str =
    "this machine sent no valid client id; update devlanes here and try again";

/// What a client is told when the box took too long before using the
/// pairing code.
const BUSY: &str = "the box took too long to answer; try again with the same pairing code";

/// What a client is told when the box used the pairing code but could not
/// store the pairing.
const STORE_FAILED: &str = "the box could not store the pairing; get a new pairing code with \
                            `devlanes daemon pair` on the box and try again";

/// How long `devlanes doctor --p2p` takes at most. With two relays or more
/// the bind and the first check of the network get all but
/// [`PORT_CHECK_WAIT`] of it (the relay wait of the bind is 5 s), and the
/// comparison of the relays' views of the ports gets the rest; with fewer,
/// the first check gets all of it.
const P2P_CHECK_WAIT: Duration = Duration::from_secs(10);

/// The most the port comparison of `devlanes doctor --p2p` may take: a
/// relay that does not answer gives up after it, as iroh's own probes do
/// after 3 s, and the others answer meanwhile.
const PORT_CHECK_WAIT: Duration = Duration::from_secs(3);

/// A backstop past [`PORT_CHECK_WAIT`], which the endpoint keeps itself.
const PORT_CHECK_SLACK: Duration = Duration::from_millis(200);

/// How often `devlanes doctor --p2p` looks whether the check finished.
const P2P_CHECK_POLL: Duration = Duration::from_millis(100);

/// Most bytes of a failed listen's error that `devlanes doctor` shows.
const LISTEN_ERROR_LIMIT: usize = 300;

/// `text` cut to at most `limit` bytes on a character boundary, with `...`
/// when something was cut.
fn cut(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// `text` with every IP address and socket address in it, such as a port a
/// failed bind names, replaced by `[address]`. Runs of characters that can
/// be part of an address are tested one by one, so an address inside a
/// URL, after `=`, in parentheses or in a printed list is found too.
fn without_addresses(text: &str) -> String {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '[' | ']' | '%');
    let mut shown = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, shown: &mut String| {
        shown.push_str(&masked(run));
        run.clear();
    };
    for c in text.chars() {
        if part(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut shown);
            shown.push(c);
        }
    }
    flush(&mut run, &mut shown);
    shown
}

/// `run` as [`without_addresses`] shows it: `[address]` for the address in
/// it, keeping a bracket that opens or closes a list around it and the
/// punctuation after it.
fn masked(run: &str) -> String {
    let (open, rest) = match run.strip_prefix('[') {
        Some(rest) if !rest.contains(']') => ("[", rest),
        _ => ("", run),
    };
    let (rest, close) = match rest.strip_suffix(']') {
        Some(inner) if !inner.contains('[') => (inner, "]"),
        _ => (rest, ""),
    };
    let core = rest.trim_end_matches(['.', ':']);
    if is_address(core) {
        format!("{open}[address]{}{close}", &rest[core.len()..])
    } else {
        run.to_owned()
    }
}

/// Whether `text` is an IP address or a socket address, with or without
/// brackets and an IPv6 zone such as `%eth0`.
fn is_address(text: &str) -> bool {
    if text.parse::<std::net::SocketAddr>().is_ok() {
        return true;
    }
    let host = match text.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => text,
    };
    let host = host.split('%').next().unwrap_or(host);
    let host = match host.rsplit_once(':') {
        Some((ip, port))
            if ip.parse::<std::net::Ipv4Addr>().is_ok() && port.parse::<u16>().is_ok() =>
        {
            ip
        }
        _ => host,
    };
    host.parse::<std::net::IpAddr>().is_ok()
}

/// Least time between two lines about pairing connections dropped for
/// lack of a free slot.
const BUSY_LOG_EVERY: Duration = Duration::from_secs(60);

/// Counts pairing connections dropped for lack of a free slot between two
/// log lines.
#[derive(Default)]
struct BusyLog {
    /// When the last line was written.
    logged: Option<Instant>,
    /// Connections dropped since then.
    dropped: u32,
}

impl BusyLog {
    /// Counts one dropped connection at `now`; how many to report when a
    /// line is due. Drops counted since the last line are reported by the
    /// next drop after the minute, so a pending count is never written if
    /// no further drop arrives.
    fn note(&mut self, now: Instant) -> Option<u32> {
        self.dropped = self.dropped.saturating_add(1);
        let due = self
            .logged
            .is_none_or(|at| now.saturating_duration_since(at) >= BUSY_LOG_EVERY);
        if !due {
            return None;
        }
        self.logged = Some(now);
        Some(std::mem::take(&mut self.dropped))
    }
}

/// The warning when the clients paired peer to peer cannot be read at start.
pub(super) const LOAD_FAILED_LOG: &str = "cannot read the clients paired peer to peer, so until \
     the daemon restarts this machine hands out no pairing code and does not listen for those \
     clients, who see it as unreachable and keep trying, and it keeps the ports its listener used. \
     Run `devlanes daemon restart` once the state database is readable";

/// What `remote.pair` with `p2p_code` answers in that state.
pub(super) const LOAD_FAILED_P2P_CODE: &str = "this machine cannot read the clients paired with it \
     peer to peer, so it hands out no pairing code; run `devlanes daemon restart` once the state \
     database is readable";

/// Marks the startup load done when dropped, however the task ends.
struct MarkLoaded<'a>(&'a tokio::sync::watch::Sender<bool>);

impl Drop for MarkLoaded<'_> {
    /// Lets waiting requests for a pairing code go on.
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

/// How [`Inner::note_wrong_secret`] logs one wrong secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Logged {
    /// On a line of its own.
    Each,
    /// On a line of its own that says the next ones are counted.
    Last,
    /// Only counted.
    Counted,
}

/// Counts wrong secrets per window, so they cannot fill the log.
#[derive(Default)]
struct WrongSecrets {
    /// When the current window began.
    since: Option<Instant>,
    /// Wrong secrets in it.
    seen: u32,
}

impl WrongSecrets {
    /// Counts one wrong secret at `now`: how to log it, and how many the
    /// window that just ended counted without logging.
    fn note(&mut self, now: Instant) -> (Logged, u32) {
        let mut quiet = 0;
        if self
            .since
            .is_none_or(|since| now.saturating_duration_since(since) >= WRONG_SECRET_WINDOW)
        {
            quiet = self.seen.saturating_sub(LOGGED_WRONG_SECRETS);
            self.since = Some(now);
            self.seen = 0;
        }
        self.seen = self.seen.saturating_add(1);
        let logged = match self.seen.cmp(&LOGGED_WRONG_SECRETS) {
            std::cmp::Ordering::Less => Logged::Each,
            std::cmp::Ordering::Equal => Logged::Last,
            std::cmp::Ordering::Greater => Logged::Counted,
        };
        (logged, quiet)
    }
}

/// Pinned keys and the client id each was paired under.
type Pinned = Arc<Mutex<HashMap<PeerId, String>>>;

/// Tasks answering peers, by serial: what they are for and how to end them.
type PeerTasks = Arc<Mutex<BTreeMap<u64, (PeerId, Alpn, AbortHandle)>>>;

/// The box's peer-to-peer state, part of [`super::Remotes`].
pub(crate) struct PeerState {
    pinned: Pinned,
    /// Whether the endpoint listens, which keeps the daemon from exiting idle.
    listening: AtomicBool,
    /// Set when reading `p2p_clients` at start failed: clients may be paired
    /// that `pinned` does not know, so no pairing code is handed out, the endpoint
    /// does not listen, and its kept ports are never removed until the
    /// daemon restarts.
    load_failed: AtomicBool,
    /// Why the last `listen(Some)` failed, for `devlanes doctor`; cleared
    /// once the rule is applied without that failure. Nothing retries a
    /// failed listen until a pairing code, a revoke, a reset or a restart.
    listen_error: Mutex<Option<String>>,
    /// Becomes true once the startup load filled `pinned` or failed, so a
    /// pairing code minted right after a start waits for it.
    loaded: tokio::sync::watch::Sender<bool>,
    /// Held while the listening rule is applied and while the pinned keys
    /// change, so a change and the listening state it implies are applied
    /// in the order they happened.
    rule: tokio::sync::Mutex<()>,
    /// The accept loop, started the first time the endpoint listens.
    accept: Mutex<Option<JoinHandle<()>>>,
    /// Loads the pinned keys at daemon start; awaited on shutdown, since it
    /// reads the store.
    load: Mutex<Option<JoinHandle<()>>>,
    /// When the last valid pairing code expires, and the timer that applies
    /// the listening rule then.
    expiry: Mutex<Option<(Instant, JoinHandle<()>)>>,
    tasks: PeerTasks,
    next_task: AtomicU64,
    pairing_slots: Arc<Semaphore>,
    wrong_secrets: Mutex<WrongSecrets>,
    busy: Mutex<BusyLog>,
}

impl Default for PeerState {
    /// Nothing pinned, not listening, [`PAIRING_SLOTS`] free.
    fn default() -> Self {
        Self {
            pinned: Pinned::default(),
            listening: AtomicBool::new(false),
            load_failed: AtomicBool::new(false),
            listen_error: Mutex::new(None),
            loaded: tokio::sync::watch::Sender::new(false),
            rule: tokio::sync::Mutex::new(()),
            accept: Mutex::new(None),
            load: Mutex::new(None),
            expiry: Mutex::new(None),
            tasks: PeerTasks::default(),
            next_task: AtomicU64::new(0),
            pairing_slots: Arc::new(Semaphore::new(PAIRING_SLOTS)),
            wrong_secrets: Mutex::default(),
            busy: Mutex::default(),
        }
    }
}

impl PeerState {
    /// Whether the endpoint listens for peers.
    pub(super) fn is_listening(&self) -> bool {
        self.listening.load(Ordering::SeqCst)
    }

    /// After `daemon reset-state` emptied `p2p_clients`: no client can be
    /// paired that `pinned` misses, so a failed load no longer stops pairing
    /// codes or holds the ports.
    pub(super) fn forget_failed_load(&self) {
        self.load_failed.store(false, Ordering::SeqCst);
    }

    /// Waits until the startup load is done, then says whether it failed.
    /// A pairing code waits for it: listening before the paired keys are pinned
    /// would refuse those clients in the handshake, which they take as
    /// permanent.
    pub(super) async fn load_failed(&self) -> bool {
        let mut loaded = self.loaded.subscribe();
        let _ = loaded.wait_for(|loaded| *loaded).await;
        self.load_failed.load(Ordering::SeqCst)
    }
}

/// The listening rule: a box listens while a client paired peer to peer may
/// dial it (`pinned`) or a pairing code is valid (`p2p_codes_until`), and
/// never otherwise. A box nobody pairs with peer to peer opens no socket.
fn should_listen(pinned: bool, p2p_codes_until: Option<Instant>) -> bool {
    pinned || p2p_codes_until.is_some()
}

/// Who the endpoint lets in, read on its accept path. Only memory is read,
/// under locks the daemon never holds across an await.
struct PeerAdmission {
    pinned: Pinned,
    codes: Arc<Mutex<Codes>>,
}

impl Admission for PeerAdmission {
    /// A session from a pinned key. A pairing connection from any key while
    /// a pairing code is valid, also while wrong short codes pause them.
    fn admit(&self, peer: &PeerId, alpn: Alpn) -> bool {
        match alpn {
            Alpn::Tunnel => lock(&self.pinned).contains_key(peer),
            Alpn::Pair => lock(&self.codes).takes_p2p_codes(Instant::now()),
        }
    }
}

/// The pairing gate of a session with a pinned key: it serves the client
/// only under the client id the key was paired with, so a paired machine
/// cannot appear as another client in `daemon clients` or a revoke. The
/// pinned set is read when the session starts, so a key revoked since its
/// handshake is refused too.
struct PeerGate {
    pinned: Pinned,
    peer: PeerId,
    store: Store,
}

#[async_trait]
impl PairingGate for PeerGate {
    /// Allowed for the pinned client id, which records the session; else
    /// [`PairingReason::Invalid`], which a client paired peer to peer shows
    /// as needing a new pairing code.
    async fn check(&self, client: &ClientInfo, _: Option<&str>) -> Result<PairingCheck, BoxError> {
        let expected = lock(&self.pinned).get(&self.peer).cloned();
        if expected.as_deref() != Some(client.id.as_str()) {
            tracing::warn!(
                peer = %self.peer.short(), client_id = %clean(&client.id),
                "refused a session whose client id is not the one its key paired with"
            );
            return Ok(PairingCheck::Required(PairingReason::Invalid));
        }
        let at = i64::try_from(now_ms()).unwrap_or(i64::MAX);
        let touched = self
            .store
            .touch_p2p_client(self.peer.to_string(), clean(&client.name), at)
            .await;
        if let Err(error) = touched {
            tracing::warn!(%error, peer = %self.peer.short(), "cannot record when a client was last seen");
        }
        Ok(PairingCheck::Allowed)
    }

    /// Refused: a client paired peer to peer pairs again with a new pairing
    /// code, never with a short code over its session.
    async fn claim(&self, _: &ClientInfo, _: &str) -> Result<PairingClaim, BoxError> {
        Ok(PairingClaim::Refused {
            message: "this machine pairs with the box peer to peer; get a new pairing code with \
                      `devlanes daemon pair` on the box"
                .into(),
            retry_after: None,
        })
    }
}

/// Answers one pairing connection from `peer`.
struct Desk {
    engine: Arc<Inner>,
    peer: PeerId,
}

#[async_trait]
impl PairDesk for Desk {
    /// [`Inner::decide_pairing`] for this connection's key.
    async fn decide(&self, request: &PairRequest) -> PairAnswer {
        self.engine.decide_pairing(self.peer, request).await
    }
}

/// A refusal with `message`.
fn refused(message: &str, retry_after_ms: Option<u64>) -> PairAnswer {
    PairAnswer::Refused {
        message: message.to_owned(),
        retry_after_ms,
    }
}

/// Why connections are refused, in the words `devlanes tunnel --stdio`
/// uses for the same setting (`connections_refusal` in `bins/devlanes`), so
/// a client shows the same reason over either transport.
fn connections_refusal(invalid: bool) -> &'static str {
    if invalid {
        "the box does not accept connections because the remote settings in its user config \
         are invalid. Run devlanes doctor on the box to see them"
    } else {
        "the box does not accept connections. Set remote.allow_connections to true there"
    }
}

/// `serving`'s handshake label, read on a blocking thread since reading it
/// may run a program.
async fn label_of(serving: Arc<dyn BoxServing>) -> String {
    tokio::task::spawn_blocking(move || serving.label())
        .await
        .unwrap_or_else(|_| format!("devlanes {}", devlanes_version::VERSION))
}

/// Forgets a finished task in [`PeerState::tasks`], however it ends.
struct TaskGuard {
    tasks: PeerTasks,
    serial: u64,
}

impl Drop for TaskGuard {
    /// Removes the task's entry.
    fn drop(&mut self) {
        lock(&self.tasks).remove(&self.serial);
    }
}

impl Inner {
    /// The endpoint and the services it serves with; `None` unless the
    /// composition root wired both.
    fn peer_wiring(&self) -> Option<(Arc<dyn PeerEndpoint>, Arc<dyn BoxServing>)> {
        Some((self.integ.peer.clone()?, self.integ.box_serving.clone()?))
    }

    /// At daemon start: loads the keys of the clients paired peer to peer,
    /// listens when there are any, and otherwise forgets the ports an
    /// earlier listener kept ([`Inner::forget_leftover_ports`]). In the
    /// background, so startup does not wait. A request that mints a pairing
    /// code meanwhile applies the same rule.
    pub(crate) fn start_peer_listener(self: &Arc<Self>) {
        if self.peer_wiring().is_none() {
            return;
        }
        let engine = self.clone();
        let task = tokio::spawn(async move {
            // Also on a panic or an abort, so no request for a pairing code
            // waits forever.
            let _loaded = MarkLoaded(&engine.remote.peer.loaded);
            {
                // Rows and pins change together under this lock, so the
                // pins loaded here match the rows read.
                let _rule = engine.pairing_rule().await;
                match engine.store.p2p_clients().await {
                    Ok(clients) => {
                        let mut pinned = lock(&engine.remote.peer.pinned);
                        for client in clients {
                            match client.peer_key.parse::<PeerId>() {
                                Ok(key) => {
                                    pinned.insert(key, client.client_id);
                                }
                                Err(_) => tracing::warn!(
                                    client_id = %client.client_id,
                                    "skipping a client paired peer to peer whose stored key is damaged"
                                ),
                            }
                        }
                    }
                    Err(error) => {
                        engine.remote.peer.load_failed.store(true, Ordering::SeqCst);
                        tracing::warn!(%error, "{LOAD_FAILED_LOG}");
                    }
                }
                // Before the rule lock is released, so a request for a
                // pairing code that waits for the load applies the rule with
                // these pins.
                engine.remote.peer.loaded.send_replace(true);
            }
            if let Err(error) = engine.refresh_listening().await {
                tracing::warn!(%error, "cannot listen for clients paired peer to peer");
            }
            engine.forget_leftover_ports().await;
        });
        *lock(&self.remote.peer.load) = Some(task);
    }

    /// At daemon start, when the rule says not to listen: tells the
    /// endpoint so, which on an endpoint that never bound only removes the
    /// ports a listener kept (`p2p-port`). A daemon that stopped while a
    /// pairing code was valid never said so, and its later binds for dials
    /// would otherwise ask for those ports, a fixed source port only a
    /// listener should have. Under the rule lock, so a pairing code minted
    /// meanwhile listens after it. Not after a failed load: clients may still be
    /// paired, and their box must keep its ports.
    async fn forget_leftover_ports(&self) {
        let Some((endpoint, _)) = self.peer_wiring() else {
            return;
        };
        let state = &self.remote.peer;
        let _rule = state.rule.lock().await;
        // Decided on the rule, not on whether `listen(Some)` succeeded: a
        // box whose listen failed with clients paired keeps its ports for
        // the next attempt, and a pairing code minted just now counts too.
        let pinned = !lock(&state.pinned).is_empty();
        let until = lock(&self.remote.codes).p2p_codes_until(Instant::now());
        if should_listen(pinned, until) || state.load_failed.load(Ordering::SeqCst) {
            return;
        }
        if let Err(error) = endpoint.listen(None).await {
            tracing::debug!(%error, "cannot forget the ports a listener kept");
        }
    }

    /// Applies the listening rule ([`should_listen`]) to the endpoint and
    /// sets the timer for the last valid pairing code's expiry. Fails when
    /// the endpoint could not start listening.
    pub(super) async fn refresh_listening(self: &Arc<Self>) -> Result<(), PeerError> {
        let Some((endpoint, _)) = self.peer_wiring() else {
            return Ok(());
        };
        let state = &self.remote.peer;
        let _rule = state.rule.lock().await;
        let now = Instant::now();
        let pinned = lock(&state.pinned).len();
        let until = lock(&self.remote.codes).p2p_codes_until(now);
        let listening = state.is_listening();
        if should_listen(pinned > 0, until) && !listening {
            let admission = Arc::new(PeerAdmission {
                pinned: state.pinned.clone(),
                codes: self.remote.codes.clone(),
            });
            if let Err(error) = endpoint.listen(Some(admission)).await {
                *lock(&state.listen_error) = Some(cut(&error.to_string(), LISTEN_ERROR_LIMIT));
                return Err(error);
            }
            state.listening.store(true, Ordering::SeqCst);
            self.start_accepting(endpoint);
            tracing::info!(
                clients = pinned,
                p2p_code = until.is_some(),
                "listening for peer-to-peer connections"
            );
        } else if !should_listen(pinned > 0, until)
            && listening
            // After a failed load the pinned set may miss clients that are
            // paired, so their box's ports are never forgotten. No pairing
            // code is minted in that state, so the endpoint does not listen
            // either.
            && !state.load_failed.load(Ordering::SeqCst)
        {
            endpoint.listen(None).await?;
            state.listening.store(false, Ordering::SeqCst);
            tracing::info!(
                "stopped listening for peer-to-peer connections: no client is paired peer to peer \
                 and no pairing code is valid"
            );
        }
        *lock(&state.listen_error) = None;
        self.schedule_expiry(until);
        Ok(())
    }

    /// Applies the listening rule again at `until`, when the last
    /// valid pairing code expires. Called under the rule lock. Only a later
    /// deadline replaces the timer: the timer applies the rule itself, and
    /// replacing it from there would abort the running task.
    fn schedule_expiry(self: &Arc<Self>, until: Option<Instant>) {
        let Some(until) = until else {
            return;
        };
        let mut slot = lock(&self.remote.peer.expiry);
        if slot.as_ref().is_some_and(|(at, _)| *at >= until) {
            return;
        }
        if let Some((_, old)) = slot.take() {
            // Not in the middle of the rule: it applies it under the rule
            // lock this caller holds, so it is done or has not started.
            old.abort();
        }
        let engine = Arc::downgrade(self);
        let timer = tokio::spawn(async move {
            tokio::time::sleep_until(tokio::time::Instant::from_std(until)).await;
            if let Some(engine) = engine.upgrade()
                && let Err(error) = engine.refresh_listening().await
            {
                tracing::debug!(%error, "cannot stop listening after the last pairing code expired");
            }
        });
        *slot = Some((until, timer));
    }

    /// Starts the loop that takes admitted connections, once. It outlives
    /// a `listen(None)`, since `accept` waits while the endpoint does not
    /// listen, and ends when the endpoint closes.
    fn start_accepting(self: &Arc<Self>, endpoint: Arc<dyn PeerEndpoint>) {
        let mut slot = lock(&self.remote.peer.accept);
        if slot.is_some() {
            return;
        }
        let engine = Arc::downgrade(self);
        *slot = Some(tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                let Some(engine) = engine.upgrade() else {
                    return;
                };
                engine.handle_incoming(incoming);
            }
        }));
    }

    /// Hands `incoming` to a task of its own at once: the endpoint drops
    /// admitted connections while `accept` falls behind.
    fn handle_incoming(self: &Arc<Self>, incoming: PeerIncoming) {
        let PeerIncoming {
            peer,
            alpn,
            connection,
        } = incoming;
        match alpn {
            Alpn::Pair => {
                let Ok(slot) = self.remote.peer.pairing_slots.clone().try_acquire_owned() else {
                    // At info, so the owner sees why their pairing failed;
                    // one line a minute, since any key can cause it.
                    let dropped = lock(&self.remote.peer.busy).note(Instant::now());
                    if let Some(dropped) = dropped {
                        tracing::info!(
                            peer = %peer.short(), dropped,
                            "dropped pairing connections because all {PAIRING_SLOTS} pairing \
                             slots were busy; `dropped` counts them since the last such line"
                        );
                    }
                    return;
                };
                let desk = Desk {
                    engine: self.clone(),
                    peer,
                };
                self.spawn_peer_task(peer, alpn, async move {
                    let _slot = slot;
                    if let Err(error) = answer_pairing(connection, &desk).await {
                        tracing::debug!(%error, peer = %peer.short(), "a pairing connection failed");
                    }
                });
            }
            Alpn::Tunnel => {
                let engine = self.clone();
                self.spawn_peer_task(peer, alpn, async move {
                    engine.serve_peer(peer, connection).await;
                });
            }
        }
    }

    /// Runs `work` for `peer` in a task listed in [`PeerState::tasks`]
    /// until it ends, so a revoke and the shutdown can end it.
    fn spawn_peer_task(
        &self,
        peer: PeerId,
        alpn: Alpn,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        let tasks = self.remote.peer.tasks.clone();
        let serial = self.remote.peer.next_task.fetch_add(1, Ordering::Relaxed);
        let guard = TaskGuard {
            tasks: tasks.clone(),
            serial,
        };
        // Listed under the lock the guard takes, so a task that ends at
        // once is listed before its guard forgets it.
        let mut listed = lock(&tasks);
        let task = tokio::spawn(async move {
            let _guard = guard;
            work.await;
        });
        listed.insert(serial, (peer, alpn, task.abort_handle()));
    }

    /// The lock under which `p2p_clients` rows and pinned keys change
    /// together: whoever writes rows holds it until the pins match them, so
    /// a pairing, a revoke, a reset and the startup load never leave a key
    /// pinned without a row, which nothing could revoke, or a row without
    /// its pin. Not re-entrant: [`Inner::refresh_listening`] takes it too,
    /// so callers drop it first.
    pub(crate) async fn pairing_rule(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.remote.peer.rule.lock().await
    }

    /// Removes the pinned keys that `picked` chooses by key and client id
    /// from the admission and returns them. `_rule` is the guard of
    /// [`Inner::pairing_rule`], held since the matching rows were deleted.
    pub(super) fn unpin_peers(
        &self,
        _rule: &tokio::sync::MutexGuard<'_, ()>,
        picked: impl Fn(&PeerId, &str) -> bool,
    ) -> Vec<PeerId> {
        let mut pinned = lock(&self.remote.peer.pinned);
        let keys: Vec<PeerId> = pinned
            .iter()
            .filter(|(key, id)| picked(key, id))
            .map(|(key, _)| *key)
            .collect();
        for key in &keys {
            pinned.remove(key);
        }
        keys
    }

    /// Closes the sessions of `keys`, which [`Inner::unpin_peers`] removed
    /// first: the endpoint closes them with the refused-key code, so their
    /// clients show that reason, and their serving tasks end.
    pub(super) fn close_peers(&self, keys: &[PeerId]) {
        if keys.is_empty() {
            return;
        }
        if let Some(endpoint) = &self.integ.peer {
            for key in keys {
                endpoint.close_peer(key);
            }
        }
        self.end_peer_sessions(|key| keys.contains(key));
        for key in keys {
            tracing::info!(peer = %key.short(), "closed the sessions of a key that is no longer paired");
        }
    }

    /// Ends the sessions of the keys `ended` picks: their serving tasks stop
    /// and drop their connections.
    fn end_peer_sessions(&self, ended: impl Fn(&PeerId) -> bool) {
        let handles: Vec<AbortHandle> = lock(&self.remote.peer.tasks)
            .values()
            .filter(|(peer, alpn, _)| *alpn == Alpn::Tunnel && ended(peer))
            .map(|(_, _, handle)| handle.clone())
            .collect();
        // Aborted outside the lock, which each task's guard takes.
        for handle in handles {
            handle.abort();
        }
    }

    /// Whether `remote.allow_connections` lets clients in, and whether a
    /// problem in the user config made it false.
    async fn connections_allowed(&self) -> (bool, bool) {
        let home = self.opts.home.clone();
        tokio::task::spawn_blocking(move || pairing::allow_connections(&home))
            .await
            .unwrap_or((false, true))
    }

    /// Serves a session with the pinned key `peer`, or turns it away with
    /// the reason when `remote.allow_connections` is off, as `devlanes
    /// tunnel --stdio` does. The setting is read for every session.
    async fn serve_peer(self: Arc<Self>, peer: PeerId, connection: BoxServerConnection) {
        let Some((_, serving)) = self.peer_wiring() else {
            return;
        };
        let (allowed, invalid) = self.connections_allowed().await;
        if !allowed {
            tracing::info!(peer = %peer.short(), "turned a client paired peer to peer away: connections are off");
            let reason = connections_refusal(invalid).to_owned();
            if let Err(error) =
                devlanes_transport::refuse(connection, reason, Timing::default()).await
            {
                tracing::debug!(%error, peer = %peer.short(), "the turned-away client did not read why");
            }
            return;
        }
        let label = label_of(serving.clone()).await;
        let mut services = serving.services(RemoteClient {
            pid: std::process::id(),
            ssh: None,
            since_ms: now_ms(),
            peer_key: Some(peer.to_string()),
            ..RemoteClient::default()
        });
        services.pairing = Arc::new(PeerGate {
            pinned: self.remote.peer.pinned.clone(),
            peer,
            store: self.store.clone(),
        });
        let mut options = ServeOptions::new(label);
        // `PeerGate` takes no code, so a session it refuses gets no time to
        // type one.
        options.pairing_timeout = options.timing.handshake_timeout;
        // What `daemon.status` answers the tunnel with, from this daemon itself.
        options.box_info = BoxInfo {
            https_port: self.https_port,
            ports_range: Some(self.opts.user.ports.range.clone()),
        };
        if let Err(error) = devlanes_transport::serve(connection, services, options).await {
            tracing::debug!(%error, peer = %peer.short(), "a session with a client paired peer to peer ended");
        }
    }

    /// Decides the pairing request `request` of key `peer` and answers with
    /// this box's name. In this order: the client id; the secret, compared
    /// without using it up, so a peer without a valid pairing code learns
    /// nothing else, not even whether connections are off; within
    /// [`DECIDE_WAIT`], the setting, the label and [`Inner::pairing_rule`];
    /// then the pairing code is used up and the key stored and pinned under
    /// that lock. Nothing after the claim may be cancelled or time out,
    /// since a pairing code used up with nothing pinned is lost to its
    /// owner. The secret is never logged.
    async fn decide_pairing(self: &Arc<Self>, peer: PeerId, request: &PairRequest) -> PairAnswer {
        let Some((_, serving)) = self.peer_wiring() else {
            return refused("this box does not pair peer to peer", None);
        };
        let id = clean(&request.client_id);
        let name = clean(&request.client_name);
        if !is_random_id(&id, CLIENT_ID_PREFIX) {
            return refused(NO_CLIENT_ID, None);
        }
        let secret = request.secret();
        let secret = secret.as_ref().map(|secret| &secret.0);
        if !lock(&self.remote.codes).p2p_code_outstanding(secret, Instant::now()) {
            self.note_wrong_secret(peer, &id, &name);
            return refused(WRONG_P2P_CODE, None);
        }
        let ready = tokio::time::timeout(DECIDE_WAIT, async {
            let allowed = self.connections_allowed().await;
            let label = label_of(serving.clone()).await;
            (allowed, label, self.pairing_rule().await)
        })
        .await;
        let Ok(((allowed, invalid), label, rule)) = ready else {
            tracing::warn!(peer = %peer.short(), client_id = %id, "a pairing took too long; its pairing code is still valid");
            return refused(BUSY, None);
        };
        if !allowed {
            return refused(connections_refusal(invalid), None);
        }
        let Some(ephemeral) = lock(&self.remote.codes).claim_p2p_code(secret, Instant::now())
        else {
            // Expired, or used by another connection since the check.
            return refused(WRONG_P2P_CODE, None);
        };
        let at = i64::try_from(now_ms()).unwrap_or(i64::MAX);
        let stored = self
            .store
            .add_p2p_client(
                P2pClient {
                    peer_key: peer.to_string(),
                    client_id: id.clone(),
                    name: name.clone(),
                    paired_at: at,
                    last_seen: Some(at),
                },
                pairing::MAX_PAIRINGS,
            )
            .await;
        let dropped = match stored {
            Ok(dropped) => dropped,
            Err(error) => {
                drop(rule);
                tracing::warn!(%error, peer = %peer.short(), client_id = %id, "cannot store a peer-to-peer pairing");
                // The used pairing code may have been the last reason to listen.
                if let Err(error) = self.refresh_listening().await {
                    tracing::debug!(%error, "cannot apply the listening rule after a failed pairing");
                }
                return refused(STORE_FAILED, None);
            }
        };
        let closing = {
            let mut pinned = lock(&self.remote.peer.pinned);
            let earlier = pinned.insert(peer, id.clone());
            let mut closing: Vec<PeerId> = dropped
                .iter()
                .filter_map(|key| key.parse::<PeerId>().ok())
                .filter(|key| *key != peer)
                .collect();
            for key in &closing {
                pinned.remove(key);
            }
            // A key paired again under another client id keeps no session
            // that still runs under the old one.
            if earlier.is_some_and(|earlier| earlier != id) {
                closing.push(peer);
            }
            closing
        };
        drop(rule);
        self.close_peers(&closing);
        tracing::info!(peer = %peer.short(), client_id = %id, %name, ephemeral, "paired a client peer to peer");
        self.clients_changed();
        if let Err(error) = self.refresh_listening().await {
            tracing::warn!(%error, "cannot listen for clients paired peer to peer");
        }
        PairAnswer::Paired {
            name: identity::host_name(),
            server: label,
        }
    }

    /// Logs a wrong secret from `peer`, one line each for the first few of
    /// a window and then a count, since anyone who knows the box's id can
    /// send them. The count of a window is written when the next wrong
    /// secret opens a new one, so it is never written if none arrives.
    fn note_wrong_secret(&self, peer: PeerId, id: &str, name: &str) {
        let (each, quiet) = lock(&self.remote.peer.wrong_secrets).note(Instant::now());
        if quiet > 0 {
            tracing::warn!(
                quiet,
                "refused {quiet} more pairing codes in the previous 10-minute window without \
                 logging them"
            );
        }
        match each {
            Logged::Each => {
                tracing::warn!(peer = %peer.short(), client_id = %id, %name, "refused a pairing code")
            }
            Logged::Last => tracing::warn!(
                peer = %peer.short(), client_id = %id, %name,
                "refused a pairing code; more until this 10-minute window ends are counted, not \
                 logged"
            ),
            Logged::Counted => {}
        }
    }

    /// `doctor`'s `p2p`: what the endpoint found out about the network and
    /// the outlook that gives, and this box's listener: how many `clients`
    /// are paired, whether it is `listening`, why its last listen failed and
    /// whether loading the paired clients failed. With `check` (`devlanes
    /// doctor --p2p`) it binds the endpoint first and waits, bounded, for
    /// the first check of the network; otherwise it reads only a report the
    /// endpoint already has, so a plain `doctor` and the TUI's polls bind
    /// nothing and contact nothing. `None` on a daemon without an endpoint.
    /// Error texts lose their IP addresses: the answer goes into bug bundles.
    pub(crate) async fn p2p_doctor(&self, check: bool) -> Option<Value> {
        let endpoint = self.integ.peer.clone()?;
        let mut facts = json!({});
        if check {
            // `addr` binds and waits for the relay, once per bind, and counts
            // as a use, so the endpoint is released again after the idle time.
            let started = tokio::time::Instant::now();
            // The port comparison needs two relays; without them the first
            // check keeps the whole bound. The endpoint was built from the
            // same user config at daemon start.
            let compares = self.opts.user.remote.relays.len() >= 2;
            let first = if compares {
                P2P_CHECK_WAIT - PORT_CHECK_WAIT
            } else {
                P2P_CHECK_WAIT
            };
            let checked = tokio::time::timeout(first, async {
                endpoint.addr().await?;
                while !endpoint.report().await.is_some_and(|report| report.checked) {
                    tokio::time::sleep(P2P_CHECK_POLL).await;
                }
                Ok::<(), PeerError>(())
            })
            .await;
            facts["checked_now"] = json!(true);
            if compares && matches!(checked, Ok(Ok(()))) {
                // The rest of the bound, at most `PORT_CHECK_WAIT`; the endpoint
                // ends each exchange by then, and the timeout is the backstop.
                let left = P2P_CHECK_WAIT
                    .saturating_sub(started.elapsed())
                    .min(PORT_CHECK_WAIT);
                let _ = tokio::time::timeout(left + PORT_CHECK_SLACK, endpoint.compare_ports(left))
                    .await;
            }
            if let Ok(Err(error)) = checked {
                let error = without_addresses(&error.to_string());
                // At warn in the daemon's own words, which `daemon.log` keeps
                // while it leaves out the peer-to-peer crates: the doctor's
                // fix for this line points there.
                tracing::warn!(%error, "devlanes doctor --p2p could not start peer-to-peer networking");
                facts["check_error"] = json!(error);
            }
        }
        if let Some(report) = endpoint.report().await {
            let outlook = report.outlook();
            facts["outlook"] = json!(outlook.code());
            facts["reason"] = json!(outlook.reason());
            facts["ports_unknown"] = json!(report.ports_unknown().map(|why| why.code()));
            facts["report"] = json!(report);
        }
        let state = &self.remote.peer;
        facts["clients"] = json!(lock(&state.pinned).len());
        facts["listening"] = json!(state.is_listening());
        facts["listen_error"] = json!(lock(&state.listen_error).as_deref().map(without_addresses));
        facts["load_failed"] = json!(state.load_failed.load(Ordering::SeqCst));
        Some(facts)
    }

    /// On daemon shutdown: closes the endpoint, so clients see a clean
    /// close, and ends every task serving a peer.
    pub(super) async fn peer_shutdown(&self) {
        let load = lock(&self.remote.peer.load).take();
        if let Some(load) = load {
            let _ = load.await;
        }
        if let Some(endpoint) = &self.integ.peer {
            endpoint.close().await;
        }
        let accept = lock(&self.remote.peer.accept).take();
        let expiry = lock(&self.remote.peer.expiry).take();
        for task in accept.into_iter().chain(expiry.map(|(_, timer)| timer)) {
            task.abort();
        }
        let handles: Vec<AbortHandle> = lock(&self.remote.peer.tasks)
            .values()
            .map(|(_, _, handle)| handle.clone())
            .collect();
        for handle in handles {
            handle.abort();
        }
        self.remote.peer.listening.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use devlanes_transport::{P2pCode, P2pCodeSecret, PeerAddr};

    use super::*;

    /// Wrong secrets get a line each up to the third, which says the rest
    /// of its window is only counted; the next window starts with the
    /// count of the one before.
    #[test]
    fn wrong_secrets_are_logged_then_counted() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let rows = [
            (Duration::ZERO, Logged::Each, 0),
            (second, Logged::Each, 0),
            (second * 2, Logged::Last, 0),
            (second * 3, Logged::Counted, 0),
            (WRONG_SECRET_WINDOW - second, Logged::Counted, 0),
            (WRONG_SECRET_WINDOW, Logged::Each, 2),
            (WRONG_SECRET_WINDOW + second, Logged::Each, 0),
        ];
        let mut secrets = WrongSecrets::default();
        for (after, logged, quiet) in rows {
            assert_eq!(secrets.note(start + after), (logged, quiet), "{after:?}");
        }
    }

    /// The first dropped pairing connection is logged at once, drops within
    /// the next minute are only counted, and the first drop after it
    /// reports them with itself.
    #[test]
    fn dropped_pairings_are_logged_once_a_minute() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let rows = [
            (Duration::ZERO, Some(1)),
            (second, None),
            (BUSY_LOG_EVERY - second, None),
            (BUSY_LOG_EVERY, Some(3)),
            (BUSY_LOG_EVERY + second, None),
        ];
        let mut busy = BusyLog::default();
        for (after, reported) in rows {
            assert_eq!(busy.note(start + after), reported, "{after:?}");
        }
    }

    /// Error texts that go into `devlanes doctor` lose every address in the
    /// forms errors write them, and keep everything else; a long one is
    /// cut on a character boundary.
    #[test]
    fn doctor_errors_lose_their_addresses() {
        let rows = [
            (
                "Failed to bind sockets: 0.0.0.0:62871: address in use (os error 10048)",
                "Failed to bind sockets: [address]: address in use (os error 10048)",
            ),
            ("binding [::]:4433 failed", "binding [address] failed"),
            (
                "no route to 192.0.2.7, giving up",
                "no route to [address], giving up",
            ),
            ("from (fe80::1)", "from ([address])"),
            (
                "bound [192.0.2.1:5, 198.51.100.2:10]",
                "bound [[address], [address]]",
            ),
            ("V4(192.0.2.1:5)", "V4([address])"),
            ("addr=192.0.2.1:5", "addr=[address]"),
            (
                "relay http://203.0.113.9:3340/relay failed",
                "relay http://[address]/relay failed",
            ),
            (
                "on fe80::1%eth0 and [fe80::1%eth0]:5",
                "on [address] and [address]",
            ),
            ("a\t192.0.2.1\nb", "a\t[address]\nb"),
            (
                "peer-to-peer key C:\\Users\\acme\\.devlanes\\p2p-key: denied",
                "peer-to-peer key C:\\Users\\acme\\.devlanes\\p2p-key: denied",
            ),
            ("version 1.5.0 at 10:30", "version 1.5.0 at 10:30"),
        ];
        for (text, shown) in rows {
            assert_eq!(without_addresses(text), shown, "{text}");
        }
        // Byte 300 falls inside an `é`, which is left out whole.
        let long = format!("a{}", "é".repeat(200));
        let shown = cut(&long, LISTEN_ERROR_LIMIT);
        assert_eq!(shown, format!("a{}...", "é".repeat(149)));
    }

    /// The smallest pairing code the box mints, with no relay and no
    /// address, is hidden from output. Redaction keeps its own copy of the
    /// prefix and its own idea of a pairing code's length.
    #[test]
    fn output_hides_the_shortest_p2p_code() {
        let p2p_code = P2pCode {
            addr: PeerAddr {
                id: PeerId([7; 32]),
                relay: None,
                direct: Vec::new(),
            },
            secret: P2pCodeSecret([9; 16]),
            ephemeral: false,
        };
        let text = format!("run devlanes remote connect {} there", p2p_code.encode());
        let shown =
            devlanes_core::redact::Redactor::screen(std::iter::empty::<(&str, &str)>()).text(&text);
        assert_eq!(shown, "run devlanes remote connect [redacted] there");
    }
}
