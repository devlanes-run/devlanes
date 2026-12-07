//! Remote operation (plan M14). A client mirrors a box and reads its units'
//! logs on request; it never runs commands on a box, and nothing in this path
//! carries environments or secrets.
//!
//! Client side: `connect` keeps one reconnecting [`Link`] per box in the daemon,
//! mirrors the box's registry ([`mirror`]: same-number loopback listeners and proxy
//! routes) and applies its folder syncs ([`sync`]) below
//! `$DEVLANES_HOME/sync/<host>/`; every box knows this machine by the id and
//! name in [`identity`]. A box that connected stays wanted in `remote_hosts`
//! until `disconnect`, and a starting daemon connects it again. A reconnect
//! that needs a person (a prompt without an attached CLI, rejected
//! credentials after a first success) waits in `needs_auth` for the next
//! `connect`, keeping listeners and routes.
//!
//! `remote.logs` reads the log of one service or task the box shares
//! ([`logs`]): followers of a unit share one stream from the box, kept in a
//! ring and continued after a reconnect, with the box's text reduced to plain
//! text and SGR colors. Hidden units never reach this machine's copy of the
//! registry, so they cannot be named.
//!
//! Client and box exchange [`report`]s of what the client mirrors: the client
//! sends one after its mirror changed, and the box keeps the latest per client.
//!
//! Which lane serves hostnames that several lanes claim, local or on a box, is
//! one decision for the whole client ([`assign`]), recomputed whenever a
//! registry, a link, a local lane or a choice (`remote.use`, [`choice`])
//! changes. The mirrors and the route publisher read it.
//!
//! A box that requires pairing serves a client only with the remote token it
//! gave that client for a one-time code ([`pairing`]). The client keeps the
//! token per box; without a valid one and nobody to type a code, its link
//! waits in `needs_pairing` until `remote connect` (with `--code` or a
//! prompt) pairs it again. Without a token it keeps listeners and routes
//! like `needs_auth`. A token the box refused (a revoke, a state reset, an
//! evicted pairing) drops the mirror: listeners, routes, the box's HTTPS
//! port and sync status, while the synced folders, the box's row, the token
//! and `remote.use` choices stay. A box that revoked this machine says so
//! with `revoked`.
//!
//! Box side: `remote.registry` ([`feed`]) streams what a tunnel's client
//! mirrors, `status` lists the tunnels serving clients with their reports,
//! `url` and `hosts` add the URLs each client opens, and `sync.status` lists
//! the sync entries a tunnel may stream. A tunnel reads the log of a unit a
//! client asks for with `logs`, by its full reference. `remote.pair`, `remote.pairing.*`,
//! `remote.clients` and `remote.revoke` manage pairings. Clients paired peer
//! to peer are served over the peer-to-peer endpoint instead ([`peer`]).

mod assign;
mod choice;
mod feed;
mod identity;
mod listeners;
mod logs;
mod mirror;
mod pairing;
mod peer;
mod peer_link;
mod report;
mod sync;

pub(crate) use assign::Assignment;
pub(crate) use peer_link::EPHEMERAL_RETRY_FOR;
pub(crate) use report::{HIDDEN, UnitTarget};

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use bytes::Bytes;
use devlanes_proto::{
    Event, RpcError,
    remote::{self as wire, RemoteClient, SyncEntry, label_version},
};
use devlanes_sync::{HashCache, RelPath};
use devlanes_transport::{
    AddrScope, BoxConnection, BoxInfo, ClientRegistry, Link, LinkState, PairingReason, PeerId,
    PeerPath, Session as BoxSession, SessionOptions, Transport, TransportError,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use crate::{
    Session,
    engine::{Inner, required},
    integrations::{RemotePrompt, RemotePrompter, RouteEntry},
    model::lock,
};

/// `connect --background` returns once connected, failed, or after this long.
const CONNECT_WAIT: Duration = Duration::from_secs(150);
/// Unanswered SSH and pairing code prompts are cancelled after this long. The
/// attempt's `connect_timeout` (3 minutes) counts the time a person takes too,
/// so a late SSH answer leaves less of it for the code; past it the attempt
/// times out, its prompt is dropped and the link retries.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a local spawn waits for box mirrors to release its ports.
const RELEASE_WAIT: Duration = Duration::from_secs(3);
/// How long `connect` waits for a connection's record; longer than the
/// store's 5 s busy timeout, after which the write fails and is only logged.
const RECORD_WAIT: Duration = Duration::from_secs(10);

/// Stream ids for prompts start far above the engine's own attach ids, so both
/// can share one client connection.
static NEXT_STREAM: AtomicU64 = AtomicU64::new(1 << 40);

/// The latest ping round trip to the box that mirrors a lane, for the proxy's
/// `Server-Timing`. Like the idle board, the proxy gets it before the engine
/// exists; [`crate::Engine::new`] binds it.
#[derive(Default)]
pub struct BoxRoundTrips(std::sync::OnceLock<std::sync::Weak<Inner>>);

impl BoxRoundTrips {
    /// The round trip to the box that mirrors lane `lane` (`acme@0`); `None`
    /// when no connected box mirrors it or its box answered no ping yet.
    pub fn get(&self, lane: &str) -> Option<Duration> {
        self.0.get()?.upgrade()?.remote.round_trip(lane)
    }

    /// Points the lookups at `engine`; only the first engine counts.
    pub(crate) fn bind(&self, engine: std::sync::Weak<Inner>) {
        let _ = self.0.set(engine);
    }
}

impl std::fmt::Debug for BoxRoundTrips {
    /// Shows whether an engine is bound, since the engine has no `Debug`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("BoxRoundTrips")
            .field(&self.0.get().is_some())
            .finish()
    }
}

/// Remote state owned by the engine.
#[derive(Default)]
pub(crate) struct Remotes {
    hosts: Mutex<BTreeMap<String, Arc<HostConn>>>,
    /// Serializes connects so a replaced connection is gone before its successor
    /// binds the same ports, and orders `disconnect` against the restore so a
    /// box disconnected meanwhile is not opened again. `remote.use` holds it
    /// while it writes a choice ([`Inner::use_method`]).
    connecting: Arc<tokio::sync::Mutex<()>>,
    /// Box side: tunnels currently serving a client, for `status`, each with
    /// the serial of the [`ClientGuard`] that listed it.
    clients: Mutex<BTreeMap<ClientKey, (u64, RemoteClient)>>,
    next_client: AtomicU64,
    /// Box side: every open `remote.registry` feed by its serial, with its
    /// client's id and the token `daemon revoke` cancels to end it. Apart from
    /// `clients`, where a newer connection of a client replaces the entry
    /// while the older feed may still run.
    feeds: Mutex<BTreeMap<u64, (String, CancellationToken)>>,
    /// Box side: valid short codes and pairing codes and recent failed
    /// attempts. Shared with the peer admission, which reads it on the
    /// endpoint's accept path.
    codes: Arc<Mutex<pairing::Codes>>,
    /// Box side: clients paired peer to peer and the endpoint's listener.
    peer: peer::PeerState,
    /// What this machine sends every box, read from disk on the first connect.
    identity: tokio::sync::OnceCell<identity::ClientIdentity>,
    /// Hands each new connection its place in connect order ([`HostConn::serial`]).
    next_serial: AtomicU64,
    /// Extra HTTPS ports the proxy serves for boxes whose proxy port differs from
    /// this machine's ([`Inner::reconcile_box_ports`]). The lock also serializes
    /// opening and closing them.
    box_ports: tokio::sync::Mutex<BoxPorts>,
    /// Set while a starting daemon reopens the boxes an earlier one had
    /// connected ([`Inner::restore_remotes`]).
    restoring: AtomicBool,
    /// The restore task, awaited on shutdown before the store closes.
    restore: Mutex<Option<JoinHandle<()>>>,
    /// Why the restore could not open a wanted box, by name, shown by `remote
    /// ls` until the box connects or is disconnected.
    restore_errors: Mutex<BTreeMap<String, String>>,
    /// Which box serves a lane several lanes clash on, lane reference to box,
    /// as `remote_lane_choices` holds it.
    choices: Arc<Mutex<BTreeMap<String, String>>>,
    /// Set once `choices` was read from the store.
    choices_loaded: tokio::sync::OnceCell<()>,
    /// Choices `remote.use` made that could not apply yet, lane reference to
    /// box: the reassignment that first mirrors the lane from that box
    /// announces the switch ([`Inner::reassign_with`]).
    pending_switches: Mutex<BTreeMap<String, String>>,
    /// The latest [`assign::Assignment`] and its version, which goes up with
    /// every change.
    assignment: Mutex<(u64, Arc<assign::Assignment>)>,
    /// Held while the assignment is computed and stored, so one computed
    /// from older inputs never replaces a newer one.
    assigning: Mutex<()>,
    /// Held while [`Inner::announce_findings`] computes, compares and stores,
    /// so a call that read older state never stores its findings last.
    announcing: Mutex<()>,
    /// Every box port's listener and relay, whichever box they lead to.
    listeners: listeners::Listeners,
}

/// How often box HTTPS ports that could not be opened are tried again: nothing
/// tells the daemon when another process frees one.
const BOX_PORT_RETRY: Duration = Duration::from_secs(30);

/// The box HTTPS ports the proxy serves or failed to serve.
#[derive(Default)]
struct BoxPorts {
    open: BTreeSet<u16>,
    /// Ports a box needs that could not be opened, retried every [`BOX_PORT_RETRY`].
    failed: BTreeSet<u16>,
    /// The retry timer, while `failed` is not empty.
    retry: Option<JoinHandle<()>>,
}

/// Why the proxy cannot serve a box's HTTPS port, as `proxy_port_in_use` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BoxPortProblem {
    /// `in use by nginx, pid 812`, or why the bind failed.
    holder: String,
    pid: Option<u32>,
}

/// The `remote.warning` code and `HostConn::warnings` key of a box whose
/// `ports.range` overlaps another connected box's.
const RANGE_OVERLAP: &str = "ports_range_overlap";

impl Remotes {
    /// No box is connected, no tunnel serves a client, no short code or
    /// pairing code is valid and the peer-to-peer endpoint does not listen,
    /// so an idle exit would cut nobody off or void a code someone is about
    /// to type. Nothing starts a box daemon again when a client paired peer
    /// to peer dials, so a listening daemon is never idle. A box counts as
    /// connected while its link reconnects or waits for a sign-in or
    /// pairing, and while a starting daemon restores it, so a daemon with
    /// wanted boxes stays up for them. A box whose link failed for good does
    /// not count: it mirrors nothing, and it stays wanted, so the next daemon
    /// tries it again.
    pub(crate) fn is_idle(&self) -> bool {
        lock(&self.hosts).values().all(|conn| conn.ended())
            && lock(&self.clients).is_empty()
            && !self.restoring.load(Ordering::Relaxed)
            && !lock(&self.codes).outstanding(std::time::Instant::now())
            && !self.peer.is_listening()
    }

    /// Mirrored routes of every connected box, in connect order, of the lanes
    /// `assignment` mirrors. A box that lost a lane may not have dropped its
    /// routes yet, and the winner's come in only once it built them, so a
    /// hostname is never routed to two boxes.
    /// A box's routes kept ready for its skipped lanes count too: in a switch,
    /// the lane's routes move to the new box in this one publish.
    ///
    /// Each route's `pool_key` is the box and the assignment `version`
    /// (`alpha#3`). A box's connections stay open for a while after a switch
    /// away, so their answers get through. Keyed by the box alone, a switch
    /// back within that while would hand a request one of them, and it would
    /// be reset under the request.
    pub(crate) fn routes(&self, version: u64, assignment: &assign::Assignment) -> Vec<RouteEntry> {
        self.all()
            .iter()
            .flat_map(|conn| {
                let view = lock(&conn.view);
                view.routes
                    .iter()
                    .chain(&view.standby)
                    .filter(|route| assignment.mirrors(&conn.name, &route.lane))
                    .map(|route| RouteEntry {
                        pool_key: Some(format!("{}#{version}", conn.name)),
                        ..route.clone()
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The latest ping round trip of the box that mirrors `lane`. The
    /// assignment mirrors one lane reference from one box at most.
    fn round_trip(&self, lane: &str) -> Option<Duration> {
        let assignment = lock(&self.assignment).1.clone();
        let (host, _) = assignment
            .mirrored
            .iter()
            .find(|(_, mirrored)| mirrored == lane)?;
        let conn = lock(&self.hosts).get(host).cloned()?;
        conn.session()?.round_trip()
    }

    /// The live connection of `owner`'s box as a listener target.
    fn target(&self, owner: &assign::PortOwner) -> Option<listeners::Owner> {
        let conn = lock(&self.hosts)
            .get(&owner.host)
            .filter(|conn| !conn.ended())
            .cloned()?;
        Some(listeners::Owner::new(
            &conn,
            owner.lane.clone(),
            owner.unit.clone(),
        ))
    }

    /// Serves `listener` for box port `port`, leading where the current
    /// assignment says. Under the assignment lock, so it never points the
    /// port at a box an assignment computed meanwhile took it from.
    fn listen(
        &self,
        port: u16,
        address: std::net::IpAddr,
        listener: tokio::net::TcpListener,
        engine: std::sync::Weak<Inner>,
    ) {
        let _assigning = lock(&self.assigning);
        let owner = lock(&self.assignment)
            .1
            .listeners
            .get(&port)
            .and_then(|owner| self.target(owner));
        self.listeners
            .listen(port, address, listener, owner, engine);
    }

    /// The local port of the relay for box port `port` of lane `lane`, used
    /// by the box with connect serial `serial`, leading where the current
    /// assignment says.
    fn relay(
        &self,
        lane: &str,
        port: u16,
        serial: u64,
        engine: std::sync::Weak<Inner>,
    ) -> std::io::Result<u16> {
        let _assigning = lock(&self.assigning);
        let owner = lock(&self.assignment)
            .1
            .relays
            .get(&(lane.to_owned(), port))
            .and_then(|owner| self.target(owner));
        self.listeners.relay(lane, port, serial, owner, engine)
    }

    /// Ports of every live box's non-hidden units, idle ones included, which new
    /// local port blocks keep clear of: both machines allocate from the same
    /// default pool, so their first lanes would otherwise share numbers.
    pub(crate) fn advertised_ports(&self) -> BTreeSet<u16> {
        self.all()
            .iter()
            .filter(|conn| !conn.ended())
            .flat_map(|conn| conn.registry.current().advertised_ports())
            .collect()
    }

    /// Ends the registry feed, and with it the session, of every client whose
    /// id `ended` picks; returns how many feeds it ended.
    fn end_feeds(&self, ended: impl Fn(&str) -> bool) -> usize {
        let mut count = 0;
        for (id, revoked) in lock(&self.feeds).values() {
            if ended(id) {
                revoked.cancel();
                count += 1;
            }
        }
        count
    }

    /// Every connection, in connect order.
    fn all(&self) -> Vec<Arc<HostConn>> {
        let mut all: Vec<Arc<HostConn>> = lock(&self.hosts).values().cloned().collect();
        all.sort_by_key(|conn| conn.serial);
        all
    }

    /// Makes every mirror but `serial`'s reconcile again, after that box's routes
    /// or bound ports changed or it went away: a later box may now skip or regain
    /// a lane, and an earlier one may bind a port it released.
    fn wake_others(&self, serial: u64) {
        for conn in self.all() {
            if conn.serial != serial {
                conn.wake.notify_one();
            }
        }
    }
}

/// Where a prompt's answer goes; `None` means cancelled.
type Answer = oneshot::Sender<Option<String>>;

/// CLIs attached to `connect` and the prompts waiting for them.
#[derive(Default)]
struct PromptBoard {
    watchers: Mutex<Vec<Session>>,
    /// Pending prompts by `(session, stream)`.
    pending: Mutex<HashMap<(u64, u64), Answer>>,
    /// Set when the transport asked something while no CLI was attached;
    /// [`Attended`] reads and clears it around each attempt.
    unanswered: AtomicBool,
}

impl PromptBoard {
    /// Registers `session` as a prompt target until the guard drops.
    fn watch(self: &Arc<Self>, session: &Session) -> WatchGuard {
        lock(&self.watchers).push(session.clone());
        WatchGuard {
            board: self.clone(),
            id: session.id(),
        }
    }

    /// Delivers an answer frame; an empty frame cancels. False when not a prompt.
    fn answer(&self, session: u64, stream: u64, data: &[u8]) -> bool {
        let Some(waiting) = lock(&self.pending).remove(&(session, stream)) else {
            return false;
        };
        let answer = (!data.is_empty()).then(|| {
            String::from_utf8_lossy(data)
                .trim_end_matches(['\r', '\n'])
                .to_owned()
        });
        let _ = waiting.send(answer);
        true
    }
}

/// Removes a `connect` CLI from the prompt targets.
struct WatchGuard {
    board: Arc<PromptBoard>,
    id: u64,
}

impl Drop for WatchGuard {
    /// Forgets the session.
    fn drop(&mut self) {
        lock(&self.board.watchers).retain(|session| session.id() != self.id);
    }
}

/// Sends ssh's login prompts to the most recently attached `connect` CLI.
struct HostPrompter {
    board: Arc<PromptBoard>,
}

#[async_trait]
impl RemotePrompter for HostPrompter {
    /// Emits a prompt event and waits for the CLI's answer frame.
    async fn ask(&self, prompt: RemotePrompt) -> Option<String> {
        let Some(session) = lock(&self.board.watchers).last().cloned() else {
            // A notice needs no answer; anything else leaves the attempt
            // waiting for a sign-in instead of failing or asking again.
            if prompt.kind != "notify" {
                self.board.unanswered.store(true, Ordering::Relaxed);
            }
            return None;
        };
        let stream_id = NEXT_STREAM.fetch_add(1, Ordering::Relaxed);
        let (answer_tx, answer) = oneshot::channel();
        lock(&self.board.pending).insert((session.id(), stream_id), answer_tx);
        // Also when the attempt's timeout or a disconnect drops this future.
        let _pending = PendingGuard {
            board: self.board.clone(),
            key: (session.id(), stream_id),
        };
        let event = Event {
            seq: 0,
            event: wire::PROMPT_EVENT.into(),
            data: json!({
                "host": prompt.host,
                "prompt": prompt.prompt,
                "kind": prompt.kind,
                "stream_id": stream_id,
            }),
        };
        if session.event(event).await.is_ok() {
            let disconnected = session.disconnected();
            tokio::select! {
                reply = answer => return reply.ok().flatten(),
                () = disconnected.cancelled() => {}
                () = tokio::time::sleep(PROMPT_TIMEOUT) => {}
            }
        }
        // Nobody answered, as when no CLI is attached: the attempt then waits
        // for a sign-in, so a `connect` attached later resumes it.
        if prompt.kind != "notify" {
            self.board.unanswered.store(true, Ordering::Relaxed);
        }
        None
    }
}

/// Removes a prompt from the pending ones once its `ask` ends or is dropped,
/// so an answer that comes later is not taken for a prompt.
struct PendingGuard {
    board: Arc<PromptBoard>,
    key: (u64, u64),
}

impl Drop for PendingGuard {
    /// Forgets the prompt.
    fn drop(&mut self) {
        lock(&self.board.pending).remove(&self.key);
    }
}

/// The box's transport, as the connector built it, with one more rule: an
/// attempt that asked a prompt while no CLI was attached and then failed
/// authentication needs a sign-in ([`TransportError::NeedsAuth`]), also on a
/// first connection, so the link waits for `remote connect` instead of
/// stopping. An attempt that failed for another reason keeps its class: a
/// transient failure is retried, whatever happened to the prompt.
struct Attended {
    inner: Arc<dyn Transport>,
    board: Arc<PromptBoard>,
}

#[async_trait]
impl Transport for Attended {
    /// Connects through the inner transport and reclassifies an
    /// authentication failure after an unanswered prompt.
    async fn connect(&self) -> Result<BoxConnection, TransportError> {
        self.board.unanswered.store(false, Ordering::Relaxed);
        let result = self.inner.connect().await;
        let unanswered = self.board.unanswered.swap(false, Ordering::Relaxed);
        result.map_err(|error| {
            if unanswered {
                error.into_needs_auth()
            } else {
                error
            }
        })
    }
}

/// How [`Inner::open_host`] reaches a box: over the connector's transport,
/// or over the peer-to-peer endpoint for a box paired that way.
struct Reach {
    transport: Arc<dyn Transport>,
    /// The transport name `remote_hosts` records.
    kind: &'static str,
    /// What `remote_hosts.address` records ([`HostConn::address`]).
    address: String,
    /// [`HostConn::peer`].
    peer: Option<PeerId>,
    /// How sessions present a token and ask for a code. `None` for a box
    /// paired peer to peer.
    pairing: Option<Arc<dyn devlanes_transport::PairingClient>>,
    /// [`HostConn::outcome`].
    outcome: Option<PeerOutcome>,
}

/// Which peer-to-peer pairing a link was opened for. Its box key and when it
/// was made tell it from a pairing made again under the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PeerPairing {
    /// The box's key, 64 hex digits.
    pub(super) key: String,
    /// `p2p_boxes.paired_at` of the pairing.
    pub(super) paired_at: i64,
}

/// How the link of a box paired peer to peer stopped, as its
/// [`peer_link::PeerAttempts`] reports it.
struct PeerOutcome {
    /// The pairing the link was opened for, the only one forgetting deletes
    /// and a refusal is stored for.
    pairing: PeerPairing,
    /// A throwaway box, which is forgotten once its link gave up.
    ephemeral: bool,
    /// Set when the link gave up because the box stayed away.
    gave_up: Arc<AtomicBool>,
    /// Set when the link stopped because the box refused this machine's key.
    refused: Arc<AtomicBool>,
}

/// Why [`Inner::open_host`] opens a link, which decides how it may reach
/// the box and how long a box paired peer to peer is tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opening {
    /// A `remote connect` of a name, which reuses a live link.
    Asked,
    /// A starting daemon reopens a box an earlier one had connected (see
    /// [`RemoteConnector::transport`]).
    ///
    /// [`RemoteConnector::transport`]: crate::integrations::RemoteConnector::transport
    Restored,
    /// A `remote connect` with a pairing code just paired with the box. It
    /// gets a new link, and only as a box paired peer to peer.
    Paired,
}

/// One `connect`ed box: the link, its mirror and its syncs.
pub(crate) struct HostConn {
    name: String,
    kind: &'static str,
    /// What `remote_hosts.address` records: the name for SSH and command
    /// boxes, `p2p:` and the key's short form for a box paired peer to peer.
    address: String,
    /// The key of a box paired peer to peer, whose connection's path `remote
    /// ls` shows.
    peer: Option<PeerId>,
    /// For a box paired peer to peer: how its link stopped, which forgets a
    /// throwaway box that stayed away and stores a refusal.
    outcome: Option<PeerOutcome>,
    state: watch::Receiver<LinkState>,
    registry: ClientRegistry,
    link: tokio::sync::Mutex<Option<Link>>,
    cancel: CancellationToken,
    board: Arc<PromptBoard>,
    view: Mutex<mirror::View>,
    /// Makes the mirror reconcile now, for a local spawn waiting on a port.
    wake: tokio::sync::Notify,
    /// Waited for on close, so this host's listeners are gone afterwards.
    mirror_task: Mutex<Option<JoinHandle<()>>>,
    /// [`watch_link`], waited for on close, so a disconnect that clears
    /// `remote_hosts.wanted` comes after its last record of a connection.
    watch_task: Mutex<Option<JoinHandle<()>>>,
    /// Sync status by `lane:unit#index`.
    syncs: Mutex<BTreeMap<String, Value>>,
    /// Destination hashes by sync key, reused while files keep size and mtime.
    hashes: Mutex<HashMap<String, HashCache>>,
    /// The [`HostConn::findings`] messages last sent as `remote.warning`
    /// events, by code ([`Inner::announce_findings`]).
    warnings: Mutex<BTreeMap<&'static str, String>>,
    /// Place in connect order: a box with a lower serial connected earlier and
    /// keeps the hostnames a later box also claims.
    serial: u64,
    /// What the box said about itself in its latest handshake, kept while it
    /// reconnects. Read only through [`HostConn::handshake`], which takes a
    /// connected box's from its session.
    info: Mutex<BoxInfo>,
    /// The box's version label (`devlanes 0.5.0 (linger off)`) from its latest
    /// handshake, kept while it reconnects like `info`.
    label: Mutex<String>,
    /// The `proxy_port_in_use` message while the proxy cannot serve the box's
    /// HTTPS port.
    proxy_port: Mutex<Option<String>>,
    /// Set once [`watch_link`] wrote a connection of this link to
    /// `remote_hosts`, which makes the box wanted.
    recorded: watch::Sender<bool>,
    /// The assignment version the mirror last reconciled with.
    applied: watch::Sender<u64>,
    /// When the live session started (Unix ms); `None` while not connected.
    connected_since: Mutex<Option<u64>>,
    /// Woken when the registry, the mirror view or a sync changed;
    /// [`announce_changes`] turns bursts of wakes into one [`wire::MIRROR_EVENT`].
    changed: tokio::sync::Notify,
    /// [`announce_changes`], waited for on close.
    announce_task: Mutex<Option<JoinHandle<()>>>,
    /// A code from `remote connect --code`, for the next time the box asks
    /// for one; cleared once a session is up and when that `connect` returns,
    /// and never sent past a code's lifetime, so a stale code never goes out
    /// (a wrong code voids the box's other codes).
    code: pairing::GivenCode,
    /// The unit logs `remote.logs` followers read from this box ([`logs`]).
    logs: logs::Feeds,
}

/// What [`HostConn::lane_built`] found about a box lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LaneBuild {
    /// The mirror built it, or the link ended, so nothing is left to wait for.
    Done,
    /// The registry lists no unit of the lane this machine mirrors (no
    /// service, container or external port), so the mirror does not build
    /// it until it has one.
    NothingToMirror,
    /// The time ran out first.
    TimedOut,
}

/// Shortest time between two [`wire::MIRROR_EVENT`]s for one box: a start on
/// the box changes many units, and each reconcile would announce it again.
const MIRROR_EVENT_EVERY: Duration = Duration::from_millis(250);

impl HostConn {
    /// The live session, if connected.
    fn session(&self) -> Option<BoxSession> {
        live(&self.state.borrow())
    }

    /// Waits up to `limit` for a live session; `None` when the link gave up or
    /// waits for a sign-in or pairing.
    async fn session_within(&self, limit: Duration) -> Option<BoxSession> {
        let mut state = self.state.clone();
        let wait = async {
            loop {
                let (session, over) = {
                    let current = state.borrow_and_update();
                    (
                        live(&current),
                        matches!(
                            *current,
                            LinkState::Failed { .. }
                                | LinkState::Stopped
                                | LinkState::NeedsAuth { .. }
                                | LinkState::NeedsPairing { .. }
                        ),
                    )
                };
                if session.is_some() || over {
                    return session;
                }
                if state.changed().await.is_err() {
                    return None;
                }
            }
        };
        tokio::time::timeout(limit, wait).await.ok().flatten()
    }

    /// Why the link is down, while it retries, waits for a sign-in or
    /// pairing, or after it failed.
    fn link_error(&self) -> Option<String> {
        match &*self.state.borrow() {
            LinkState::Retrying { error, .. }
            | LinkState::NeedsAuth { error }
            | LinkState::Failed { error } => Some(self.shown(error)),
            LinkState::NeedsPairing { error, .. } => Some(self.pairing_error(error)),
            _ => None,
        }
    }

    /// A link state's reason as this box's messages carry it. For a box
    /// paired peer to peer, it is without what [`peer_link::clean_reason`]
    /// drops: its close reasons and decode errors may hold text the box
    /// chose. For other boxes it is as it is.
    fn shown(&self, error: &str) -> String {
        if self.kind == P2P {
            peer_link::clean_reason(error)
        } else {
            error.to_owned()
        }
    }

    /// The reason of a link waiting for pairing. For a box paired peer to
    /// peer it is this daemon's own text: the transport's is about short
    /// codes.
    fn pairing_error(&self, error: &str) -> String {
        if self.kind == P2P {
            p2p_pairing_needed(&self.name)
        } else {
            error.to_owned()
        }
    }

    /// True once the link stopped for good, so `connect` must start a new one.
    fn ended(&self) -> bool {
        matches!(
            *self.state.borrow(),
            LinkState::Failed { .. } | LinkState::Stopped
        )
    }

    /// True while the link waits for a person to sign in again.
    fn needs_auth(&self) -> bool {
        matches!(*self.state.borrow(), LinkState::NeedsAuth { .. })
    }

    /// True while the link waits for a person to pair this machine with the
    /// box again.
    fn needs_pairing(&self) -> bool {
        matches!(*self.state.borrow(), LinkState::NeedsPairing { .. })
    }

    /// True once nothing of the box stays mirrored here: the link stopped
    /// for good, or the box refused this machine's token, which emptied the
    /// registry. A link waiting for a sign-in, or for a first pairing, keeps
    /// its mirror.
    fn mirror_dropped(&self) -> bool {
        matches!(
            *self.state.borrow(),
            LinkState::Failed { .. }
                | LinkState::Stopped
                | LinkState::NeedsPairing {
                    reason: PairingReason::Invalid | PairingReason::Revoked,
                    ..
                }
        )
    }

    /// True when the link of a box paired peer to peer failed because the
    /// box refused this machine's key, as after `daemon revoke` there, also
    /// when an earlier link saw the refusal ([`peer_link::PeerTransport`]).
    fn p2p_refused(&self) -> bool {
        self.outcome
            .as_ref()
            .is_some_and(|outcome| outcome.refused.load(Ordering::SeqCst))
            && matches!(*self.state.borrow(), LinkState::Failed { .. })
    }

    /// Makes a link that makes one attempt retry like any other
    /// ([`Link::keep_retrying`]).
    async fn keep_retrying(&self) {
        if let Some(link) = self.link.lock().await.as_ref() {
            link.keep_retrying();
        }
    }

    /// Makes a link waiting for a sign-in, a pairing or its next attempt try
    /// again, now that a CLI can answer its prompts, gave a code or asked to
    /// connect. Does nothing otherwise; true when it resumed the link.
    async fn resume(&self) -> bool {
        self.resume_unless_sent(None).await
    }

    /// [`Self::resume`] for a `connect` that gave `code`. Once an attempt
    /// took that code, the link's state is the box's answer to it, such as a
    /// refusal, and resuming would replace that answer with a new attempt
    /// that has no code. The check runs under the code's lock, so no attempt
    /// takes the code between the check and the resume.
    async fn resume_unless_sent(&self, code: Option<&str>) -> bool {
        let link = self.link.lock().await;
        let resumed = {
            let slot = lock(&self.code);
            let sent =
                code.is_some_and(|code| !slot.as_ref().is_some_and(|(held, _)| held == code));
            !sent && link.as_ref().is_some_and(Link::resume)
        };
        if resumed {
            tracing::info!(host = %self.name, "retrying a box now, as a client asked");
        }
        resumed
    }

    /// Waits, at most `limit`, for the attempt in flight when a `connect` CLI
    /// attached, and resumes the link once if that attempt ended needing a
    /// sign-in, or pairing with nobody having given a code: it may have asked
    /// its prompt before the CLI was there, as an attempt of a restore that a
    /// `remote connect` right after a daemon restart catches. The CLI stays
    /// registered meanwhile, so the next attempt asks it. A refused code is
    /// not tried again: the box voided its codes, and `connect` reports why.
    async fn resume_after_attempt(&self, limit: Duration) {
        let mut state = self.state.clone();
        let attempt = async {
            state
                .wait_for(|state| !matches!(state, LinkState::Connecting { .. }))
                .await
                .is_ok_and(|state| {
                    matches!(
                        *state,
                        LinkState::NeedsAuth { .. }
                            | LinkState::NeedsPairing { refused: false, .. }
                    )
                })
        };
        if matches!(tokio::time::timeout(limit, attempt).await, Ok(true)) {
            self.resume().await;
        }
    }

    /// The error `connect` answers with for a link that failed for good or
    /// waits for a sign-in or pairing; `None` otherwise.
    fn stuck(&self) -> Option<RpcError> {
        match &*self.state.borrow() {
            LinkState::Failed { error } => Some(remote_failed(&self.name, self.shown(error))),
            LinkState::NeedsAuth { error } => {
                Some(remote_needs_auth(&self.name, self.shown(error)))
            }
            LinkState::NeedsPairing {
                error, retry_at, ..
            } => Some(remote_needs_pairing(
                &self.name,
                self.kind,
                self.pairing_error(error),
                *retry_at,
            )),
            _ => None,
        }
    }

    /// Resolves when the link stops or needs a sign-in or pairing again:
    /// `Err` carries a permanent failure or what the person has to do.
    async fn finished(&self) -> Result<(), RpcError> {
        let mut state = self.state.clone();
        loop {
            if matches!(*state.borrow_and_update(), LinkState::Stopped) {
                return Ok(());
            }
            if let Some(error) = self.stuck() {
                return Err(error);
            }
            if state.changed().await.is_err() {
                return Ok(());
            }
        }
    }

    /// Waits until connected, stopped or waiting for a sign-in or pairing, at
    /// most `limit`.
    async fn settled(&self, limit: Duration) {
        let mut state = self.state.clone();
        let wait = async {
            loop {
                let done = matches!(
                    *state.borrow_and_update(),
                    LinkState::Connected(_)
                        | LinkState::Failed { .. }
                        | LinkState::NeedsAuth { .. }
                        | LinkState::NeedsPairing { .. }
                        | LinkState::Stopped
                );
                if done || state.changed().await.is_err() {
                    return;
                }
            }
        };
        let _ = tokio::time::timeout(limit, wait).await;
    }

    /// Waits, at most [`RECORD_WAIT`], until a connected link's connection is
    /// in `remote_hosts`, so a daemon restarted right after `connect` reports
    /// it connected still restores the box. Returns at once when not connected.
    async fn record_written(&self) {
        if self.session().is_none() {
            return;
        }
        let mut recorded = self.recorded.subscribe();
        let _ = tokio::time::timeout(RECORD_WAIT, recorded.wait_for(|done| *done)).await;
    }

    /// Waits, at most `limit`, until the mirror built routes for box lane
    /// `lane`. The registry holds a new session's lanes before the link
    /// counts as connected, but the assignment counts a lane only once the
    /// mirror built it, in its next reconcile.
    pub(super) async fn lane_built(&self, lane: &str, limit: Duration) -> LaneBuild {
        // Subscribed before the first look: a reconcile that ends after it wakes the loop.
        let mut applied = self.applied.subscribe();
        let wait = async {
            loop {
                if self.ended() || lock(&self.view).built.contains(lane) {
                    return LaneBuild::Done;
                }
                let registry = self.registry.current();
                let listed = mirror::mirrorable_units(&registry)
                    .any(|unit| mirror::lane_ref(&unit.key.lane) == lane);
                if !listed {
                    return LaneBuild::NothingToMirror;
                }
                // The sender lives as long as `self`, so this never fails.
                if applied.changed().await.is_err() {
                    return LaneBuild::Done;
                }
            }
        };
        tokio::time::timeout(limit, wait)
            .await
            .unwrap_or(LaneBuild::TimedOut)
    }

    /// `remote.state` payload for the current state, with the command that
    /// resumes a link waiting for a sign-in or pairing as `fix`.
    fn state_json(&self) -> Value {
        let mut value = describe(&self.state.borrow());
        if let Some(map) = value.as_object_mut() {
            if let Some(error) = map.get("error").and_then(Value::as_str) {
                let shown = if map.get("state").and_then(Value::as_str) == Some("needs_pairing") {
                    self.pairing_error(error)
                } else {
                    self.shown(error)
                };
                map.insert("error".into(), json!(shown));
            }
            if let Some(server) = map.get("server").and_then(Value::as_str) {
                let shown = self.label_of(server);
                map.insert("server".into(), json!(shown));
            }
            map.insert("host".into(), json!(self.name));
            if self.p2p_refused() {
                map.insert("revoked".into(), json!(true));
            }
            match map.get("state").and_then(Value::as_str) {
                Some("needs_auth") => {
                    map.insert("fix".into(), json!(sign_in_command(&self.name)));
                }
                Some("needs_pairing") => {
                    map.insert("fix".into(), json!(pair_command(&self.name, self.kind)));
                }
                _ => {}
            }
        }
        value
    }

    /// The box's handshake info and version label: the live session's as soon
    /// as the link state is connected, else the latest session's, kept while
    /// it reconnects. Read from the session itself, so nothing that reads a
    /// connected box's handshake waits for [`watch_link`] to copy it. The only
    /// reader of `info` and `label`.
    fn handshake(&self) -> (BoxInfo, String) {
        let (mut info, label) = match &*self.state.borrow() {
            LinkState::Connected(session) => {
                (session.box_info().clone(), self.label_of(session.server()))
            }
            _ => (lock(&self.info).clone(), self.label_of(&lock(&self.label))),
        };
        // The port range is text the box sent too, shown in `remote ls` and
        // in the `ports_range_overlap` message.
        info.ports_range = info.ports_range.map(|range| self.label_of(&range));
        (info, label)
    }

    /// Text a box sent about itself, such as its version label `server`,
    /// as shown and stored. For a box paired peer to peer, it is without
    /// control and format characters and at most `MAX_CLIENT_TEXT` bytes:
    /// any machine that holds the key in a pairing code can send it. For
    /// other boxes it is as it is.
    fn label_of(&self, server: &str) -> String {
        if self.kind == P2P {
            feed::clean(server)
        } else {
            server.to_owned()
        }
    }

    /// Version, linger and port range findings about the box by code, from
    /// its handshake and the ranges of the other `boxes`, each as message and
    /// the extra fields of its `remote.warning` event. What `remote ls` shows
    /// and [`Inner::announce_findings`] sends.
    fn findings(&self, boxes: &[Arc<HostConn>]) -> BTreeMap<&'static str, (String, Value)> {
        let (_, label) = self.handshake();
        // Before its first handshake nothing is known about the box.
        let mut findings: BTreeMap<&'static str, (String, Value)> = if label.is_empty() {
            BTreeMap::new()
        } else {
            label_warnings(&label)
                .into_iter()
                .map(|(code, message)| (code, (message, json!({}))))
                .collect()
        };
        if let Some(finding) = range_overlap(self, boxes) {
            findings.insert(RANGE_OVERLAP, finding);
        }
        findings
    }

    /// State plus what is mirrored, for `connect`, `remote ls` and `status`.
    /// `boxes` are the connections to every box, whose `ports.range` this
    /// box's may overlap.
    fn status_json(&self, boxes: &[Arc<HostConn>]) -> Value {
        let mut value = self.state_json();
        // A failed link keeps its last registry, but mirrors none of it.
        let lanes = if self.ended() {
            0
        } else {
            self.registry.current().lanes().count()
        };
        let view = lock(&self.view).clone();
        let syncs: Vec<Value> = lock(&self.syncs).values().cloned().collect();
        let mut warnings: Vec<String> = self
            .findings(boxes)
            .into_values()
            .map(|(message, _)| message)
            .collect();
        warnings.extend(lock(&self.proxy_port).clone());
        warnings.extend(view.warnings());
        let https_port = self.handshake().0.https_port;
        if let Some(map) = value.as_object_mut() {
            map.insert("transport".into(), json!(self.kind));
            map.insert("https_port".into(), json!(https_port));
            map.insert("lanes".into(), json!(lanes));
            map.insert("ports".into(), json!(view.ports_json()));
            map.insert(
                "routes".into(),
                json!(
                    view.routes
                        .iter()
                        .map(|route| json!({"host": route.host, "port": route.port, "lane": route.lane, "unit": route.unit}))
                        .collect::<Vec<_>>()
                ),
            );
            map.insert("skipped_lanes".into(), json!(view.skipped));
            map.insert("skipped_hosts".into(), json!(view.refused_hosts));
            map.insert("syncs".into(), json!(syncs));
            map.insert("warnings".into(), json!(warnings));
        }
        value
    }

    /// Stops reconnecting, closes the session and waits until this host's
    /// listeners and routes are gone.
    async fn close(&self) {
        self.cancel.cancel();
        let link = self.link.lock().await.take();
        if let Some(link) = link {
            link.shutdown().await;
        }
        let mirror = lock(&self.mirror_task).take();
        if let Some(mirror) = mirror {
            let _ = mirror.await;
        }
        let watcher = lock(&self.watch_task).take();
        if let Some(watcher) = watcher {
            let _ = watcher.await;
        }
        let announcer = lock(&self.announce_task).take();
        if let Some(announcer) = announcer {
            let _ = announcer.await;
        }
    }

    /// Asks for a [`wire::MIRROR_EVENT`]: what `host.list` shows of the box
    /// changed.
    fn mark_changed(&self) {
        self.changed.notify_one();
    }

    /// The `host.list` entry: [`HostConn::status_json`] plus what a client
    /// needs to show the box without asking anything else. Routes get the
    /// `url` to open here (`https_port` is this machine's proxy port) and their
    /// `state`, `daemon_version` is the handshake label once there was a
    /// handshake, and while the link has not ended the entry carries the box's
    /// `registry` (lanes and units with states, ports and hostnames), its
    /// handshake info under `box`, `connected_since_ms`, the name `suffixes`
    /// box hostnames must end in and the extra HTTPS port opened for the box
    /// (`proxy.box_port`, `open` when it is served). `boxes` as in
    /// [`HostConn::status_json`].
    fn list_json(
        &self,
        boxes: &[Arc<HostConn>],
        https_port: Option<u16>,
        suffixes: &[String],
        box_port_open: bool,
    ) -> Value {
        let mut value = self.status_json(boxes);
        let routes: Vec<Value> = lock(&self.view)
            .routes
            .iter()
            .map(|route| {
                // Wildcards have no single address to open.
                let url = (!route.host.contains('*'))
                    .then(|| devlanes_resolve::https_url(&route.host, https_port));
                json!({
                    "host": route.host,
                    "port": route.port,
                    "lane": route.lane,
                    "unit": route.unit,
                    "url": url,
                    "state": crate::routes::route_state(&route.status),
                })
            })
            .collect();
        let (info, label) = self.handshake();
        let version = label_version(&label).map(str::to_owned);
        let box_port = info.https_port.filter(|port| Some(*port) != https_port);
        let Some(map) = value.as_object_mut() else {
            return value;
        };
        map.insert("routes".into(), json!(routes));
        map.insert(
            "connected_since_ms".into(),
            json!(*lock(&self.connected_since)),
        );
        // `remote_hosts` gets it only after the handshake, which may be a
        // newer release than the row.
        if !label.is_empty() {
            map.insert("daemon_version".into(), json!(label));
        }
        if self.ended() {
            return value;
        }
        map.insert("registry".into(), json!(self.registry.current().snapshot()));
        map.insert(
            "box".into(),
            json!({
                "version": version,
                "label": (!label.is_empty()).then_some(label),
                "https_port": info.https_port,
                "ports_range": info.ports_range,
            }),
        );
        map.insert("suffixes".into(), json!(suffixes));
        map.insert(
            "proxy".into(),
            json!({
                "https_port": https_port,
                "box_port": box_port,
                "open": box_port.is_some() && box_port_open,
            }),
        );
        value
    }
}

/// The session of a connected state that has not ended yet.
fn live(state: &LinkState) -> Option<BoxSession> {
    match state {
        LinkState::Connected(session) if session.end().is_none() => Some(session.clone()),
        _ => None,
    }
}

/// Machine-readable link state.
fn describe(state: &LinkState) -> Value {
    match state {
        LinkState::Connecting { attempt } => json!({"state": "connecting", "attempt": attempt}),
        LinkState::Connected(session) => json!({"state": "connected", "server": session.server()}),
        LinkState::Retrying { delay, error } => json!({
            "state": "reconnecting",
            "retry_in_ms": u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
            "error": error,
        }),
        LinkState::NeedsAuth { error } => json!({"state": "needs_auth", "error": error}),
        LinkState::NeedsPairing {
            error,
            retry_at,
            reason,
            ..
        } => {
            let mut value = json!({
                "state": "needs_pairing",
                "error": error,
                "pairing_retry_at_ms": retry_at.map(unix_ms),
            });
            if *reason == PairingReason::Revoked {
                value["revoked"] = json!(true);
            }
            value
        }
        LinkState::Failed { error } => json!({"state": "failed", "error": error}),
        LinkState::Stopped => json!({"state": "stopped"}),
    }
}

/// The command that signs in to `host` again and resumes its link.
fn sign_in_command(host: &str) -> String {
    format!("devlanes remote connect {host}")
}

/// The command that pairs with `host`, reached over `kind`, again. It uses
/// the short code `devlanes daemon pair --short` printed on the box. A box
/// paired peer to peer takes a new pairing code, which pairs it under its
/// name.
fn pair_command(host: &str, kind: &str) -> String {
    if kind == P2P {
        return format!(
            "devlanes daemon pair on {host}, then devlanes remote connect <pairing-code>"
        );
    }
    format!(
        "devlanes daemon pair --short on {host}, then devlanes remote connect {host} --code <code>"
    )
}

/// `time` in milliseconds since the Unix epoch.
fn unix_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `host_not_connected`: `disconnect` named a box without a `connect`.
fn not_connected(host: &str) -> RpcError {
    RpcError::new("host_not_connected", json!({"host": host}), 4)
}

/// `port_mirrored`: a local service needs a port that the mirror of box `host`
/// holds for its unit `unit` (`project@lane:unit`).
fn port_mirrored(host: &str, port: u16, unit: &str) -> RpcError {
    RpcError::new(
        "port_mirrored",
        json!({
            "port": port,
            "host": host,
            "unit": unit,
            "message": format!(
                "port {port} is mirrored from box {host} for {unit}; stop {unit} on the box or run `devlanes remote disconnect {host}`"
            ),
        }),
        1,
    )
}

/// `remote_failed`: the link failed.
fn remote_failed(host: &str, message: impl std::fmt::Display) -> RpcError {
    RpcError::new(
        "remote_failed",
        json!({"host": host, "message": message.to_string()}),
        4,
    )
}

/// The transport name `remote_hosts` records for a box reached by a command.
const COMMAND: &str = "command";

/// `box_command_missing`: a restored box was reached by a command that the
/// user config no longer lists, so the restore does not try ssh instead.
fn command_missing(host: &str) -> RpcError {
    RpcError::new(
        "box_command_missing",
        json!({
            "host": host,
            "message": format!(
                "the user config no longer has remote.boxes.{host}.command for box {host}. Add it \
                 back and run `devlanes remote connect {host}`, or run `devlanes remote disconnect \
                 {host}`"
            ),
        }),
        1,
    )
}

/// The transport name `remote_hosts` records for a box paired peer to peer.
const P2P: &str = "p2p";

/// `box_pairing_missing`: a restored box was paired peer to peer, and this
/// machine no longer has that pairing. The restore does not try SSH
/// instead.
pub(super) fn pairing_missing(host: &str) -> RpcError {
    RpcError::new(
        "box_pairing_missing",
        json!({
            "host": host,
            "message": format!(
                "this machine no longer has the pairing with box {host}. To pair again, run \
                 `devlanes daemon pair` on the box, then `devlanes remote connect \
                 <pairing-code>` here. To stop connecting to it, run `devlanes remote disconnect \
                 {host}`."
            ),
        }),
        1,
    )
}

/// `box_name_ambiguous`: `host` is both a box paired peer to peer and an entry
/// of `remote.boxes`, and neither may win without a word. `paired_name`
/// is the paired box's name, the same as `name` here.
fn name_ambiguous(host: &str) -> RpcError {
    RpcError::new(
        "box_name_ambiguous",
        json!({
            "name": host,
            "paired_name": host,
            "message": format!(
                "{host} is both a box paired peer to peer and an entry of remote.boxes in the user \
                 config. Rename the remote.boxes entry. Or forget the paired box and pair with it \
                 again, with a new pairing code and `--name`."
            ),
        }),
        1,
    )
}

/// `box_name_ambiguous` for `host`, which differs only in case from
/// `paired`, a box paired peer to peer: on a file system that ignores case
/// the two would share a sync directory, so `host` is not reached at all.
/// The way to the other machine depends on whether `host` names a
/// `remote.boxes` entry, `configured` being its key as the config spells
/// it, or an SSH destination.
fn case_ambiguous(host: &str, paired: &str, configured: Option<&str>) -> RpcError {
    let other = match configured {
        Some(entry) => {
            format!("to reach the remote.boxes entry {entry}, rename it in the user config")
        }
        None => format!(
            "to reach {host} over SSH, use another name for it, such as `<your user>@{host}` or \
             a second `Host` entry in `~/.ssh/config`"
        ),
    };
    RpcError::new(
        "box_name_ambiguous",
        json!({
            "name": host,
            "paired_name": paired,
            "message": format!(
                "{host} differs only in case from {paired}, a box paired peer to peer here, and the \
                 two would share one sync directory. `devlanes remote connect {paired}` reaches \
                 the paired box; {other}"
            ),
        }),
        1,
    )
}

/// What a box paired peer to peer that needs pairing again says, in place of
/// the transport's text, which is about codes.
fn p2p_pairing_needed(host: &str) -> String {
    format!(
        "box {host} no longer accepts this machine's pairing. Run `devlanes daemon pair` on the \
         box, then `devlanes remote connect <pairing-code>` here."
    )
}

/// `remote_hosts.address` of a box paired peer to peer with key `key`: `p2p:`
/// and the key's first 8 hex digits, as `PeerId::short` shows it.
fn p2p_address(key: &str) -> String {
    format!("p2p:{}", key.get(..8).unwrap_or(key))
}

/// The `path` of a connection paired peer to peer in `remote ls` and
/// `remote.clients`: `{kind, address, scope, relay, rtt_ms}`. A connection
/// without a selected path gets no `path` key.
fn path_json(path: &PeerPath) -> Value {
    json!({
        "kind": path.kind.code(),
        "address": path.address.map(|address| address.to_string()),
        "scope": path.address.map(|address| AddrScope::of(address.ip()).code()),
        "relay": path.relay,
        "rtt_ms": path.rtt_ms,
    })
}

/// One line for a failure nobody waits for, such as a restore's: its message
/// and, for a `config_error`, the file and line it is about.
fn error_text(error: &RpcError) -> String {
    let data = &error.data;
    let message = data
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| format!("{}: {data}", error.code), str::to_owned);
    match (
        data.get("file").and_then(Value::as_str),
        data.get("line")
            .and_then(Value::as_u64)
            .filter(|line| *line > 0),
    ) {
        (Some(file), Some(line)) => format!("{file} is invalid at line {line}: {message}"),
        (Some(file), None) if error.code == "config_error" => {
            format!("{file} is invalid: {message}")
        }
        _ => message,
    }
}

/// `remote_needs_auth`: the link waits for a person to sign in again, with
/// the command that does it as `fix`.
fn remote_needs_auth(host: &str, message: impl std::fmt::Display) -> RpcError {
    RpcError::new(
        "remote_needs_auth",
        json!({"host": host, "message": message.to_string(), "fix": sign_in_command(host)}),
        4,
    )
}

/// `remote_needs_pairing`: the box serves only paired clients and took no
/// token or code from this machine, with the commands that pair it, reached
/// over `kind`, as `fix` and, after too many wrong codes, when the box takes
/// codes again; for a box paired peer to peer also `transport`.
fn remote_needs_pairing(
    host: &str,
    kind: &str,
    message: impl std::fmt::Display,
    retry_at: Option<SystemTime>,
) -> RpcError {
    let mut data = json!({
        "host": host,
        "message": message.to_string(),
        "fix": pair_command(host, kind),
        "retry_at_ms": retry_at.map(unix_ms),
    });
    // Only for a box paired peer to peer, so the answer for SSH and command
    // boxes stays as it was.
    if kind == P2P {
        data["transport"] = json!(P2P);
    }
    RpcError::new("remote_needs_pairing", data, 4)
}

/// `connect` parameters: `host`, or a `p2p_code` and an optional `name`.
/// Not `Debug`: `code` and `p2p_code` hold secrets.
#[derive(Deserialize)]
struct ConnectParams {
    #[serde(default)]
    host: String,
    #[serde(default)]
    background: bool,
    /// A short pairing code from `devlanes daemon pair --short` on the box.
    #[serde(default)]
    code: Option<String>,
    /// A pairing code from `devlanes daemon pair` on the box. This machine
    /// pairs with the box it names before connecting.
    #[serde(default)]
    p2p_code: Option<String>,
    /// The name to keep a box paired peer to peer under.
    #[serde(default)]
    name: Option<String>,
    /// A link this request opens makes one attempt (`Link::spawn_once`).
    /// Without it, a link still on its one attempt goes back to retrying.
    #[serde(default)]
    once: bool,
}

/// `disconnect` parameters; no host means every box.
#[derive(Debug, Default, Deserialize)]
struct DisconnectParams {
    #[serde(default)]
    host: Option<String>,
    /// Also forget the pairing of `host`, a box paired peer to peer.
    #[serde(default)]
    forget: bool,
}

/// Where the box lists a client: under its id, so a reconnect replaces the
/// entry its dropped connection left, or apart when it sent no id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ClientKey {
    Id(String),
    Anonymous(u64),
}

/// Drops the code a `connect` gave once that request returns or its CLI
/// detaches, unless a later `connect` gave another one meanwhile.
struct ForgetCode {
    slot: pairing::GivenCode,
    code: String,
}

impl Drop for ForgetCode {
    /// Clears the slot when it still holds this code.
    fn drop(&mut self) {
        let mut slot = lock(&self.slot);
        if slot.as_ref().is_some_and(|(code, _)| *code == self.code) {
            *slot = None;
        }
    }
}

/// Clears a flag when dropped, however the code holding it ends.
struct ClearOnDrop<'a>(&'a AtomicBool);

impl Drop for ClearOnDrop<'_> {
    /// Sets the flag to false.
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// Removes a tunnel from the box's client list when its registry feed ends.
struct ClientGuard {
    engine: Arc<Inner>,
    key: ClientKey,
    serial: u64,
    /// Cancelled by `daemon revoke` to end the feed, and with it the session.
    revoked: CancellationToken,
}

impl Drop for ClientGuard {
    /// Forgets the tunnel, unless a newer connection of the same client
    /// replaced its entry.
    fn drop(&mut self) {
        lock(&self.engine.remote.feeds).remove(&self.serial);
        let removed = {
            let mut clients = lock(&self.engine.remote.clients);
            let current = clients
                .get(&self.key)
                .is_some_and(|(serial, _)| *serial == self.serial);
            current && clients.remove(&self.key).is_some()
        };
        if removed {
            self.engine.clients_changed();
        }
    }
}

/// Names ssh accepts as destinations; a leading `-` would read as an option.
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && !host.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// `$DEVLANES_HOME/sync/<host>`, the folder every sync of box `host` lands
/// in: one validated path name under the sync root, never the root itself.
fn sync_box_dir(home: &Path, host: &str) -> Result<PathBuf, String> {
    let host = host.replace('/', "_");
    // Windows stores the host, which is what the user typed (`ssh://box:2222`
    // suits ssh), under its encoded file name; Unix keeps it as it is. The
    // encoding would turn `..` into a plain name, so that is refused first.
    #[cfg(windows)]
    let host = match host.as_str() {
        "." | ".." => return Err(format!("the box sent an unusable host name {host:?}")),
        _ => devlanes_core::paths::name_on_disk(&host).into_owned(),
    };
    if host.contains('/') || RelPath::new(&host).is_err() {
        return Err(format!("the box sent an unusable host name {host:?}"));
    }
    Ok(home.join("sync").join(host))
}

/// `$DEVLANES_HOME/sync/<host>/<project>/<lane>/<leaf>` for a box sync entry.
///
/// Every component is a single validated path name, so nothing the box sends can
/// point the destination elsewhere; the box's own `to` is never used.
fn sync_destination(home: &Path, host: &str, entry: &SyncEntry) -> Result<PathBuf, String> {
    let mut path = sync_box_dir(home, host)?;
    for (what, part) in [
        ("project", entry.project.as_str()),
        ("lane", entry.lane.as_str()),
        ("folder", entry.leaf.as_str()),
    ] {
        let valid = !part.contains('/') && RelPath::new(part).is_ok();
        if !valid {
            return Err(format!("the box sent an unusable {what} name {part:?}"));
        }
        path.push(part);
    }
    Ok(path)
}

impl Inner {
    /// `connect`: creates (or reuses) the box's link, then streams `remote.state`
    /// events until the CLI detaches. The connection lives in the daemon either way;
    /// `background` only returns once the first attempt settled and, when it
    /// connected, the connection is recorded. A `code` is kept for the next
    /// time the box asks for one, and dropped when the link is up already and
    /// when this request returns or its CLI detaches. A `p2p_code` pairs
    /// with its box first ([`Inner::pair_p2p`]). The request then connects
    /// the name the box is kept under, with a new link.
    pub(crate) async fn connect_method(
        self: &Arc<Self>,
        value: Value,
        session: &Session,
    ) -> Result<Value, RpcError> {
        let mut args: ConnectParams = required(value)?;
        let mut held = None;
        let mut paired_as = None;
        // A pairing code names its box, and takes no short code.
        let opening = match args.p2p_code.take() {
            Some(p2p_code) if args.host.is_empty() && args.code.is_none() => {
                let asked = args.name.is_some();
                let paired = self.pair_p2p(&p2p_code, args.name.take()).await?;
                paired_as = Some(json!({
                    "name": paired.name,
                    "kept": paired.kept,
                    "name_ignored": paired.kept && asked,
                    "held_by_pairing": paired.held_by_pairing,
                }));
                args.host = paired.name;
                held = Some(paired.connecting);
                Opening::Paired
            }
            Some(_) => {
                return Err(RpcError::new(
                    "bad_request",
                    json!({"message": "`p2p_code` cannot be sent with `host` or `code`"}),
                    2,
                ));
            }
            None if args.name.is_some() => {
                return Err(RpcError::new(
                    "bad_request",
                    json!({"message": "`name` is only taken with a `p2p_code`"}),
                    2,
                ));
            }
            None => Opening::Asked,
        };
        // Before anything echoes the host back or dials it.
        if let Some(error) = peer_link::p2p_code_as_host(&args.host) {
            return Err(error);
        }
        if !valid_host(&args.host) {
            return Err(RpcError::new(
                "bad_request",
                json!({"message": "invalid host", "host": args.host}),
                2,
            ));
        }
        let code = args.code.filter(|code| !code.trim().is_empty());
        if code.is_some() && self.is_peer_box(&args.host).await? {
            return Err(RpcError::new(
                "bad_request",
                json!({
                    "host": args.host,
                    "message": format!(
                        "box {} is paired peer to peer and takes no short pairing code. Run \
                         `devlanes daemon pair` on the box, then `devlanes remote connect \
                         <pairing-code>` here.",
                        args.host
                    ),
                }),
                2,
            ));
        }
        // The answer to a pairing says which name the box is kept under.
        let answer = |mut value: Value| {
            if let (Some(paired), Some(map)) = (&paired_as, value.as_object_mut()) {
                map.insert("paired".into(), paired.clone());
            }
            value
        };
        let (conn, _watching) = self
            .ensure_host(
                &args.host,
                Some(session),
                opening,
                held,
                code.clone(),
                args.once,
            )
            .await?;
        let forget = code.map(|code| ForgetCode {
            slot: conn.code.clone(),
            code,
        });
        // Connecting to a box again retries a box HTTPS port that was taken.
        self.reconcile_box_ports().await;
        // This CLI can answer prompts now, so a link waiting for one or for
        // its next attempt goes on, and one still trying may have asked
        // nobody before the CLI attached. A link that already sent this
        // request's code keeps its answer: on a fast box the attempt of a
        // new link can be refused before this line.
        let given = forget.as_ref().map(|forget| forget.code.as_str());
        let in_flight = !conn.resume_unless_sent(given).await
            && matches!(*conn.state.borrow(), LinkState::Connecting { .. });
        if conn.session().is_some() {
            lock(&conn.code).take();
        }
        if args.background {
            if in_flight {
                conn.resume_after_attempt(CONNECT_WAIT).await;
            }
            conn.settled(CONNECT_WAIT).await;
            if let Some(error) = conn.stuck() {
                return Err(error);
            }
            conn.record_written().await;
            return Ok(answer(conn.status_json(&self.remote.all())));
        }
        // Later `connected` events come from `watch_link` after the record.
        conn.record_written().await;
        // Read once the subscription below exists, so a change right after
        // it reaches this CLI too. An attached CLI hears the pairing's name
        // from this first event, since the answer comes only once it detaches.
        let first = |seq| {
            vec![Event {
                seq,
                event: wire::STATE_EVENT.into(),
                data: answer(conn.state_json()),
            }]
        };
        let host = conn.name.clone();
        let mine = move |event: &Event| {
            (event.event == wire::STATE_EVENT || event.event == wire::WARNING_EVENT)
                && event.data.get("host").and_then(Value::as_str) == Some(host.as_str())
        };
        let finished = async {
            if in_flight {
                conn.resume_after_attempt(CONNECT_WAIT).await;
            }
            conn.finished().await
        };
        // Forwarding first, so the first state event goes out before an
        // answer that ends the request.
        tokio::select! {
            biased;
            () = self.bus.forward_from(session, true, first, mine) => Ok(answer(conn.status_json(&self.remote.all()))),
            finished = finished => finished.map(|()| answer(conn.status_json(&self.remote.all()))),
        }
    }

    /// The live connection to `host`, or a new one. A stopped link is closed, with
    /// its listeners, before its replacement starts. `watcher`, the CLI of a
    /// `connect`, gets the link's prompts from before its first attempt until
    /// the returned guard drops. `opening` says why. A link just paired peer
    /// to peer replaces a live one too, so the new link dials what the new
    /// pairing code says. `held` is [`Remotes::connecting`] when the caller
    /// holds it already. `code` is a short pairing code for the next time
    /// the box asks for one. With `once`, a new link makes one attempt. Without it, a
    /// live link on its one attempt goes back to retrying.
    async fn ensure_host(
        self: &Arc<Self>,
        host: &str,
        watcher: Option<&Session>,
        opening: Opening,
        held: Option<tokio::sync::OwnedMutexGuard<()>>,
        code: Option<String>,
        once: bool,
    ) -> Result<(Arc<HostConn>, Option<WatchGuard>), RpcError> {
        let identity = self.client_identity().await?;
        self.load_choices().await;
        let _connecting = match held {
            Some(held) => held,
            None => self.remote.connecting.clone().lock_owned().await,
        };
        // A pairing the box refused fails here, before any link: a new link
        // would fail at once too, but in its own task, so an attached
        // `connect` whose CLI is gone could answer before the link failed.
        // Read under `connecting`, which a new pairing code holds while it
        // clears the refusal.
        if opening == Opening::Asked && self.refused_pairing(host).await? {
            return Err(remote_failed(host, peer_link::refused_text(host)));
        }
        if !once {
            // Before `replace_host` looks at the link: its one attempt has
            // either failed by then, and the link is replaced, or it retries.
            let live = lock(&self.remote.hosts).get(host).cloned();
            if let Some(live) = live {
                live.keep_retrying().await;
            }
        }
        self.replace_host(host, identity, watcher, opening, None, code, once)
            .await
    }

    /// [`Inner::ensure_host`]'s work, with [`Remotes::connecting`] held.
    /// `recorded` is the transport `remote_hosts` holds for a restored box
    /// (see [`Inner::open_host`]). With `once`, a new link makes one attempt.
    #[allow(clippy::too_many_arguments)]
    async fn replace_host(
        self: &Arc<Self>,
        host: &str,
        identity: identity::ClientIdentity,
        watcher: Option<&Session>,
        opening: Opening,
        recorded: Option<&str>,
        code: Option<String>,
        once: bool,
    ) -> Result<(Arc<HostConn>, Option<WatchGuard>), RpcError> {
        let old = {
            let mut hosts = lock(&self.remote.hosts);
            match hosts.get(host) {
                Some(conn) if !conn.ended() && opening != Opening::Paired => {
                    let guard = watcher.map(|session| conn.board.watch(session));
                    if let Some(code) = code {
                        *lock(&conn.code) = Some((code, std::time::Instant::now()));
                    }
                    return Ok((conn.clone(), guard));
                }
                _ => hosts.remove(host),
            }
        };
        if let Some(old) = old {
            old.close().await;
            self.remote.wake_others(old.serial);
            self.announce_findings();
        }
        let (conn, guard) = self
            .open_host(host, identity, watcher, opening, recorded, code, once)
            .await?;
        lock(&self.remote.restore_errors).remove(host);
        Ok((conn, guard))
    }

    /// The id and name this machine sends to boxes, created on first use.
    /// Failing names the file: `client_identity` with `{message, path}`.
    async fn client_identity(&self) -> Result<identity::ClientIdentity, RpcError> {
        self.remote
            .identity
            .get_or_try_init(|| async {
                let home = self.opts.home.clone();
                let failed = |error: &dyn std::fmt::Display| {
                    RpcError::new(
                        "client_identity",
                        json!({
                            "message": error.to_string(),
                            "path": self.opts.home.join(identity::ID_FILE),
                        }),
                        1,
                    )
                };
                tokio::task::spawn_blocking(move || identity::load(&home))
                    .await
                    .map_err(|error| failed(&error))?
                    .map_err(|error| failed(&error))
            })
            .await
            .cloned()
    }

    /// Starts the link, lists the connection in [`Remotes::hosts`] and starts
    /// the host's watcher and mirror tasks, with `watcher` registered for
    /// prompts and `code` kept for pairing before the link's first attempt.
    /// A box `recorded` as reached by a command fails with
    /// `box_command_missing` when the connector no longer has a command for
    /// it, instead of trying the name as an ssh destination. A name in
    /// `p2p_boxes` is dialed through the peer-to-peer endpoint, pinned to the
    /// stored key ([`peer_link`]); one that is also a `remote.boxes` entry
    /// fails with `box_name_ambiguous`, and one `recorded` as reached that
    /// way, or just paired (`Opening::Paired`), without a pairing left
    /// fails with `box_pairing_missing`. With `once`, the link makes one
    /// attempt ([`Link::spawn_once`]).
    #[allow(clippy::too_many_arguments)]
    async fn open_host(
        self: &Arc<Self>,
        host: &str,
        identity: identity::ClientIdentity,
        watcher: Option<&Session>,
        opening: Opening,
        recorded: Option<&str>,
        code: Option<String>,
        once: bool,
    ) -> Result<(Arc<HostConn>, Option<WatchGuard>), RpcError> {
        let board = Arc::new(PromptBoard::default());
        let prompter = Arc::new(HostPrompter {
            board: board.clone(),
        });
        let code: pairing::GivenCode = Arc::new(Mutex::new(
            code.map(|code| (code, std::time::Instant::now())),
        ));
        // A name paired peer to peer is a P2P box before the connector is
        // asked, so a command or SSH destination of the same name never
        // gets this box's link. A store that cannot be read fails the
        // connect, of every kind of box: asking the connector instead would
        // dial SSH for a P2P name.
        let paired = self
            .store
            .p2p_box(host.to_owned())
            .await
            .map_err(crate::registry::store_error)?;
        let reach = match paired {
            Some(paired) => {
                if self.configured_box(host).await.is_some() {
                    return Err(name_ambiguous(host));
                }
                let attempts = self
                    .peer_attempts(&paired, opening == Opening::Restored)
                    .await?;
                // The box pins this machine's key, so no token or code is
                // ever sent to it; a refused session waits in
                // `needs_pairing` for a new pairing code.
                Reach {
                    outcome: Some(PeerOutcome {
                        pairing: PeerPairing {
                            key: paired.peer_key.clone(),
                            paired_at: paired.paired_at,
                        },
                        ephemeral: paired.ephemeral,
                        gave_up: attempts.gave_up(),
                        refused: attempts.refused(),
                    }),
                    transport: Arc::new(attempts),
                    kind: P2P,
                    address: p2p_address(&paired.peer_key),
                    peer: paired.peer_key.parse().ok(),
                    pairing: None,
                }
            }
            None => {
                // A box paired peer to peer whose row is gone fails closed: its
                // name must never become an SSH destination.
                if recorded == Some(P2P) || opening == Opening::Paired {
                    return Err(pairing_missing(host));
                }
                // The same conflict as a remote.boxes entry of the paired
                // name, so the same error, whichever spelling was asked for.
                if let Some(stored) = self.peer_box_spelled(host).await? {
                    let configured = self.configured_box(host).await;
                    return Err(case_ambiguous(host, &stored, configured.as_deref()));
                }
                let remote = self
                    .integ
                    .remote
                    .transport(host, prompter.clone(), opening == Opening::Restored)
                    .await?;
                if recorded == Some(COMMAND) && remote.kind != COMMAND {
                    return Err(command_missing(host));
                }
                let transport = Arc::new(Attended {
                    inner: remote.transport,
                    board: board.clone(),
                });
                let pairing = Arc::new(pairing::HostPairing {
                    host: host.to_owned(),
                    store: self.store.clone(),
                    prompter,
                    code: code.clone(),
                });
                Reach {
                    transport,
                    kind: remote.kind,
                    address: host.to_owned(),
                    peer: None,
                    pairing: Some(pairing),
                    outcome: None,
                }
            }
        };
        let guard = watcher.map(|session| board.watch(session));
        let mut options = SessionOptions::new(format!("devlanes {}", devlanes_version::VERSION));
        options.client_id = identity.id;
        options.client_name = identity.name;
        options.pairing = reach.pairing;
        let backoff = self.integ.remote.backoff();
        let link = if once {
            Link::spawn_once(reach.transport, options, backoff)
        } else {
            Link::spawn(reach.transport, options, backoff)
        };
        let conn = Arc::new(HostConn {
            name: host.to_owned(),
            kind: reach.kind,
            address: reach.address,
            peer: reach.peer,
            outcome: reach.outcome,
            state: link.state(),
            registry: link.registry().clone(),
            link: tokio::sync::Mutex::new(Some(link)),
            cancel: CancellationToken::new(),
            board,
            view: Mutex::new(mirror::View::default()),
            wake: tokio::sync::Notify::new(),
            mirror_task: Mutex::new(None),
            watch_task: Mutex::new(None),
            syncs: Mutex::new(BTreeMap::new()),
            hashes: Mutex::new(HashMap::new()),
            warnings: Mutex::new(BTreeMap::new()),
            serial: self.remote.next_serial.fetch_add(1, Ordering::Relaxed),
            info: Mutex::new(BoxInfo::default()),
            label: Mutex::new(String::new()),
            proxy_port: Mutex::new(None),
            recorded: watch::Sender::new(false),
            applied: watch::Sender::new(0),
            connected_since: Mutex::new(None),
            changed: tokio::sync::Notify::new(),
            announce_task: Mutex::new(None),
            code,
            logs: logs::Feeds::default(),
        });
        // Listed before the mirror starts: the assignment only sees listed
        // boxes, and a mirror that built its routes before the box was listed
        // would wait for a change that never comes, its lanes neither
        // mirrored nor skipped.
        lock(&self.remote.hosts).insert(host.to_owned(), conn.clone());
        let watcher = tokio::spawn(watch_link(Arc::downgrade(self), conn.clone()));
        *lock(&conn.watch_task) = Some(watcher);
        let mirror = tokio::spawn(mirror::run(Arc::downgrade(self), conn.clone()));
        *lock(&conn.mirror_task) = Some(mirror);
        let announcer = tokio::spawn(announce_changes(Arc::downgrade(self), conn.clone()));
        *lock(&conn.announce_task) = Some(announcer);
        Ok((conn, guard))
    }

    /// `disconnect [host]`: closes one box or all of them, unmirrors them and
    /// clears `remote_hosts.wanted`, so a restarted daemon leaves them alone.
    /// A wanted box without a connection here, such as one whose restore
    /// failed or has not reached it yet, is only forgotten. A throwaway box is
    /// forgotten with its pairing and synced folders, whether it has a link
    /// or is only listed. Its link giving up does the same.
    pub(crate) async fn disconnect_method(
        self: &Arc<Self>,
        value: Value,
    ) -> Result<Value, RpcError> {
        let args: DisconnectParams = crate::engine::params(value)?;
        // A pairing code given as the box is never echoed in `not_connected`.
        if let Some(error) = args.host.as_deref().and_then(peer_link::p2p_code_as_host) {
            return Err(error);
        }
        if args.forget {
            let Some(host) = &args.host else {
                return Err(RpcError::new(
                    "bad_request",
                    json!({"message": "`forget` needs the `host` of a box paired peer to peer"}),
                    2,
                ));
            };
            return self.forget_method(host).await;
        }
        // Held until `wanted` is cleared: a restore checks it under this lock
        // before opening a box, so it either sees the box unwanted or has
        // opened it already, and then the box is closed here.
        let connecting = self.remote.connecting.lock().await;
        let wanted = match self.wanted_hosts().await {
            Ok(wanted) => wanted,
            Err(error) => {
                tracing::warn!(%error, "cannot read the boxes to restore");
                BTreeSet::new()
            }
        };
        // A listed throwaway box with no link is still the user's to
        // disconnect, which forgets it below.
        let throwaway = match &args.host {
            Some(host) => self
                .store
                .p2p_box(host.clone())
                .await
                .map_err(crate::registry::store_error)?
                .is_some_and(|paired| paired.ephemeral),
            None => false,
        };
        let closing: Vec<Arc<HostConn>> = {
            let mut hosts = lock(&self.remote.hosts);
            match &args.host {
                Some(host) => match hosts.remove(host) {
                    Some(conn) => vec![conn],
                    None if wanted.contains(host) || throwaway => Vec::new(),
                    None => return Err(not_connected(host)),
                },
                None => std::mem::take(&mut *hosts).into_values().collect(),
            }
        };
        // All at once: each close waits up to `sync::STOP_WAIT` for its syncs.
        futures_util::future::join_all(closing.iter().map(|conn| conn.close())).await;
        let mut names = BTreeSet::new();
        // Their `stopped` events go out after the forgets below, which add
        // what happened to a throwaway box.
        let mut stopped = BTreeSet::new();
        for conn in closing {
            names.insert(conn.name.clone());
            stopped.insert(conn.name.clone());
            self.remote.wake_others(conn.serial);
        }
        match &args.host {
            Some(host) => {
                names.insert(host.clone());
            }
            None => names.extend(wanted.iter().cloned()),
        }
        // After `close`, which waited for the last record of a connection.
        for name in &names {
            lock(&self.remote.restore_errors).remove(name);
            if let Err(error) = self.store.set_remote_host_wanted(name.clone(), false).await {
                tracing::warn!(%error, host = %name, "a restarted daemon may connect this box again");
            }
            self.forget_choices_of(name).await;
        }
        // A throwaway box the user disconnects is forgotten, with its
        // synced folders: nothing would dial it again, so it would stay
        // listed for good. Its link is closed by now, sync tasks included.
        // Only this request does it; shutdown and a re-pair close links
        // without coming here.
        let (mut forgotten, mut removed_synced, mut kept_synced) =
            (Vec::new(), Vec::new(), Vec::new());
        let mut forgets = BTreeMap::new();
        for name in &names {
            let paired = match self.store.p2p_box(name.clone()).await {
                Ok(paired) => paired,
                Err(error) => {
                    tracing::warn!(%error, host = %name, "cannot read whether a disconnected box is a throwaway one");
                    continue;
                }
            };
            let Some(paired) = paired.filter(|paired| paired.ephemeral) else {
                continue;
            };
            let pairing = PeerPairing {
                key: paired.peer_key,
                paired_at: paired.paired_at,
            };
            let forgot = self.forget_pairing(name, &pairing, true).await;
            if !forgot.deleted {
                // Still paired, so it is listed and can be disconnected again.
                stopped.insert(name.clone());
                forgets.insert(name.clone(), forgot);
                continue;
            }
            match forgot.synced {
                Some(peer_link::Synced::Removed) => {
                    tracing::info!(host = %name, "forgot a throwaway box on disconnect and deleted the folders synced from it");
                    removed_synced.push(name.clone());
                }
                Some(peer_link::Synced::Kept(reason)) => {
                    tracing::info!(host = %name, reason, "forgot a throwaway box on disconnect and kept the folders synced from it");
                    kept_synced.push(json!({"host": name, "reason": reason}));
                }
                _ => tracing::info!(host = %name, "forgot a throwaway box on disconnect"),
            }
            forgotten.push(name.clone());
            // A forgotten box gets its last event also when it had no link.
            stopped.insert(name.clone());
            forgets.insert(name.clone(), forgot);
        }
        drop(connecting);
        for name in &stopped {
            let event = peer_link::stopped_event(name, forgets.get(name));
            self.bus.emit(wire::STATE_EVENT, event);
        }
        let names: Vec<String> = names.into_iter().collect();
        self.announce_findings();
        self.reconcile_box_ports().await;
        self.reassign();
        self.publish_routes();
        // Each list only when it has an entry, so the answer for other boxes
        // stays as it was.
        let mut answer = json!({"disconnected": names});
        if !forgotten.is_empty() {
            answer["forgotten"] = json!(forgotten);
        }
        if !removed_synced.is_empty() {
            answer["removed_synced"] = json!(removed_synced);
        }
        if !kept_synced.is_empty() {
            answer["kept_synced"] = json!(kept_synced);
        }
        Ok(answer)
    }

    /// `remote ls`: boxes known from `remote_hosts` and `p2p_boxes` plus live
    /// connection state, with each live box's registry and mirror view
    /// ([`HostConn::list_json`]).
    /// A wanted box the restore could not open is `failed` with its error,
    /// and so is a box paired peer to peer that refused this machine, with
    /// `revoked`. Every box lists its `chosen_lanes`, and
    /// `yielded_local_lanes` names this machine's stopped lanes whose
    /// hostnames a chosen box lane serves. A throwaway box has `ephemeral:
    /// true`. A connected box has `ping_ms`, and one paired peer to peer its
    /// connection's `path` too.
    pub(crate) async fn host_list(self: &Arc<Self>) -> Result<Value, RpcError> {
        self.load_choices().await;
        let https_port = self.https_port;
        let suffixes = mirror::route_suffixes(self);
        let open_ports = self.remote.box_ports.lock().await.open.clone();
        let stored = self.store.remote_hosts().await.unwrap_or_default();
        let restore_errors = lock(&self.remote.restore_errors).clone();
        let choices = lock(&self.remote.choices).clone();
        let chosen = |host: &str| -> Vec<&String> {
            choices
                .iter()
                .filter(|(_, chosen)| *chosen == host)
                .map(|(lane, _)| lane)
                .collect()
        };
        let mut items: BTreeMap<String, Value> = BTreeMap::new();
        for host in stored {
            let mut item = json!({
                "host": host.name,
                "transport": host.transport,
                "address": host.address,
                "daemon_version": host.daemon_version,
                "last_connected_ms": host.last_connected,
                "state": "disconnected",
            });
            if let Some(error) = restore_errors.get(&host.name) {
                item["state"] = json!("failed");
                item["error"] = json!(error);
            }
            items.insert(host.name.clone(), item);
        }
        // A box paired peer to peer that never connected, or whose row
        // retention deleted, keeps its pairing and is listed with it. Best
        // effort, as the `remote_hosts` read above is: `remote ls` still
        // shows every live link, and the failure is logged. A connect fails
        // closed instead, since there a missing row could mean an SSH dial.
        let paired = self.store.p2p_boxes().await.unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot read the boxes paired peer to peer for remote ls");
            Vec::new()
        });
        // A client asks before a disconnect forgets one of these.
        let throwaway: BTreeSet<String> = paired
            .iter()
            .filter(|paired| paired.ephemeral)
            .map(|paired| paired.name.clone())
            .collect();
        // A pairing the box refused, with no link here, says so as a link
        // for it would, which fails at once.
        let refused: BTreeSet<String> = paired
            .iter()
            .filter(|paired| paired.refused)
            .map(|paired| paired.name.clone())
            .collect();
        for paired in paired {
            items.entry(paired.name.clone()).or_insert_with(|| {
                json!({
                    "host": paired.name,
                    "transport": P2P,
                    "address": p2p_address(&paired.peer_key),
                    "daemon_version": null,
                    "last_connected_ms": null,
                    "state": "disconnected",
                })
            });
        }
        for name in &refused {
            if let Some(item) = items.get_mut(name) {
                item["state"] = json!("failed");
                item["error"] = json!(peer_link::refused_text(name));
                item["revoked"] = json!(true);
            }
        }
        let boxes = self.remote.all();
        for conn in &boxes {
            let box_port_open = conn
                .handshake()
                .0
                .https_port
                .is_some_and(|port| open_ports.contains(&port));
            let mut status = conn.list_json(&boxes, https_port, &suffixes, box_port_open);
            // Read here only: the address is for the user, not for
            // `remote.state` events, logs or errors.
            if let (Some(session), Some(map)) = (conn.session(), status.as_object_mut()) {
                map.insert(
                    "ping_ms".into(),
                    json!(session.round_trip().map(pairing::millis)),
                );
                let path = conn
                    .peer
                    .filter(|_| conn.kind == P2P)
                    .zip(self.integ.peer.as_ref())
                    .and_then(|(key, endpoint)| endpoint.path_to(&key));
                if let Some(path) = path {
                    map.insert("path".into(), path_json(&path));
                }
            }
            if let (Some(stored), Some(map)) = (items.get(&conn.name), status.as_object_mut()) {
                // The live entry's own `daemon_version` wins over the row's.
                for key in ["address", "daemon_version", "last_connected_ms"] {
                    if let Some(value) = stored.get(key) {
                        map.entry(key).or_insert_with(|| value.clone());
                    }
                }
            }
            items.insert(conn.name.clone(), status);
        }
        for (name, item) in &mut items {
            item["chosen_lanes"] = json!(chosen(name));
            if throwaway.contains(name) {
                item["ephemeral"] = json!(true);
            }
        }
        let yielded: Vec<Value> = self
            .remote
            .assignment()
            .1
            .yielded
            .iter()
            .map(|(lane, winner)| json!({"lane": lane, "winner": winner}))
            .collect();
        Ok(json!({
            "items": items.into_values().collect::<Vec<_>>(),
            "yielded_local_lanes": yielded,
            "truncated": false,
            "next_cursor": null,
        }))
    }

    /// Routes binary frames that answer ssh login prompts; false for other streams.
    pub(crate) async fn remote_input(
        &self,
        stream_id: u64,
        data: &Bytes,
        session: &Session,
    ) -> bool {
        self.remote
            .all()
            .iter()
            .any(|conn| conn.board.answer(session.id(), stream_id, data))
    }

    /// `status`, plus the tunnels serving clients (on a box) and the boxes this
    /// machine is connected to.
    pub(crate) async fn remote_status(
        self: &Arc<Self>,
        value: Value,
        context: &devlanes_proto::Context,
        session: &Session,
    ) -> Result<Value, RpcError> {
        let mut result = self.status_method(value, context, session).await?;
        let clients: Vec<RemoteClient> = lock(&self.remote.clients)
            .values()
            .map(|(_, client)| RemoteClient {
                peer_key: None,
                ..client.clone()
            })
            .collect();
        let hosts: Vec<Value> = self
            .remote
            .all()
            .iter()
            .map(|conn| conn.state_json())
            .collect();
        if let Some(map) = result.as_object_mut() {
            if !clients.is_empty() {
                map.insert("clients".into(), json!(clients));
            }
            if !hosts.is_empty() {
                map.insert("hosts".into(), json!(hosts));
            }
        }
        Ok(result)
    }

    /// `sync.status`: sync entries of lanes with running services (`kind: local`
    /// with the local copy's state under `local`), plus the state of syncs this
    /// machine receives from boxes (`kind: remote`). With `for_clients`, what a
    /// tunnel may stream: a hidden service's entries are left out, so a client
    /// can neither list nor follow them.
    pub(crate) async fn sync_status_method(
        self: &Arc<Self>,
        value: Value,
    ) -> Result<Value, RpcError> {
        let args: devlanes_proto::remote::SyncStatusParams = crate::engine::params(value)?;
        let mut items = Vec::new();
        for (project, lane) in self.all_lanes() {
            let (alive, reference) = {
                let st = lane.st();
                (st.services_alive(), st.reference(&project.name()))
            };
            if !alive {
                continue;
            }
            let resolved = match self.resolve_full(&project, &lane).await {
                Ok(resolved) => resolved,
                Err(error) => {
                    tracing::debug!(lane = %reference, code = %error.code, "sync entries unavailable");
                    continue;
                }
            };
            for service in resolved
                .services
                .values()
                .filter(|service| !(args.for_clients && service.hidden))
            {
                for (index, spec) in service.sync.iter().enumerate() {
                    let entry = SyncEntry {
                        lane: reference.clone(),
                        project: project.name(),
                        unit: service.unit.clone(),
                        index,
                        from: spec.from.clone(),
                        leaf: spec
                            .from
                            .file_name()
                            .map(|leaf| leaf.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "sync".into()),
                        ignore: spec.ignore.clone(),
                    };
                    // Tunnels read the entry fields; `kind` and `local` are extra.
                    let mut item = serde_json::to_value(entry).unwrap_or_default();
                    item["kind"] = json!("local");
                    item["local"] =
                        crate::local_sync::status(&lane, &service.unit, index).unwrap_or_default();
                    items.push(item);
                }
            }
        }
        let remote: Vec<Value> = self
            .remote
            .all()
            .iter()
            .flat_map(|conn| lock(&conn.syncs).values().cloned().collect::<Vec<_>>())
            .map(|mut status| {
                if let Some(fields) = status.as_object_mut() {
                    fields.insert("kind".into(), json!("remote"));
                }
                status
            })
            .collect();
        Ok(json!({
            "items": items,
            "remote": remote,
            "truncated": false,
            "next_cursor": null,
        }))
    }

    /// Makes sure no box listener holds one of `ports` before a local service
    /// binds them. The lane counts as running from the start of its start, so
    /// it took its hostnames back from every box lane it clashes with already
    /// ([`Inner::reassign`]). A mirror gives up ports inside a local block, so
    /// this wakes the mirrors and waits up to [`RELEASE_WAIT`], the only wait
    /// for listeners there is. A port still held then, such as a literal
    /// `PORT` the box also uses, fails with `port_mirrored`.
    pub(crate) async fn release_for_local(&self, ports: &BTreeSet<u16>) -> Result<(), RpcError> {
        self.load_choices().await;
        self.reassign();
        let deadline = tokio::time::Instant::now() + RELEASE_WAIT;
        let mut woken = false;
        loop {
            let Some((port, owner)) = self.remote.listeners.holder(ports) else {
                return Ok(());
            };
            if tokio::time::Instant::now() >= deadline {
                let (host, unit) = owner.unwrap_or_default();
                return Err(port_mirrored(&host, port, &unit));
            }
            if !woken {
                woken = true;
                for conn in self.remote.all() {
                    conn.wake.notify_one();
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Connects again, in the background, every box an earlier daemon had
    /// connected and that was not disconnected since, with no CLI attached: a
    /// prompt then leaves the box waiting for `remote connect`. Until every
    /// such box is open, the daemon does not count as idle.
    pub(crate) fn restore_remotes(self: &Arc<Self>) {
        self.remote.restoring.store(true, Ordering::Relaxed);
        let engine = self.clone();
        let task = tokio::spawn(async move {
            // Also on a panic or an abort, which would otherwise keep the
            // daemon from ever exiting on idle.
            let _restored = ClearOnDrop(&engine.remote.restoring);
            engine.restore_wanted().await;
        });
        *lock(&self.remote.restore) = Some(task);
    }

    /// [`Inner::restore_remotes`]'s work. Stops opening boxes once a shutdown
    /// began, which waits for this before it closes the boxes opened so far.
    async fn restore_wanted(self: &Arc<Self>) {
        // Before any box connects, so the first assignment has the choices.
        self.load_choices().await;
        // Name order, so the restore order does not depend on the store.
        let wanted: BTreeMap<String, String> = match self.store.remote_hosts().await {
            Ok(hosts) => hosts
                .into_iter()
                .filter(|host| host.wanted)
                .map(|host| (host.name, host.transport))
                .collect(),
            Err(error) => {
                tracing::warn!(%error, "cannot read the boxes to restore");
                return;
            }
        };
        let mut restored = false;
        for (name, transport) in wanted {
            if self.shutdown.is_cancelled() {
                return;
            }
            let identity = match self.client_identity().await {
                Ok(identity) => identity,
                Err(error) => {
                    tracing::warn!(code = %error.code, "cannot restore box connections");
                    return;
                }
            };
            let _connecting = self.remote.connecting.lock().await;
            // A `remote disconnect` since the list was read wins.
            match self.wanted_hosts().await {
                Ok(wanted) if wanted.contains(&name) => {}
                Ok(_) => continue,
                Err(error) => {
                    tracing::warn!(%error, host = %name, "cannot read the boxes to restore");
                    continue;
                }
            }
            if self.shutdown.is_cancelled() {
                return;
            }
            match self
                .replace_host(
                    &name,
                    identity,
                    None,
                    Opening::Restored,
                    Some(&transport),
                    None,
                    false,
                )
                .await
            {
                Ok(_) => {
                    tracing::info!(host = %name, "reconnecting a box connected before the restart");
                    restored = true;
                }
                Err(error) => {
                    let message = error_text(&error);
                    tracing::warn!(host = %name, code = %error.code, %message, "cannot restore the box connection");
                    lock(&self.remote.restore_errors).insert(name.clone(), message.clone());
                    self.bus.emit(
                        wire::STATE_EVENT,
                        json!({"host": name, "state": "failed", "error": message}),
                    );
                }
            }
        }
        if restored {
            self.reconcile_box_ports().await;
        }
    }

    /// Names of the boxes recorded as wanted in `remote_hosts`.
    async fn wanted_hosts(&self) -> Result<BTreeSet<String>, devlanes_state::Error> {
        Ok(self
            .store
            .remote_hosts()
            .await?
            .into_iter()
            .filter(|host| host.wanted)
            .map(|host| host.name)
            .collect())
    }

    /// Closes every box connection; called on daemon shutdown so ssh masters
    /// exit. Waits for the restore first, so it opens nothing afterwards and
    /// is done with the store before the store closes. Closes the
    /// peer-to-peer endpoint too, so its clients see a clean close. Reported
    /// as the `remote` step of `steps`.
    pub(crate) async fn remote_shutdown(self: &Arc<Self>, steps: &crate::stopping::StopSteps<'_>) {
        let restore = lock(&self.remote.restore).take();
        if let Some(restore) = restore {
            let _ = restore.await;
        }
        self.peer_shutdown().await;
        let hosts: Vec<Arc<HostConn>> = std::mem::take(&mut *lock(&self.remote.hosts))
            .into_values()
            .collect();
        let run = steps.begin(devlanes_proto::StoppingStep::Remote, hosts.len(), None);
        // All at once: each close waits up to `sync::STOP_WAIT` for its syncs.
        futures_util::future::join_all(hosts.iter().map(|conn| conn.close())).await;
        self.reconcile_box_ports().await;
        if let Some(run) = run {
            steps.done(&run);
        }
    }

    /// Opens the extra HTTPS port of every box whose proxy port differs from
    /// this machine's, so the URLs the box generated open here unchanged, and
    /// closes the ports no box needs anymore. A box keeps its port while it
    /// reconnects, like its mirrored ports, and loses it with them
    /// ([`HostConn::mirror_dropped`]). A port that cannot be opened is
    /// retried on the next call and every [`BOX_PORT_RETRY`], and reported with
    /// `proxy_port_in_use` to each box needing it, again only when the reason
    /// changes. Looking up the holder can be slow, so it runs without the lock.
    pub(super) async fn reconcile_box_ports(self: &Arc<Self>) {
        let own = self.https_port;
        let mut wanted: BTreeMap<u16, Vec<Arc<HostConn>>> = BTreeMap::new();
        for conn in self.remote.all() {
            let port = conn.handshake().0.https_port;
            match (port, own) {
                (Some(port), Some(own)) if port != own && !conn.mirror_dropped() => {
                    wanted.entry(port).or_default().push(conn);
                }
                _ => *lock(&conn.proxy_port) = None,
            }
        }
        let mut failures = Vec::new();
        {
            let mut ports = self.remote.box_ports.lock().await;
            ports.failed.retain(|port| wanted.contains_key(port));
            let stale: Vec<u16> = ports
                .open
                .iter()
                .copied()
                .filter(|port| !wanted.contains_key(port))
                .collect();
            for port in stale {
                ports.open.remove(&port);
                self.integ.routes.close_box_port(port).await;
            }
            for (port, conns) in &wanted {
                if !ports.open.contains(port) {
                    match self.integ.routes.open_box_port(*port) {
                        Ok(()) => {
                            ports.failed.remove(port);
                            ports.open.insert(*port);
                            // Their mirror reports say which port URLs open on.
                            for conn in conns {
                                conn.mark_changed();
                            }
                        }
                        Err(error) => {
                            ports.failed.insert(*port);
                            failures.push((*port, error, conns.clone()));
                            continue;
                        }
                    }
                }
                for conn in conns {
                    *lock(&conn.proxy_port) = None;
                }
            }
            if !ports.failed.is_empty() && ports.retry.is_none() {
                ports.retry = Some(tokio::spawn(retry_box_ports(Arc::downgrade(self))));
            }
        }
        let Some(own) = own else { return };
        for (port, error, conns) in failures {
            let problem = self.box_port_problem(port, &error).await;
            let ports = self.remote.box_ports.lock().await;
            // Opened by another reconcile while the holder was looked up.
            if !ports.failed.contains(&port) {
                continue;
            }
            for conn in &conns {
                let message = format!(
                    "this machine cannot use the box's HTTPS port {port} ({}). Open its hostnames on port {own}.",
                    problem.holder
                );
                let changed = {
                    let mut current = lock(&conn.proxy_port);
                    let changed = current.as_ref() != Some(&message);
                    *current = Some(message.clone());
                    changed
                };
                if changed {
                    conn.mark_changed();
                    tracing::warn!(host = %conn.name, port, %message, "cannot serve the box's https port");
                    self.bus.emit(
                        wire::WARNING_EVENT,
                        json!({
                            "host": conn.name,
                            "code": "proxy_port_in_use",
                            "port": port,
                            "own_port": own,
                            "holder": problem.holder,
                            "pid": problem.pid,
                            "message": message,
                        }),
                    );
                }
            }
            drop(ports);
        }
    }

    /// What keeps the proxy from serving a box's HTTPS `port`: the process holding
    /// it, or why the bind failed.
    async fn box_port_problem(&self, port: u16, error: &std::io::Error) -> BoxPortProblem {
        // The warning offers this machine's own port instead, which is the
        // way out whatever denied the bind.
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            return BoxPortProblem {
                holder: "permission denied".to_owned(),
                pid: None,
            };
        }
        if error.kind() != std::io::ErrorKind::AddrInUse {
            return BoxPortProblem {
                holder: mirror::bind_failure(error),
                pid: None,
            };
        }
        let pid = self.integ.ports.holder(port).await;
        let holder = match pid {
            // In parentheses in the warning, so without its own.
            Some(pid) => format!("in use by {}, pid {pid}", mirror::process_name(pid).await),
            None => "in use by another process".to_owned(),
        };
        BoxPortProblem { holder, pid }
    }

    /// Sends a `remote.warning` for each [`HostConn::findings`] of every box
    /// that is new or changed since the last one sent, and records what was
    /// sent, after a box connected, reconnected or went away. A reconnect or
    /// another box's connect repeats nothing, and a finding that went away
    /// only leaves `remote ls`.
    fn announce_findings(&self) {
        let _announcing = lock(&self.remote.announcing);
        let boxes = self.remote.all();
        for conn in &boxes {
            let findings = conn.findings(&boxes);
            let sent = std::mem::replace(
                &mut *lock(&conn.warnings),
                findings
                    .iter()
                    .map(|(code, (message, _))| (*code, message.clone()))
                    .collect(),
            );
            for (code, (message, mut data)) in findings {
                if sent.get(code) == Some(&message) {
                    continue;
                }
                tracing::warn!(host = %conn.name, code, %message, "box warning");
                if let Some(fields) = data.as_object_mut() {
                    fields.insert("host".into(), json!(conn.name));
                    fields.insert("code".into(), json!(code));
                    fields.insert("message".into(), json!(message));
                }
                self.bus.emit(wire::WARNING_EVENT, data);
            }
        }
    }
}

/// Tries the failed box HTTPS ports again every [`BOX_PORT_RETRY`] until none
/// is left or the engine is gone. Boxed because `reconcile_box_ports` spawns it.
fn retry_box_ports(engine: std::sync::Weak<Inner>) -> futures_util::future::BoxFuture<'static, ()> {
    Box::pin(async move {
        loop {
            tokio::time::sleep(BOX_PORT_RETRY).await;
            let Some(inner) = engine.upgrade() else {
                return;
            };
            {
                let mut ports = inner.remote.box_ports.lock().await;
                if ports.failed.is_empty() {
                    // Cleared under the lock, so the next failure starts a new timer.
                    ports.retry = None;
                    return;
                }
            }
            inner.reconcile_box_ports().await;
        }
    })
}

/// The `ports_range_overlap` finding for `conn` among the `boxes` whose link
/// has not ended, as message and event fields: its box's `ports.range`
/// overlaps another box's. None for a box that is not among them. Only boxes
/// are compared: local allocations already keep clear of box ports, while two
/// boxes know nothing of each other's. Forks of one image always share
/// theirs, and a lane both run is mirrored from one box at a time anyway.
/// Different lanes allocated on both can get the same ports, and only one
/// box's can be mirrored.
fn range_overlap(conn: &HostConn, boxes: &[Arc<HostConn>]) -> Option<(String, Value)> {
    let live: Vec<&Arc<HostConn>> = boxes.iter().filter(|other| !other.ended()).collect();
    if !live.iter().any(|other| other.serial == conn.serial) {
        return None;
    }
    let range = conn.handshake().0.ports_range?;
    let theirs = parse_range(&range)?;
    let mut overlaps = Vec::new();
    for other in live {
        if other.serial == conn.serial {
            continue;
        }
        let Some(other_range) = other.handshake().0.ports_range else {
            continue;
        };
        if parse_range(&other_range).is_some_and(|bounds| ranges_overlap(bounds, theirs)) {
            overlaps.push(format!("box {} ({other_range})", other.name));
        }
    }
    if overlaps.is_empty() {
        return None;
    }
    let message = format!(
        "box {}'s ports.range {range} overlaps {}. Lanes that only one of them runs can get the same ports, and then only one is mirrored here. Give each box its own ports.range before such lanes get their ports.",
        conn.name,
        overlaps.join(" and ")
    );
    Some((message, json!({"range": range, "overlaps": overlaps})))
}

/// A `ports.range` value (`20000-32767`) as inclusive bounds, `None` when invalid.
fn parse_range(range: &str) -> Option<(u16, u16)> {
    devlanes_config::PortsConfig {
        range: range.trim().to_owned(),
    }
    .bounds()
    .ok()
}

/// Whether two inclusive port ranges share a port.
fn ranges_overlap(a: (u16, u16), b: (u16, u16)) -> bool {
    a.0 <= b.1 && b.0 <= a.1
}

/// Findings about the box behind a handshake label (`devlanes <version>`,
/// optionally `(linger off)` or `(daemon stops with the session)`), as
/// warning code and message.
fn label_warnings(label: &str) -> Vec<(&'static str, String)> {
    let ours = devlanes_version::VERSION;
    let mut warnings = Vec::new();
    let theirs = label_version(label).unwrap_or("");
    if theirs != ours {
        warnings.push((
            "box_version",
            format!("the box runs devlanes {theirs} and this machine {ours}. Install the same release on both."),
        ));
    }
    if label.contains("(linger off)") {
        warnings.push((
            "box_linger_off",
            "the box stops your processes at logout. Run `sudo loginctl enable-linger \"$USER\"` there.".to_owned(),
        ));
    }
    // A Windows box whose ssh session job kept the daemon the tunnel started.
    if label.contains("(daemon stops with the session)") {
        warnings.push((
            "box_daemon_in_session",
            "the box daemon stops when this SSH session ends. Run `devlanes daemon install` on the box".to_owned(),
        ));
    }
    warnings
}

/// Publishes state changes, records successful connects and restarts syncs on
/// every new session. A connection is recorded before it is published, so a
/// `connect` that saw it connected can rely on a restarted daemon restoring it.
async fn watch_link(engine: std::sync::Weak<Inner>, conn: Arc<HostConn>) {
    let mut state = conn.state.clone();
    let mut syncing: Option<JoinHandle<()>> = None;
    let mut was_live = false;
    loop {
        let session = live(&state.borrow_and_update());
        let Some(inner) = engine.upgrade() else { break };
        if was_live && session.is_none() {
            inner.note_session_end(&conn).await;
        }
        was_live = session.is_some();
        {
            let mut since = lock(&conn.connected_since);
            match &session {
                Some(_) => {
                    since.get_or_insert_with(now_ms);
                }
                None => *since = None,
            }
        }
        if session.is_some() {
            // Paired, or never asked: a code left over must not go out later.
            lock(&conn.code).take();
        }
        if let Some(session) = &session {
            let record = devlanes_state::RemoteHost {
                name: conn.name.clone(),
                transport: conn.kind.to_owned(),
                address: conn.address.clone(),
                daemon_version: Some(conn.label_of(session.server())),
                last_connected: i64::try_from(now_ms()).ok(),
                // A box that connected is restored after a restart until
                // `remote disconnect`.
                wanted: true,
            };
            if let Err(error) = inner.store.upsert_remote_host(record).await {
                tracing::warn!(%error, host = %conn.name, "cannot record remote host");
            }
            conn.recorded.send_replace(true);
        }
        // Stored before the `remote.state` event, so a restart after a
        // client saw `revoked` finds it. A pairing made again since is left alone.
        if conn.p2p_refused()
            && let Some(outcome) = &conn.outcome
        {
            let pairing = &outcome.pairing;
            let stored = inner
                .store
                .refuse_p2p_pairing(conn.name.clone(), pairing.key.clone(), pairing.paired_at)
                .await;
            if let Err(error) = stored {
                tracing::warn!(%error, host = %conn.name, "cannot store that the box refused this machine");
            }
        }
        inner.bus.emit(wire::STATE_EVENT, conn.state_json());
        if let Some(session) = session {
            *lock(&conn.info) = session.box_info().clone();
            *lock(&conn.label) = session.server().to_owned();
            inner.announce_findings();
            inner.reconcile_box_ports().await;
            // A new session's box has no report of this mirror yet.
            conn.mark_changed();
            if let Some(task) = syncing.take() {
                task.abort();
            }
            syncing = Some(tokio::spawn(sync::run(
                engine.clone(),
                conn.clone(),
                session,
            )));
        } else if conn.mirror_dropped() {
            // The folders stay on disk; only their status goes with the
            // mirror. `sync::Status::publish` adds none back afterwards.
            let dropped = !std::mem::take(&mut *lock(&conn.syncs)).is_empty();
            if dropped {
                conn.mark_changed();
            }
            inner.announce_findings();
            inner.reconcile_box_ports().await;
            // A throwaway box that refused this machine stays listed as
            // revoked: forgetting it would delete its synced folders at once,
            // without the window a box that stays away gets. Disconnecting it
            // forgets it.
            if let Some(outcome) = conn.outcome.as_ref().filter(|outcome| outcome.ephemeral)
                && outcome.gave_up.swap(false, Ordering::SeqCst)
            {
                // In a task of its own: forgetting closes this link, and
                // closing waits for this watcher.
                let (engine, name, serial) = (inner.clone(), conn.name.clone(), conn.serial);
                let pairing = outcome.pairing.clone();
                tokio::spawn(async move { engine.forget_peer_box(&name, serial, &pairing).await });
            }
        }
        drop(inner);
        tokio::select! {
            () = conn.cancel.cancelled() => break,
            changed = state.changed() => if changed.is_err() { break },
        }
    }
    // A link closed while connected, as on daemon shutdown, was reached
    // until now.
    if was_live && let Some(inner) = engine.upgrade() {
        inner.note_session_end(&conn).await;
    }
    // Waited for, with the syncs it runs, so `close` returns once nothing
    // writes into the box's folders. Not bounded here: `sync::run` bounds
    // its own wait by `sync::STOP_WAIT`.
    if let Some(task) = syncing {
        let _ = task.await;
    }
}

impl Inner {
    /// Records that `conn`'s session just ended, for a box paired peer to peer:
    /// its `last_connected` then says when the box was last reached, which
    /// a restored link counts its retry window from. SSH and command boxes
    /// keep the start of their last session there, as before.
    async fn note_session_end(&self, conn: &HostConn) {
        if conn.kind != P2P {
            return;
        }
        let at = i64::try_from(now_ms()).unwrap_or(i64::MAX);
        if let Err(error) = self.store.touch_remote_host(conn.name.clone(), at).await {
            tracing::warn!(%error, host = %conn.name, "cannot record when the box was last reached");
        }
    }
}

/// Emits [`wire::MIRROR_EVENT`] for `conn` after [`HostConn::mark_changed`],
/// at most once per [`MIRROR_EVENT_EVERY`]: the wakes of one burst share a
/// single event, which goes out once the burst has had that long to settle.
/// The live session gets the mirror report then too; the transport sends it
/// only when it differs from the session's last one and the box takes reports.
async fn announce_changes(engine: std::sync::Weak<Inner>, conn: Arc<HostConn>) {
    use futures_util::FutureExt as _;
    loop {
        tokio::select! {
            () = conn.cancel.cancelled() => return,
            () = conn.changed.notified() => {}
        }
        tokio::select! {
            () = conn.cancel.cancelled() => return,
            () = tokio::time::sleep(MIRROR_EVENT_EVERY) => {}
        }
        // A wake during the pause is covered by this event: a client reading
        // `host.list` after it sees that change too.
        let _ = conn.changed.notified().now_or_never();
        let Some(inner) = engine.upgrade() else {
            return;
        };
        if let Some(session) = conn.session() {
            let report = inner.mirror_report_of(&conn).await;
            match serde_json::to_value(report) {
                Ok(report) => {
                    session.report(report);
                }
                Err(error) => {
                    tracing::debug!(%error, host = %conn.name, "cannot encode the mirror report")
                }
            }
        }
        inner
            .bus
            .emit(wire::MIRROR_EVENT, json!({"host": conn.name}));
    }
}

impl Inner {
    /// `conn`'s mirror report with this machine's HTTPS port, and whether it
    /// serves the box's: the same port, or the box's extra port opened here.
    async fn mirror_report_of(&self, conn: &HostConn) -> wire::MirrorReport {
        let own = self.https_port;
        let theirs = conn.handshake().0.https_port;
        let serves = match (theirs, own) {
            (Some(theirs), Some(own)) if theirs != own => {
                self.remote.box_ports.lock().await.open.contains(&theirs)
            }
            (Some(_), Some(_)) => true,
            _ => false,
        };
        conn.mirror_report(own, serves)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(project: &str, lane: &str, leaf: &str) -> SyncEntry {
        SyncEntry {
            lane: lane.into(),
            project: project.into(),
            unit: "web".into(),
            index: 0,
            from: PathBuf::from("/box/ext"),
            leaf: leaf.into(),
            ignore: Vec::new(),
        }
    }

    #[test]
    fn sync_destinations_stay_under_the_sync_root() {
        let home = Path::new("/home/u/.devlanes");
        assert_eq!(
            sync_destination(home, "box", &entry("app", "app@1", "ext")),
            Ok(PathBuf::from("/home/u/.devlanes/sync/box/app/app@1/ext"))
        );
        for bad in [
            entry("..", "app@1", "ext"),
            entry("app", "../..", "ext"),
            entry("app", "app@1", ".."),
            entry("app", "app@1", "a/b"),
            entry("app", "app@1", ""),
            entry("app", "a\0b", "ext"),
        ] {
            assert!(sync_destination(home, "box", &bad).is_err(), "{bad:?}");
        }
        assert!(sync_destination(home, "..", &entry("app", "app@1", "ext")).is_err());
        assert_eq!(
            sync_destination(home, "user@box/x", &entry("app", "app@1", "ext")),
            Ok(PathBuf::from(
                "/home/u/.devlanes/sync/user@box_x/app/app@1/ext"
            ))
        );
    }

    /// Windows encodes what the user typed as the host, and refuses box names
    /// it cannot store.
    #[cfg(windows)]
    #[test]
    fn windows_sync_destinations_hold_only_windows_names() {
        let home = Path::new(r"C:\Users\acme\.devlanes");
        assert_eq!(
            sync_destination(home, "ssh://box:2222", &entry("app", "app@1", "ext")),
            Ok(home.join(r"sync\ssh%3A__box%3A2222\app\app@1\ext"))
        );
        for bad in [
            entry("con", "app@1", "ext"),
            entry("app", "app@1", "a:b"),
            entry("app", "app@1", r"a\..\..\x"),
            entry("app", "app@1", "dist."),
        ] {
            assert!(sync_destination(home, "box", &bad).is_err(), "{bad:?}");
        }
        assert!(sync_destination(home, ".", &entry("app", "app@1", "ext")).is_err());
    }

    #[test]
    fn labels_report_version_skew_and_linger() {
        let ours = format!("devlanes {}", devlanes_version::VERSION);
        assert!(label_warnings(&ours).is_empty());
        let codes: Vec<_> = label_warnings("devlanes 0.0.0-other (linger off)")
            .into_iter()
            .map(|(code, _)| code)
            .collect();
        assert_eq!(codes, ["box_version", "box_linger_off"]);
    }

    /// A Windows box's tunnel says when the daemon it started stays inside
    /// the ssh session's job, in the words this check looks for.
    #[test]
    fn labels_report_a_daemon_bound_to_the_session() {
        let label = format!(
            "devlanes {} {}",
            devlanes_version::VERSION,
            devlanes_tunnel::SESSION_BOUND
        );
        let warnings = label_warnings(&label);
        let codes: Vec<_> = warnings.iter().map(|(code, _)| *code).collect();
        assert_eq!(codes, ["box_daemon_in_session"]);
        assert!(
            warnings[0].1.contains("devlanes daemon install"),
            "{warnings:?}"
        );
    }

    /// A transport that asks a password nobody answers, then fails with `error`.
    struct AsksThenFails {
        prompts: Arc<dyn RemotePrompter>,
        error: fn() -> TransportError,
    }

    #[async_trait]
    impl Transport for AsksThenFails {
        /// Asks, then fails whatever the answer.
        async fn connect(&self) -> Result<BoxConnection, TransportError> {
            let _ = self
                .prompts
                .ask(RemotePrompt {
                    host: "box".into(),
                    prompt: "box's password: ".into(),
                    kind: "secret",
                })
                .await;
            Err((self.error)())
        }
    }

    /// [`AsksThenFails`] behind [`Attended`], with no CLI attached.
    fn unattended(error: fn() -> TransportError) -> Arc<Attended> {
        let board = Arc::new(PromptBoard::default());
        let prompts = Arc::new(HostPrompter {
            board: board.clone(),
        });
        Arc::new(Attended {
            inner: Arc::new(AsksThenFails { prompts, error }),
            board,
        })
    }

    /// After an unanswered prompt only an authentication failure waits for a
    /// sign-in; a transient failure is retried and a permanent one stays.
    #[tokio::test]
    async fn an_unanswered_prompt_reclassifies_only_auth_failures()
    -> Result<(), Box<dyn std::error::Error>> {
        let rejected = || TransportError::auth_failed("Permission denied (password).");
        let reset = || TransportError::transient("Connection reset by peer");
        let missing = || TransportError::permanent("devlanes is not installed");
        let Err(error) = unattended(rejected).connect().await else {
            panic!("connected");
        };
        assert!(error.is_needs_auth(), "{error}");
        let Err(error) = unattended(reset).connect().await else {
            panic!("connected");
        };
        assert!(!error.is_needs_auth() && !error.is_permanent(), "{error}");
        let Err(error) = unattended(missing).connect().await else {
            panic!("connected");
        };
        assert!(error.is_permanent() && !error.is_needs_auth(), "{error}");

        let link = Link::spawn(
            unattended(reset),
            SessionOptions::new("client"),
            devlanes_transport::Backoff::new(Duration::from_millis(10), Duration::from_millis(10)),
        );
        let mut state = link.state();
        let retrying = tokio::time::timeout(
            Duration::from_secs(5),
            state.wait_for(|state| matches!(state, LinkState::Retrying { .. })),
        )
        .await?
        .is_ok();
        assert!(retrying, "the link retries: {:?}", *link.state().borrow());
        link.shutdown().await;
        Ok(())
    }

    /// A prompt whose CLI detaches before it answers counts as unanswered,
    /// so the rejected login parks the link waiting for a sign-in, which a
    /// later `connect` resumes, instead of failing it.
    #[tokio::test]
    async fn a_prompt_left_by_its_cli_waits_for_sign_in() -> Result<(), Box<dyn std::error::Error>>
    {
        let board = Arc::new(PromptBoard::default());
        let (session, mut frames) = Session::local(1);
        let watching = board.watch(&session);
        let prompts = Arc::new(HostPrompter {
            board: board.clone(),
        });
        let transport = Arc::new(Attended {
            inner: Arc::new(AsksThenFails {
                prompts,
                error: || TransportError::auth_failed("Permission denied (password)."),
            }),
            board,
        });
        let link = Link::spawn(
            transport,
            SessionOptions::new("client"),
            devlanes_transport::Backoff::new(Duration::from_millis(10), Duration::from_millis(10)),
        );
        let asked = tokio::time::timeout(Duration::from_secs(5), frames.recv()).await?;
        assert!(asked.is_some(), "the prompt reached the CLI");
        // Esc in the TUI: the CLI goes away without answering.
        session.close();
        drop(watching);
        let mut state = link.state();
        let parked = tokio::time::timeout(
            Duration::from_secs(5),
            state.wait_for(|state| {
                matches!(
                    state,
                    LinkState::NeedsAuth { .. } | LinkState::Failed { .. }
                )
            }),
        )
        .await?
        .map(|state| matches!(*state, LinkState::NeedsAuth { .. }))?;
        assert!(parked, "needs a sign-in: {:?}", *link.state().borrow());
        link.shutdown().await;
        Ok(())
    }

    /// A prompt whose `ask` is dropped while it waits, as when the attempt
    /// times out, leaves no pending entry behind for a late answer.
    #[tokio::test]
    async fn a_dropped_prompt_is_forgotten() {
        let board = Arc::new(PromptBoard::default());
        let (session, mut frames) = Session::local(1);
        let _watching = board.watch(&session);
        let prompter = HostPrompter {
            board: board.clone(),
        };
        let mut asking = Box::pin(prompter.ask(RemotePrompt {
            host: "box".into(),
            prompt: "pairing code:".into(),
            kind: "code",
        }));
        let asked = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                _ = &mut asking => false,
                frame = frames.recv() => frame.is_some(),
            }
        })
        .await;
        assert_eq!(asked, Ok(true), "the prompt reached the session");
        assert_eq!(lock(&board.pending).len(), 1);
        drop(asking);
        assert!(lock(&board.pending).is_empty());
    }

    /// A connection to `box` whose link state is whatever the test sends.
    fn conn_with(state: watch::Receiver<LinkState>) -> Arc<HostConn> {
        conn_named("box", 0, state)
    }

    /// A connection to box `name`, connected `serial`th, whose link state is
    /// whatever the test sends.
    pub(super) fn conn_named(
        name: &str,
        serial: u64,
        state: watch::Receiver<LinkState>,
    ) -> Arc<HostConn> {
        conn_of_kind(name, "memory", serial, state)
    }

    /// [`conn_named`] for a box reached over transport `kind`.
    fn conn_of_kind(
        name: &str,
        kind: &'static str,
        serial: u64,
        state: watch::Receiver<LinkState>,
    ) -> Arc<HostConn> {
        Arc::new(HostConn {
            name: name.into(),
            kind,
            address: name.into(),
            peer: None,
            outcome: None,
            state,
            registry: ClientRegistry::default(),
            link: tokio::sync::Mutex::new(None),
            cancel: CancellationToken::new(),
            board: Arc::default(),
            view: Mutex::new(mirror::View::default()),
            wake: tokio::sync::Notify::new(),
            mirror_task: Mutex::new(None),
            watch_task: Mutex::new(None),
            syncs: Mutex::new(BTreeMap::new()),
            hashes: Mutex::new(HashMap::new()),
            warnings: Mutex::new(BTreeMap::new()),
            serial,
            info: Mutex::new(BoxInfo::default()),
            label: Mutex::new(String::new()),
            proxy_port: Mutex::new(None),
            recorded: watch::Sender::new(false),
            applied: watch::Sender::new(0),
            connected_since: Mutex::new(None),
            changed: tokio::sync::Notify::new(),
            announce_task: Mutex::new(None),
            code: Arc::default(),
            logs: logs::Feeds::default(),
        })
    }

    /// A live session to an in-memory box with an empty registry.
    async fn session() -> Result<BoxSession, Box<dyn std::error::Error>> {
        let (client_io, box_io) = tokio::io::duplex(64 * 1024);
        let services = devlanes_transport::BoxServices::new(
            Arc::new(devlanes_transport::SharedRegistry::new(
                devlanes_transport::RegistrySnapshot::default(),
                4,
            )),
            Arc::new(devlanes_transport::LoopbackDialer),
            Arc::new(devlanes_transport::NoSync),
            Arc::new(devlanes_transport::NoPairing),
        );
        tokio::spawn(devlanes_transport::serve(
            devlanes_transport::mux_server(Box::new(box_io)),
            services,
            devlanes_transport::ServeOptions::new("box"),
        ));
        Ok(BoxSession::establish(
            devlanes_transport::mux_client(Box::new(client_io)),
            SessionOptions::new("client"),
        )
        .await?)
    }

    /// A daemon is idle only with no box it would cut off and no pairing code
    /// outstanding: restoring, a code, or a box that is connected,
    /// reconnecting or waiting for a sign-in or pairing, keeps it up; a box
    /// whose link failed for good or stopped does not.
    #[tokio::test]
    async fn only_failed_and_stopped_boxes_leave_the_daemon_idle()
    -> Result<(), Box<dyn std::error::Error>> {
        let remotes = Remotes::default();
        assert!(remotes.is_idle(), "no box");
        remotes.restoring.store(true, Ordering::Relaxed);
        assert!(!remotes.is_idle(), "restoring");
        // A restore that panics still ends the restoring state.
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _restored = ClearOnDrop(&remotes.restoring);
            panic!("restore failed");
        }));
        assert!(panicked.is_err());
        assert!(remotes.is_idle(), "restoring ended with the panic");
        // A code someone is about to type keeps the daemon up.
        lock(&remotes.codes)
            .mint(std::time::Instant::now())
            .map_err(|error| format!("{error:?}"))?;
        assert!(!remotes.is_idle(), "a pairing code is outstanding");
        *lock(&remotes.codes) = pairing::Codes::default();

        let (state, receiver) = watch::channel(LinkState::Connecting { attempt: 1 });
        lock(&remotes.hosts).insert("box".into(), conn_with(receiver));
        let session = session().await?;
        let busy = [
            LinkState::Connecting { attempt: 1 },
            LinkState::Connected(session.clone()),
            LinkState::Retrying {
                delay: Duration::from_secs(1),
                error: "Connection reset by peer".into(),
            },
            LinkState::NeedsAuth {
                error: "Permission denied (password).".into(),
            },
            LinkState::NeedsPairing {
                error: "the box serves only paired clients".into(),
                reason: PairingReason::Missing,
                refused: false,
                retry_at: None,
            },
        ];
        for link in busy {
            let shown = describe(&link);
            state.send_replace(link);
            assert!(!remotes.is_idle(), "{shown}");
        }
        let done = [
            LinkState::Failed {
                error: "devlanes is not installed".into(),
            },
            LinkState::Stopped,
        ];
        for link in done {
            let shown = describe(&link);
            state.send_replace(link);
            assert!(remotes.is_idle(), "{shown}");
        }
        session.close();
        Ok(())
    }

    /// The code a `connect` gave goes when that request ends, unless a later
    /// `connect` replaced it meanwhile.
    #[test]
    fn a_given_code_goes_with_its_connect() {
        let slot: pairing::GivenCode = Arc::default();
        *lock(&slot) = Some(("K7QM-3XWD".into(), std::time::Instant::now()));
        drop(ForgetCode {
            slot: slot.clone(),
            code: "K7QM-3XWD".into(),
        });
        assert!(lock(&slot).is_none());
        *lock(&slot) = Some(("NEWR-CODE".into(), std::time::Instant::now()));
        drop(ForgetCode {
            slot: slot.clone(),
            code: "K7QM-3XWD".into(),
        });
        assert!(lock(&slot).is_some(), "a later connect's code stays");
    }

    /// A box paired peer to peer that needs pairing again says so in its own
    /// words, with the command for a new pairing code as `fix` and
    /// `transport` in the error. An SSH box keeps the transport's text and
    /// its short code command.
    #[test]
    fn a_p2p_box_that_needs_pairing_says_what_it_needs() {
        let transport_text = "the box no longer accepts this machine's pairing and needs a new \
                              short pairing code from `devlanes daemon pair --short` on the box";
        let waiting = || LinkState::NeedsPairing {
            error: transport_text.into(),
            reason: PairingReason::Invalid,
            refused: false,
            retry_at: None,
        };
        let rows = [
            (
                P2P,
                "box acme no longer accepts this machine's pairing. Run `devlanes daemon pair` \
                 on the box, then `devlanes remote connect <pairing-code>` here.",
                "devlanes daemon pair on acme, then devlanes remote connect <pairing-code>",
                Some(P2P),
            ),
            (
                "ssh",
                transport_text,
                "devlanes daemon pair --short on acme, then devlanes remote connect acme --code \
                 <code>",
                None,
            ),
        ];
        for (kind, error, fix, transport) in rows {
            let (_state, receiver) = watch::channel(waiting());
            let conn = conn_of_kind("acme", kind, 0, receiver);
            let shown = conn.state_json();
            assert_eq!(
                (&shown["state"], &shown["error"], &shown["fix"]),
                (&json!("needs_pairing"), &json!(error), &json!(fix)),
                "{kind}"
            );
            let stuck = conn.stuck().expect("needs pairing");
            assert_eq!(stuck.code, "remote_needs_pairing", "{kind}");
            assert_eq!(stuck.data["message"], error, "{kind}");
            assert_eq!(stuck.data["fix"], fix, "{kind}");
            assert_eq!(
                stuck.data.get("transport").and_then(Value::as_str),
                transport,
                "{kind}"
            );
        }
    }

    /// A box that asks every client for a code and refuses every code.
    struct RefusesCodes;

    #[async_trait]
    impl devlanes_transport::PairingGate for RefusesCodes {
        /// Asks every client for a code.
        async fn check(
            &self,
            _: &devlanes_transport::ClientInfo,
            _: Option<&str>,
        ) -> Result<devlanes_transport::PairingCheck, devlanes_transport::BoxError> {
            Ok(devlanes_transport::PairingCheck::Required(
                devlanes_transport::PairingReason::Missing,
            ))
        }

        /// Refuses every code.
        async fn claim(
            &self,
            _: &devlanes_transport::ClientInfo,
            _: &str,
        ) -> Result<devlanes_transport::PairingClaim, devlanes_transport::BoxError> {
            Ok(devlanes_transport::PairingClaim::Refused {
                message: "the short pairing code is wrong".into(),
                retry_after: None,
            })
        }
    }

    /// The code slot a `connect` fills, read as [`pairing::HostPairing`]
    /// reads it, without a token store.
    struct GivenOnly(pairing::GivenCode);

    #[async_trait]
    impl devlanes_transport::PairingClient for GivenOnly {
        /// No token, so every connection is asked for a code.
        async fn token(&self) -> Option<String> {
            None
        }

        /// The given code, taken once.
        async fn code(&self, _: devlanes_transport::PairingReason) -> Option<String> {
            lock(&self.0).take().map(|(code, _)| code)
        }

        /// Never called, since the box refuses every code.
        async fn store(&self, _: String) -> Result<(), devlanes_transport::BoxError> {
            Ok(())
        }
    }

    /// A `connect` whose code the link already sent, and the box refused,
    /// keeps that refusal, as when the first attempt of a new link is
    /// refused before `connect` looks. A `connect` with a code not sent yet,
    /// or with none, tries the box again.
    #[tokio::test]
    async fn a_connect_keeps_the_refusal_of_its_code() -> Result<(), Box<dyn std::error::Error>> {
        let (transport, mut listener) = devlanes_transport::memory::memory_transport();
        let serving = tokio::spawn(async move {
            while let Some(connection) = listener.accept().await {
                let services = devlanes_transport::BoxServices::new(
                    Arc::new(devlanes_transport::SharedRegistry::new(
                        devlanes_transport::RegistrySnapshot::default(),
                        4,
                    )),
                    Arc::new(devlanes_transport::LoopbackDialer),
                    Arc::new(devlanes_transport::NoSync),
                    Arc::new(RefusesCodes),
                );
                tokio::spawn(devlanes_transport::serve(
                    connection,
                    services,
                    devlanes_transport::ServeOptions::new("box"),
                ));
            }
        });
        let slot: pairing::GivenCode = Arc::default();
        *lock(&slot) = Some(("0000-0000".into(), std::time::Instant::now()));
        let mut options = SessionOptions::new("client");
        options.pairing = Some(Arc::new(GivenOnly(slot.clone())));
        let link = Link::spawn(
            Arc::new(transport),
            options,
            devlanes_transport::Backoff::new(Duration::from_millis(10), Duration::from_millis(10)),
        );
        let mut conn = conn_with(link.state());
        let only = Arc::get_mut(&mut conn).ok_or("a second owner")?;
        only.code = slot.clone();
        only.link = tokio::sync::Mutex::new(Some(link));
        let refused =
            |state: &LinkState| matches!(state, LinkState::NeedsPairing { refused: true, .. });
        let mut state = conn.state.clone();
        tokio::time::timeout(Duration::from_secs(5), state.wait_for(refused)).await??;

        assert!(!conn.resume_unless_sent(Some("0000-0000")).await);
        assert!(refused(&conn.state.borrow()), "{:?}", *conn.state.borrow());

        *lock(&slot) = Some(("1111-1111".into(), std::time::Instant::now()));
        assert!(conn.resume_unless_sent(Some("1111-1111")).await);
        tokio::time::timeout(Duration::from_secs(5), state.wait_for(refused)).await??;
        assert!(lock(&slot).is_none(), "the new code went out");

        assert!(
            conn.resume_unless_sent(None).await,
            "a connect without a code"
        );
        if let Some(link) = conn.link.lock().await.take() {
            link.shutdown().await;
        }
        serving.abort();
        Ok(())
    }

    /// Ranges overlap when they share one port; invalid ranges never parse.
    #[test]
    fn port_ranges_overlap_when_they_share_a_port() {
        let range = |text| parse_range(text).expect(text);
        assert!(ranges_overlap(range("20000-24999"), range("24999-29999")));
        assert!(ranges_overlap(range("20000-32767"), range("25000-26000")));
        assert!(!ranges_overlap(range("20000-24999"), range("25000-29999")));
        assert_eq!(parse_range("0-100"), None);
        assert_eq!(parse_range("300-200"), None);
        assert_eq!(parse_range("any"), None);
    }
}
