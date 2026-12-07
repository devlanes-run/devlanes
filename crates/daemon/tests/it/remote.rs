//! Remote operation over the in-memory transport: a box engine behind a real daemon
//! socket, `devlanes-tunnel`'s box services on the box end of the pipe, and a
//! client engine that connects, mirrors and syncs, and reads unit logs. The
//! protocol has no way to send the box a daemon request of the client's own.
//!
//! Box and client share this machine, so the box's services hold `127.0.0.1:<port>`
//! and the client mirrors on `[::1]` only; routed hostnames then go through relay
//! ports, which keeps every checked byte on the mux.

#[path = "remote_boxes.rs"]
mod boxes;
#[path = "remote_choice.rs"]
mod choice;
#[path = "remote_sync.rs"]
mod large_sync;
#[path = "remote_lifecycle.rs"]
mod lifecycle;
#[path = "remote_logs.rs"]
mod logs;
#[path = "remote_pairing.rs"]
mod pairing;
#[path = "remote_peer.rs"]
mod peer;
#[path = "remote_ssh.rs"]
mod real_ssh;
#[path = "remote_report.rs"]
mod report;
#[path = "remote_view.rs"]
mod view;

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv6Addr},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use devlanes_daemon::{
    Engine, EngineOptions, Handler, Options, Server, Session,
    integrations::{
        BoxServing, Integrations, PortInspector, RemoteConnector, RemotePrompt, RemotePrompter,
        RemoteTransport, RouteEntry, RouteSink, RouteStatus,
    },
};
use devlanes_ipc::Frame;
use devlanes_pki::CertificateAuthority;
use devlanes_proto::{
    Context, Control, Event, LaneSummary, Method, Page, Request, RpcError,
    remote::{PROMPT_EVENT, RemoteClient},
};
use devlanes_state::Store;
use devlanes_transport::{
    AuthorizedTarget, Backoff, BoxConnection, BoxDuplex, Dialer, LoopbackDialer, PeerEndpoint,
    ServeOptions, SessionOptions, Transport,
    memory::{MemoryTransport, memory_transport},
    mux_client, serve,
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::broadcast,
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use crate::{
    FakeInfra, FakeProcesses, FakeRunner, Harness, LIMIT, Temp, cx, eventually, repo, temp,
    worktree,
};

const BOX: &str = r#"project: boxapp
services:
  web:
    run: "http hello-from-box"
    hosts: ["web.${{ lane.domain }}"]
    sync:
      - from: ext
        to: "~/ext-out"
  echo:
    run: tcp-echo
  secret:
    run: tcp-echo
    hidden: true
  api:
    run: tcp-echo
    hosts: ["api.example.com"]
"#;

/// Waits used by `eventually`.
const SOON: Duration = Duration::from_secs(15);

/// An engine with fake integrations, its own port pool and optional remote parts.
async fn engine_with(
    home: &Path,
    ports: &str,
    remote: Option<Arc<dyn RemoteConnector>>,
    routes: Option<Arc<dyn RouteSink>>,
) -> Harness {
    engine_full(home, ports, remote, routes, None, None, None).await
}

/// [`engine_with`] with this machine's peer-to-peer endpoint `peer`, which
/// dials paired boxes. With `serving`, it also serves paired clients over it.
async fn engine_with_peer(
    home: &Path,
    ports: &str,
    remote: Option<Arc<dyn RemoteConnector>>,
    routes: Option<Arc<dyn RouteSink>>,
    peer: Option<Arc<dyn PeerEndpoint>>,
    serving: Option<Arc<dyn BoxServing>>,
) -> Harness {
    engine_full(home, ports, remote, routes, peer, serving, None).await
}

/// [`engine_with_peer`], with `inspector` for port holder lookups when set.
#[allow(clippy::too_many_arguments)]
async fn engine_full(
    home: &Path,
    ports: &str,
    remote: Option<Arc<dyn RemoteConnector>>,
    routes: Option<Arc<dyn RouteSink>>,
    peer: Option<Arc<dyn PeerEndpoint>>,
    serving: Option<Arc<dyn BoxServing>>,
    inspector: Option<Arc<dyn PortInspector>>,
) -> Harness {
    let runner = FakeRunner::default();
    let processes = FakeProcesses::default();
    let infra = FakeInfra::default();
    let mut integ = Integrations::with_runner(Arc::new(runner.clone()));
    integ.processes = Arc::new(processes.clone());
    // Only projects with `infra` reach it.
    integ.infra = Arc::new(infra.clone());
    if let Some(remote) = remote {
        integ.remote = remote;
    }
    if let Some(routes) = routes {
        integ.routes = routes;
    }
    integ.peer = peer;
    integ.box_serving = serving;
    if let Some(inspector) = inspector {
        integ.ports = inspector;
    }
    std::fs::create_dir_all(home).expect("home");
    let store = Store::open(home.join("state.db")).await.expect("store");
    let mut options = EngineOptions::new(home, home.join("d.sock"));
    options.watch = false;
    options.start_timeout = Duration::from_secs(10);
    options.user.ports.range = ports.into();
    options.idle =
        Arc::new(devlanes_daemon::idle::IdleBoard::default().without_connection_checks());
    let idle = options.idle.clone();
    let engine = Engine::new(options, store, integ, CancellationToken::new());
    engine.reconcile().await.expect("reconcile");
    Harness {
        engine,
        runner,
        infra,
        processes,
        home: home.to_path_buf(),
        idle,
        next_id: AtomicU64::new(1),
    }
}

/// What the binary's `TunnelServing` does for a box daemon: the tunnel's
/// services, answered over the box daemon's socket at these paths.
struct TunnelServing(devlanes_client::Paths);

impl BoxServing for TunnelServing {
    /// The tunnel's services without its own pairing check, which the
    /// daemon replaces.
    fn services(&self, client: RemoteClient) -> devlanes_transport::BoxServices {
        devlanes_tunnel::services(self.0.clone(), client, false)
    }

    /// The label the memory tunnel sends too.
    fn label(&self) -> String {
        "devlanes test-box".into()
    }
}

/// The box: engine, daemon socket and the tunnel services behind a memory pipe.
struct BoxSide {
    h: Harness,
    token: CancellationToken,
    server: JoinHandle<Result<(), devlanes_daemon::Error>>,
    accept: JoinHandle<()>,
    transport: MemoryTransport,
}

impl BoxSide {
    /// Starts the daemon socket and the tunnel services for the box under `tmp`.
    async fn start(tmp: &Temp, name: &str, ports: &str) -> Self {
        Self::start_with(tmp, name, ports, None).await
    }

    /// [`BoxSide::start`] with `dialer` in place of the loopback dialer.
    async fn start_with(
        tmp: &Temp,
        name: &str,
        ports: &str,
        dialer: Option<Arc<dyn Dialer>>,
    ) -> Self {
        Self::start_full(tmp, name, ports, dialer, None, true, None, None).await
    }

    /// [`BoxSide::start`] for a box whose proxy reports `https_port`.
    async fn start_on_https(tmp: &Temp, name: &str, ports: &str, https_port: u16) -> Self {
        Self::start_full(tmp, name, ports, None, Some(https_port), true, None, None).await
    }

    /// [`BoxSide::start`] for a box with `remote.require_pairing: false`,
    /// which serves every client.
    async fn start_unpaired(tmp: &Temp, name: &str, ports: &str) -> Self {
        Self::start_full(tmp, name, ports, None, None, false, None, None).await
    }

    /// [`BoxSide::start`] for a box with `remote.allow_connections: false`,
    /// whose tunnel turns every client away with `reason`.
    async fn start_refusing(tmp: &Temp, name: &str, ports: &str, reason: &str) -> Self {
        Self::start_full(
            tmp,
            name,
            ports,
            None,
            None,
            true,
            Some(reason.to_owned()),
            None,
        )
        .await
    }

    /// [`BoxSide::start`] for a box that also pairs peer to peer and serves
    /// the clients paired that way over `peer`, as the binary wires it.
    async fn start_peer(tmp: &Temp, name: &str, ports: &str, peer: Arc<dyn PeerEndpoint>) -> Self {
        Self::start_full(tmp, name, ports, None, None, true, None, Some(peer)).await
    }

    /// [`BoxSide::start_with`], with the HTTPS port the box reports in the
    /// handshake when `https_port` is set, serving only paired clients with
    /// `require_pairing`, as a box does by default, or no client at all with
    /// a `refusal`, and clients paired peer to peer over `peer`.
    #[allow(clippy::too_many_arguments)]
    async fn start_full(
        tmp: &Temp,
        name: &str,
        ports: &str,
        dialer: Option<Arc<dyn Dialer>>,
        https_port: Option<u16>,
        require_pairing: bool,
        refusal: Option<String>,
        peer: Option<Arc<dyn PeerEndpoint>>,
    ) -> Self {
        let home = tmp.path.join(format!("{name}-srv"));
        let options = Options {
            home: home.clone(),
            socket: crate::endpoint(&home, "run/d.sock"),
        };
        let paths = devlanes_client::Paths {
            run: home.join("run"),
            socket: options.socket.clone(),
            db: home.join("state.db"),
            logs: home.join("logs"),
            home,
        };
        let serving = peer
            .is_some()
            .then(|| Arc::new(TunnelServing(paths.clone())) as Arc<dyn BoxServing>);
        let h = engine_with_peer(&tmp.path.join(name), ports, None, None, peer, serving).await;
        let server = Server::bind(options).await.expect("bind");
        let token = server.shutdown_token();
        let handler: Arc<dyn Handler> = Arc::new(h.engine.clone());
        let server = tokio::spawn(server.run(handler, || Ok(())));
        let (transport, mut listener) = memory_transport();
        let mut serve_options = ServeOptions::new("devlanes test-box");
        // As `devlanes tunnel --stdio` does, from the box daemon's `daemon.status`.
        serve_options.box_info = devlanes_tunnel::box_info(&paths).await.expect("box info");
        if https_port.is_some() {
            serve_options.box_info.https_port = https_port;
        }
        let mut services = devlanes_tunnel::services(
            paths,
            RemoteClient {
                pid: 1,
                ssh: Some("memory".into()),
                since_ms: 0,
                ..RemoteClient::default()
            },
            require_pairing,
        );
        if let Some(dialer) = dialer {
            services.dialer = dialer;
        }
        let accept = tokio::spawn(async move {
            while let Some(stream) = listener.accept().await {
                let services = services.clone();
                let options = serve_options.clone();
                let refusal = refusal.clone();
                tokio::spawn(async move {
                    // As `devlanes tunnel --stdio` does with connections off.
                    let _ = match refusal {
                        Some(reason) => {
                            devlanes_transport::refuse(stream, reason, options.timing).await
                        }
                        None => serve(stream, services, options).await,
                    };
                });
            }
        });
        Self {
            h,
            token,
            server,
            accept,
            transport,
        }
    }

    /// A fresh one-time code from `daemon pair` on the box.
    async fn code(&self) -> String {
        pairing_code(&self.h.engine).await
    }

    /// Stops the box daemon (and with it every unit).
    async fn stop(self) {
        self.accept.abort();
        self.token.cancel();
        let _ = self.server.await;
        self.h.close().await;
    }
}

/// A fresh one-time code from `daemon pair` on the box engine `engine`.
async fn pairing_code(engine: &Engine) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1 << 32);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let request = Request {
        id,
        method: Method::RemotePair,
        params: json!({}),
        context: Context::default(),
    };
    let (session, _frames) = Session::local(id);
    let paired = engine.handle(request, session).await.expect("daemon pair");
    paired["code"].as_str().expect("a code").to_owned()
}

/// Pairing for a session a test opens itself: it holds no token, gives
/// `code` when the box asks and keeps the token it gets in memory.
struct OneCode {
    code: String,
    token: std::sync::Mutex<Option<String>>,
}

impl OneCode {
    /// Gives `code`.
    fn new(code: String) -> Arc<Self> {
        Arc::new(Self {
            code,
            token: std::sync::Mutex::new(None),
        })
    }
}

#[async_trait::async_trait]
impl devlanes_transport::PairingClient for OneCode {
    async fn token(&self) -> Option<String> {
        self.token.lock().ok()?.clone()
    }

    async fn code(&self, _: devlanes_transport::PairingReason) -> Option<String> {
        Some(self.code.clone())
    }

    async fn store(&self, token: String) -> Result<(), devlanes_transport::BoxError> {
        *self.token.lock().map_err(|_| "poisoned")? = Some(token);
        Ok(())
    }
}

/// The password [`SignIn`] accepts.
const PASSWORD: &str = "hunter2";

/// Stops the first caller that passes while armed until the test releases it.
#[derive(Default)]
struct Gate {
    armed: AtomicBool,
    reached: tokio::sync::Notify,
    released: tokio::sync::Notify,
}

impl Gate {
    /// Makes the next [`Gate::pass`] wait.
    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    /// Waits for [`Gate::release`] when armed, disarming the gate.
    async fn pass(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.reached.notify_one();
            self.released.notified().await;
        }
    }

    /// Resolves once a caller waits at the gate.
    async fn reached(&self) {
        self.reached.notified().await;
    }

    /// Lets the waiting caller, or the next one, through.
    fn release(&self) {
        self.released.notify_one();
    }
}

/// What a test controls in a client's [`MemoryConnector`], set before the
/// client starts when its restore must see it.
#[derive(Default)]
struct Controls {
    /// While set, connecting asks for [`PASSWORD`] first.
    sign_in: AtomicBool,
    /// Box name and `connected_before` of every transport handed out, in order.
    handed_out: std::sync::Mutex<Vec<(String, bool)>>,
    /// Holds the connector before it hands out a transport, which is where
    /// the daemon opens a link.
    open: Gate,
    /// Holds an attempt whose password prompt got no answer before it fails.
    unanswered: Gate,
    /// Boxes reached by a command rather than ssh.
    commands: std::sync::Mutex<std::collections::BTreeSet<String>>,
    /// Mirror on `127.0.0.1` too, where the box's services on this shared
    /// machine already listen, as a client does where a program holds a box
    /// port on one family only.
    both_loopbacks: AtomicBool,
    /// What the client writes on its newest link.
    writes: WriteMeter,
    /// While set, asking which process holds a port never answers, as `lsof`
    /// can hang on macOS.
    stuck_lookups: AtomicBool,
    /// The first retry delay of links opened after it is set, in place of
    /// the connector's 50 ms. A long one keeps a failed link in
    /// `reconnecting` until the test stops it, so a late observer still sees
    /// that state.
    retry_after: std::sync::Mutex<Option<Duration>>,
}

/// The client's port holder lookups, which [`Controls::stuck_lookups`] holds.
struct Lookups(Arc<Controls>);

#[async_trait::async_trait]
impl PortInspector for Lookups {
    /// Unknown, or never when the lookups are stuck.
    async fn holder(&self, _: u16) -> Option<u32> {
        if self.0.stuck_lookups.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        None
    }
}

/// Counts the bytes a client writes on its newest link, and can hold them at
/// a count, like a box that stopped reading, until the test severs the link.
struct WriteMeter {
    written: AtomicU64,
    /// No write on a link goes past this many bytes; `u64::MAX` holds nothing.
    limit: AtomicU64,
}

impl Default for WriteMeter {
    /// Counts from zero and holds nothing.
    fn default() -> Self {
        Self {
            written: AtomicU64::new(0),
            limit: AtomicU64::new(u64::MAX),
        }
    }
}

impl WriteMeter {
    /// Bytes the client wrote on its newest link so far.
    fn written(&self) -> u64 {
        self.written.load(Ordering::SeqCst)
    }

    /// Holds the writes of the next links once `limit` bytes went out on one.
    fn hold_at(&self, limit: u64) {
        self.limit.store(limit, Ordering::SeqCst);
    }

    /// Holds nothing on the next links.
    fn release(&self) {
        self.limit.store(u64::MAX, Ordering::SeqCst);
    }
}

/// A client's end of a memory link, counted and held by [`Controls::writes`].
struct Metered {
    inner: BoxDuplex,
    controls: Arc<Controls>,
}

impl tokio::io::AsyncRead for Metered {
    /// Reads from the link as it is.
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for Metered {
    /// Writes up to the limit, counting what went out, and then nothing.
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        use std::task::Poll;
        let this = self.get_mut();
        let meter = &this.controls.writes;
        let room = meter
            .limit
            .load(Ordering::SeqCst)
            .saturating_sub(meter.written());
        if room == 0 {
            // A memory link wakes the writer it parked when the test severs
            // it, and a flush then fails like the write would.
            return match std::pin::Pin::new(&mut this.inner).poll_flush(cx) {
                Poll::Ready(Ok(())) | Poll::Pending => Poll::Pending,
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            };
        }
        let allowed = buf.len().min(usize::try_from(room).unwrap_or(usize::MAX));
        let poll = std::pin::Pin::new(&mut this.inner).poll_write(cx, &buf[..allowed]);
        if let Poll::Ready(Ok(sent)) = poll {
            meter.written.fetch_add(sent as u64, Ordering::SeqCst);
        }
        poll
    }

    /// Flushes the link.
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    /// Shuts the link down.
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// A connector handing out each test box's memory transport by box name.
struct MemoryConnector {
    boxes: BTreeMap<String, MemoryTransport>,
    controls: Arc<Controls>,
}

#[async_trait::async_trait]
impl RemoteConnector for MemoryConnector {
    /// The in-memory pipe to the test box named `host`, recorded in
    /// `remote_hosts` as `memory`, or as `command` for a box in
    /// [`Controls::commands`], as the composition root does for a box with a
    /// configured command.
    async fn transport(
        &self,
        host: &str,
        prompts: Arc<dyn RemotePrompter>,
        connected_before: bool,
    ) -> Result<RemoteTransport, RpcError> {
        self.controls.open.pass().await;
        match self.boxes.get(host) {
            Some(transport) => {
                self.controls
                    .handed_out
                    .lock()
                    .expect("handed out")
                    .push((host.to_owned(), connected_before));
                Ok(RemoteTransport {
                    transport: Arc::new(SignIn {
                        host: host.to_owned(),
                        inner: transport.clone(),
                        prompts,
                        controls: self.controls.clone(),
                    }),
                    kind: if self
                        .controls
                        .commands
                        .lock()
                        .expect("commands")
                        .contains(host)
                    {
                        "command"
                    } else {
                        "memory"
                    },
                })
            }
            None => Err(RpcError::new("bad_request", json!({"host": host}), 2)),
        }
    }

    /// `127.0.0.1` belongs to the box's services on this shared machine,
    /// unless [`Controls::both_loopbacks`] asks for it too.
    fn mirror_addresses(&self) -> Vec<IpAddr> {
        if self.controls.both_loopbacks.load(Ordering::SeqCst) {
            vec![
                std::net::Ipv4Addr::LOCALHOST.into(),
                Ipv6Addr::LOCALHOST.into(),
            ]
        } else {
            vec![Ipv6Addr::LOCALHOST.into()]
        }
    }

    /// Fast retries keep the reconnect checks short, unless
    /// [`Controls::retry_after`] asks for a longer first delay.
    fn backoff(&self) -> Backoff {
        let initial = self
            .controls
            .retry_after
            .lock()
            .expect("retry delay")
            .unwrap_or(Duration::from_millis(50));
        Backoff::new(initial, Duration::from_millis(200))
    }
}

/// A box's memory transport that, while [`Controls::sign_in`] is set, asks for
/// [`PASSWORD`] the way ssh asks through askpass, and fails like ssh rejecting
/// the first login when the answer is missing or wrong. Its links go through
/// [`Controls::writes`].
struct SignIn {
    host: String,
    inner: MemoryTransport,
    prompts: Arc<dyn RemotePrompter>,
    controls: Arc<Controls>,
}

#[async_trait::async_trait]
impl Transport for SignIn {
    /// Asks first when a sign-in is required, then connects, counting the
    /// new link's writes from zero.
    async fn connect(&self) -> Result<BoxConnection, devlanes_transport::TransportError> {
        if self.controls.sign_in.load(Ordering::SeqCst) {
            let answer = self
                .prompts
                .ask(RemotePrompt {
                    host: self.host.clone(),
                    prompt: format!("{}'s password: ", self.host),
                    kind: "secret",
                })
                .await;
            if answer.is_none() {
                self.controls.unanswered.pass().await;
            }
            if answer.as_deref() != Some(PASSWORD) {
                return Err(devlanes_transport::TransportError::auth_failed(
                    "Permission denied (password).",
                ));
            }
        }
        let pipe = self.inner.connect_pipe()?;
        self.controls.writes.written.store(0, Ordering::SeqCst);
        Ok(mux_client(Box::new(Metered {
            inner: Box::new(pipe),
            controls: self.controls.clone(),
        })))
    }
}

/// The client's proxy, fed like the composition root feeds it.
struct ProxyRoutes {
    proxy: devlanes_proxy::Proxy,
    /// With HTTPS: the port this machine reports as its own (nothing listens
    /// there) and the CA that box ports serve with.
    tls: Option<(u16, Arc<CertificateAuthority>)>,
    box_ports: devlanes_proxy::ScopedPorts,
    shutdown: CancellationToken,
    /// Every published table's box routes, as `(host, port)`, in order.
    published: Published,
    /// Every published box route's `(host, pool_key)`, in order.
    pool_keys: PoolKeys,
}

/// The box routes of each table a client published, oldest first.
type Published = Arc<std::sync::Mutex<Vec<Vec<(String, u16)>>>>;

/// The pool key of each box route a client published, oldest first.
type PoolKeys = Arc<std::sync::Mutex<Vec<(String, Option<String>)>>>;

impl ProxyRoutes {
    /// Feeds `proxy`, with HTTPS on `tls` when set; `shutdown` stops box ports.
    fn new(
        proxy: devlanes_proxy::Proxy,
        tls: Option<(u16, Arc<CertificateAuthority>)>,
        shutdown: CancellationToken,
        published: Published,
        pool_keys: PoolKeys,
    ) -> Self {
        Self {
            proxy,
            tls,
            box_ports: devlanes_proxy::ScopedPorts::default(),
            shutdown,
            published,
            pool_keys,
        }
    }
}

impl RouteSink for ProxyRoutes {
    /// Reports the HTTPS port, when there is one.
    fn status(&self) -> Value {
        match &self.tls {
            Some((port, _)) => json!({"https": {"bound": true, "port": port}}),
            None => Value::Null,
        }
    }

    /// Serves the box port with the CA, as the composition root does.
    fn open_box_port(&self, port: u16) -> std::io::Result<()> {
        let Some((_, ca)) = &self.tls else {
            return Err(std::io::ErrorKind::Unsupported.into());
        };
        self.box_ports
            .open(&self.proxy, port, ca.clone(), &self.shutdown)
    }

    /// Stops a box port's listeners; resolves once they are closed.
    fn close_box_port(&self, port: u16) -> BoxFuture<'static, ()> {
        Box::pin(self.box_ports.close(port))
    }

    /// Converts and swaps the route table.
    fn publish(&self, routes: Vec<RouteEntry>) {
        let remote = routes
            .iter()
            .filter(|entry| entry.remote)
            .map(|entry| (entry.host.clone(), entry.port))
            .collect();
        self.published.lock().expect("published").push(remote);
        self.pool_keys.lock().expect("pool keys").extend(
            routes
                .iter()
                .filter(|entry| entry.remote)
                .map(|entry| (entry.host.clone(), entry.pool_key.clone())),
        );
        let routes = routes
            .into_iter()
            .map(|entry| {
                let upstream = match entry.address {
                    Some(ip) => devlanes_proxy::Upstream::Address((ip, entry.port).into()),
                    None => devlanes_proxy::Upstream::Local(entry.port),
                };
                let mut route = devlanes_proxy::Route::new(entry.host, upstream);
                route.fallback = entry.fallback;
                route.state = match entry.status {
                    RouteStatus::Ready => devlanes_proxy::RouteState::Ready,
                    RouteStatus::Idle => devlanes_proxy::RouteState::Idle,
                    RouteStatus::Starting => devlanes_proxy::RouteState::Starting,
                    RouteStatus::Failed { log_tail } => {
                        devlanes_proxy::RouteState::Failed { log_tail }
                    }
                    RouteStatus::Reconnecting => devlanes_proxy::RouteState::Reconnecting,
                    RouteStatus::SignInNeeded => devlanes_proxy::RouteState::SignInNeeded,
                    RouteStatus::PairingNeeded => devlanes_proxy::RouteState::PairingNeeded,
                };
                route.start_hint = entry.start_hint;
                route.remote = entry.remote;
                route.certificate_names = entry.certificate_names;
                route.listen_port = entry.box_https_port;
                route.pool_key = entry.pool_key;
                route
            })
            .collect();
        if let Ok(table) = devlanes_proxy::RouteTable::new(routes) {
            self.proxy.replace_routes(table);
        }
    }
}

/// The client engine plus its plain-HTTP proxy port.
struct ClientSide {
    h: Harness,
    proxy_port: u16,
    proxy_stop: CancellationToken,
    controls: Arc<Controls>,
    /// Each box's engine by name, for the pairing codes [`ClientSide::connect`] uses.
    box_engines: BTreeMap<String, Engine>,
    /// The box routes of every table the client published.
    published: Published,
    /// The pool key of every box route the client published.
    pool_keys: PoolKeys,
}

impl ClientSide {
    /// A client engine whose `connect box` reaches `side`'s box.
    async fn start(tmp: &Temp, name: &str, ports: &str, side: &BoxSide) -> Self {
        Self::start_with(tmp, name, ports, &[("box", side)], None).await
    }

    /// [`ClientSide::start`] with `controls` set up by the test.
    async fn start_controlled(
        tmp: &Temp,
        name: &str,
        ports: &str,
        side: &BoxSide,
        controls: Arc<Controls>,
    ) -> Self {
        Self::start_full(tmp, name, ports, &[("box", side)], None, controls, None).await
    }

    /// A client engine that dials paired boxes through `peer`. It reaches
    /// each of `boxes` by name as [`ClientSide::start_with`] does.
    async fn start_peer(
        tmp: &Temp,
        name: &str,
        ports: &str,
        boxes: &[(&str, &BoxSide)],
        peer: Arc<dyn PeerEndpoint>,
    ) -> Self {
        Self::start_full(tmp, name, ports, boxes, None, Arc::default(), Some(peer)).await
    }

    /// A client engine whose `connect <name>` reaches each named box, with
    /// HTTPS on `tls` (its own reported port and CA) when set.
    async fn start_with(
        tmp: &Temp,
        name: &str,
        ports: &str,
        boxes: &[(&str, &BoxSide)],
        tls: Option<(u16, Arc<CertificateAuthority>)>,
    ) -> Self {
        Self::start_full(tmp, name, ports, boxes, tls, Arc::default(), None).await
    }

    /// [`ClientSide::start_with`] with `controls` set up by the test. With
    /// `peer`, it dials paired boxes through it.
    async fn start_full(
        tmp: &Temp,
        name: &str,
        ports: &str,
        boxes: &[(&str, &BoxSide)],
        tls: Option<(u16, Arc<CertificateAuthority>)>,
        controls: Arc<Controls>,
        peer: Option<Arc<dyn PeerEndpoint>>,
    ) -> Self {
        let proxy = devlanes_proxy::Proxy::new(
            devlanes_proxy::ProxyConfig::default(),
            devlanes_proxy::RouteTable::default(),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("proxy listener");
        let proxy_port = listener.local_addr().expect("proxy addr").port();
        let proxy_stop = CancellationToken::new();
        let serving = proxy.clone();
        let stop = proxy_stop.clone();
        tokio::spawn(async move {
            let _ = serving.serve(listener, stop).await;
        });
        let connector = Arc::new(MemoryConnector {
            boxes: boxes
                .iter()
                .map(|(name, side)| ((*name).to_owned(), side.transport.clone()))
                .collect(),
            controls: controls.clone(),
        });
        let published = Published::default();
        let pool_keys = PoolKeys::default();
        let h = engine_full(
            &tmp.path.join(name),
            ports,
            Some(connector),
            Some(Arc::new(ProxyRoutes::new(
                proxy,
                tls,
                proxy_stop.clone(),
                published.clone(),
                pool_keys.clone(),
            ))),
            peer,
            None,
            Some(Arc::new(Lookups(controls.clone()))),
        )
        .await;
        Self {
            h,
            proxy_port,
            proxy_stop,
            controls,
            box_engines: boxes
                .iter()
                .map(|(name, side)| ((*name).to_owned(), side.h.engine.clone()))
                .collect(),
            published,
            pool_keys,
        }
    }

    /// `host ls` entry of the box.
    async fn host(&self) -> Value {
        self.host_named("box").await
    }

    /// `host ls` entry of the box called `name`.
    async fn host_named(&self, name: &str) -> Value {
        let list = self
            .h
            .call(Method::HostList, json!({}), Context::default())
            .await
            .expect("host ls");
        list["items"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["host"] == name))
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// `connect <name> --background` with a fresh pairing code from the box,
    /// which must succeed. A box that does not ask for the code, because this
    /// client holds a token or it pairs nobody, leaves the code unused.
    ///
    /// The code answers every question, so a sign-in prompt here is a failure.
    /// It fails the test at once: unanswered, the daemon would wait for the
    /// answer longer than the test's own limit, and the test would end in a
    /// timeout that names nothing.
    async fn connect(&self, name: &str) {
        let params = self.connect_params(name).await;
        let (session, mut frames) = self.h.session();
        let call = self
            .h
            .call_on(Method::Connect, params, Context::default(), &session);
        tokio::pin!(call);
        let mut reading = true;
        let connected = loop {
            tokio::select! {
                result = &mut call => break result.expect("connect"),
                frame = frames.recv(), if reading => match frame {
                    // A notice needs no answer, so it cannot hold the connect up.
                    Some(Frame::Control(Control::Event(event)))
                        if event.event == PROMPT_EVENT && event.data["kind"] != "notify" =>
                    {
                        panic!("connect {name} asked a prompt: {}", event.data);
                    }
                    Some(_) => {}
                    // The session closed; only the answer is left to wait for.
                    None => reading = false,
                },
            }
        };
        assert_eq!(connected["state"], "connected", "{connected}");
    }

    /// `connect` params for `name` in the background with a fresh pairing
    /// code from that box, as `remote connect <name> --background --code`.
    async fn connect_params(&self, name: &str) -> Value {
        let code = match self.box_engines.get(name) {
            Some(engine) => Some(pairing_code(engine).await),
            None => None,
        };
        json!({"host": name, "background": true, "code": code})
    }

    /// Box ports this client mirrors.
    async fn mirrored(&self) -> Vec<u16> {
        self.host().await["ports"]
            .as_array()
            .map(|ports| {
                ports
                    .iter()
                    .filter_map(|p| p["port"].as_u64())
                    .filter_map(|p| u16::try_from(p).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// State of `host` in the client's `hosts` listing.
    async fn route_state(&self, host: &str) -> Option<String> {
        let hosts = self
            .h
            .call(Method::Hosts, json!({}), Context::default())
            .await
            .ok()?;
        hosts["items"]
            .as_array()?
            .iter()
            .find(|item| item["host"] == host)
            .and_then(|item| item["state"].as_str())
            .map(str::to_owned)
    }

    /// Stops the client engine and proxy.
    async fn stop(self) {
        self.proxy_stop.cancel();
        self.h.close().await;
    }
}

/// True when this machine has an IPv6 loopback to mirror on.
async fn ipv6_loopback() -> bool {
    tokio::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0))
        .await
        .is_ok()
}

/// Box lanes from `status --all`.
async fn box_lanes(h: &Harness) -> Vec<LaneSummary> {
    let value = h
        .call(Method::Status, json!({"all": true}), Context::default())
        .await
        .expect("box status");
    serde_json::from_value::<Page<LaneSummary>>(value)
        .expect("page")
        .items
}

/// The default port of `unit` in the box lane with `index`.
async fn box_port(h: &Harness, index: u32, unit: &str) -> u16 {
    let lanes = box_lanes(h).await;
    let lane = lanes
        .iter()
        .find(|lane| lane.index == Some(index))
        .unwrap_or_else(|| panic!("no box lane {index}"));
    lane.units
        .iter()
        .find(|u| u.name == unit)
        .and_then(|u| u.ports.get("default").copied())
        .unwrap_or_else(|| panic!("no port for {unit}"))
}

/// Round-trips a line through `[::1]:<port>`.
async fn echo(port: u16) -> bool {
    let attempt = async {
        let mut stream = TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await.ok()?;
        stream.write_all(b"ping\n").await.ok()?;
        let mut buffer = [0u8; 5];
        stream.read_exact(&mut buffer).await.ok()?;
        Some(&buffer == b"ping\n")
    };
    tokio::time::timeout(Duration::from_secs(5), attempt)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

/// One GET through the client's proxy with `Host: host`.
async fn http_get(port: u16, host: &str) -> Option<String> {
    let attempt = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut response = String::new();
        stream.read_to_string(&mut response).await.ok()?;
        Some(response)
    };
    tokio::time::timeout(Duration::from_secs(5), attempt)
        .await
        .ok()
        .flatten()
}

/// A 2.5 MiB synced file of text, bytes zstd cannot shrink (xorshift) and text
/// again, 1 MiB, 1 MiB and 0.5 MiB. With the tunnel's 1 MiB `CHUNK` that is
/// three chunks: the first goes compressed, the second raw, and the third raw
/// too, since the rest of a file goes raw once a chunk does not shrink.
fn bundle() -> Vec<u8> {
    const MIB: usize = 1024 * 1024;
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let noise = std::iter::repeat_with(move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 32) as u8
    });
    let text = || {
        b"export const greeting = 'hello';\n"
            .iter()
            .copied()
            .cycle()
    };
    text()
        .take(MIB)
        .chain(noise.take(MIB))
        .chain(text().take(MIB / 2))
        .collect()
}

/// Whether `path` exists, false when that cannot be told, as `Path::exists`.
async fn exists(path: &Path) -> bool {
    tokio::fs::try_exists(path).await.unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread")]
/// Connect mirrors ports and hostnames (hidden units and foreign hostnames
/// excluded, a busy local port reported), the box reports its info and lists
/// the client by id, a folder syncs into the devlanes-owned root (a file in
/// compressed and raw chunks among them), a lane started mid-session gets
/// listeners, a reconnect keeps listeners and resends no unchanged file, a failed
/// link unmirrors, and disconnect cleans up.
async fn remote_box_end_to_end() {
    if !ipv6_loopback().await {
        eprintln!("skipping remote_box_end_to_end: no IPv6 loopback");
        return;
    }
    tokio::time::timeout(LIMIT * 2, async {
        let tmp = temp();
        let main = repo(&tmp.path, "boxrepo", BOX);
        tokio::fs::create_dir_all(main.join("ext/js"))
            .await
            .expect("ext");
        tokio::fs::write(main.join("ext/manifest.json"), b"{\"v\":1}")
            .await
            .expect("manifest");
        tokio::fs::write(main.join("ext/js/app.js"), b"console.log(1)")
            .await
            .expect("app");
        let bundle = bundle();
        tokio::fs::write(main.join("ext/js/bundle.js"), &bundle)
            .await
            .expect("bundle");
        let side = BoxSide::start(&tmp, "box", "29000-29499").await;
        side.h
            .call(Method::Start, json!({}), cx(&main))
            .await
            .expect("box start");
        let (web, echo_port, secret) = (
            box_port(&side.h, 0, "web").await,
            box_port(&side.h, 0, "echo").await,
            box_port(&side.h, 0, "secret").await,
        );

        let client = ClientSide::start(&tmp, "client", "28000-28499", &side).await;
        // The sync root is always $DEVLANES_HOME/sync/<host>/<project>/<lane>/<leaf>;
        // a marked destination may be pruned, anything else there is stale.
        let out = client.h.home.join("sync/box/boxapp/boxapp@0/ext");
        tokio::fs::create_dir_all(&out).await.expect("dest");
        tokio::fs::write(out.join(devlanes_sync::OWNER_MARKER), b"")
            .await
            .expect("marker");
        tokio::fs::write(out.join("stale.txt"), b"old")
            .await
            .expect("stale");
        // Something on this machine holds the web port on ::1: this listener, or
        // (when the bind fails) whatever already had it.
        let squatter = tokio::net::TcpListener::bind((Ipv6Addr::LOCALHOST, web))
            .await
            .ok();

        // The box reports its `ports.range` in the handshake, to a paired
        // session only. (Before `connect`, so the client's link stays the
        // transport's last one.)
        let mut options = SessionOptions::new("probe");
        options.client_id = format!("dl_cid_{}", "0".repeat(64));
        options.pairing = Some(OneCode::new(side.code().await));
        let direct = devlanes_transport::Session::connect(&side.transport, options)
            .await
            .expect("session");
        assert_eq!(
            direct.box_info().ports_range.as_deref(),
            Some("29000-29499")
        );
        direct.close();

        client.connect("box").await;

        // Mirrored ports: visible services only.
        let mirrored = eventually(SOON, || async {
            let ports = client.mirrored().await;
            (ports.contains(&web) && ports.contains(&echo_port)).then_some(ports)
        })
        .await
        .expect("ports mirrored");
        assert!(
            !mirrored.contains(&secret),
            "hidden service mirrored: {mirrored:?}"
        );
        assert!(echo(echo_port).await, "raw TCP through the mux");
        assert!(
            TcpStream::connect((Ipv6Addr::LOCALHOST, secret))
                .await
                .is_err(),
            "hidden port has no listener"
        );

        // HTTP through the local proxy to the box service.
        let response = eventually(SOON, || async {
            http_get(client.proxy_port, "web.boxapp.localhost")
                .await
                .filter(|r| r.contains("hello-from-box"))
        })
        .await;
        assert!(response.is_some(), "proxied request reached the box");

        // A busy local port is reported with a clear message, not mirrored.
        let host = client.host().await;
        let busy = format!("port {web} is not mirrored because ");
        assert!(
            host["warnings"]
                .as_array()
                .is_some_and(|w| w.iter().any(|m| m
                    .as_str()
                    .is_some_and(|m| m.starts_with(&busy) && m.ends_with(" uses it here")))),
            "{host}"
        );
        drop(squatter);

        // A box hostname outside .localhost is neither routed nor certified here.
        assert!(
            host["skipped_hosts"]
                .as_array()
                .is_some_and(|h| h.iter().any(|h| h["host"] == "api.example.com")),
            "{host}"
        );
        assert_eq!(client.route_state("api.example.com").await, None);

        // The box lists its connected client by the id the client keeps in its
        // home, with its host name.
        let client_id = tokio::fs::read_to_string(client.h.home.join("client-id"))
            .await
            .expect("the client stored its id");
        let status = side
            .h
            .call(Method::Status, json!({"all": true}), Context::default())
            .await
            .expect("box status");
        let listed = status["clients"]
            .as_array()
            .and_then(|clients| clients.iter().find(|c| c["id"] == client_id.trim()))
            .cloned();
        let listed = listed.unwrap_or_else(|| panic!("box status lists the client: {status}"));
        assert!(listed["name"].is_string(), "{listed}");

        // Sync: what differs from the marked destination, stale files pruned, then
        // changes and deletions. The box's `to:` is ignored.
        let copied = eventually(SOON, || async {
            (tokio::fs::read(out.join("js/app.js")).await.ok()? == b"console.log(1)"
                && tokio::fs::read(out.join("js/bundle.js")).await.ok()? == bundle
                && !exists(&out.join("stale.txt")).await)
                .then_some(())
        })
        .await;
        assert!(copied.is_some(), "initial copy and prune");
        assert!(!exists(&client.h.home.join("ext-out")).await);
        tokio::fs::write(main.join("ext/js/app.js"), b"console.log(2)")
            .await
            .expect("edit");
        tokio::fs::remove_file(main.join("ext/manifest.json"))
            .await
            .expect("delete");
        let followed = eventually(SOON, || async {
            (tokio::fs::read(out.join("js/app.js")).await.ok()? == b"console.log(2)"
                && !exists(&out.join("manifest.json")).await)
                .then_some(())
        })
        .await;
        assert!(followed.is_some(), "changes and deletions follow");

        // A lane started mid-session gets listeners.
        let second = tmp.path.join("box-wt2");
        worktree(&main, &second, "feat/two");
        side.h
            .call(Method::LaneList, json!({}), cx(&second))
            .await
            .expect("box lane list");
        side.h
            .call(Method::Start, json!({"units": ["echo"]}), cx(&second))
            .await
            .expect("box start lane 1");
        let late = box_port(&side.h, 1, "echo").await;
        let reached = eventually(SOON, || async { echo(late).await.then_some(()) }).await;
        assert!(reached.is_some(), "new lane's port mirrored live");

        // Reconnect: listeners stay bound, routes say reconnecting, the new snapshot wins.
        side.transport.refuse(false);
        side.transport.last_link().expect("link").sever();
        let down = eventually(SOON, || async {
            (client.host().await["state"] == "reconnecting").then_some(())
        })
        .await;
        assert!(down.is_some(), "link reports reconnecting");
        // The mirror republishes routes after it sees the link go down, a moment
        // after `host.list` does; the link stays down until `accept` below.
        let route = eventually(SOON, || async {
            let state = client.route_state("web.boxapp.localhost").await;
            (state.as_deref() == Some("reconnecting")).then_some(())
        })
        .await;
        assert!(
            route.is_some(),
            "route reads reconnecting while the link is down: {:?}",
            client.route_state("web.boxapp.localhost").await
        );
        assert_eq!(client.host().await["state"], "reconnecting");
        assert!(
            TcpStream::connect((Ipv6Addr::LOCALHOST, echo_port))
                .await
                .is_ok(),
            "listener stays bound while reconnecting"
        );
        side.h
            .call(Method::Stop, json!({"units": ["web"]}), cx(&main))
            .await
            .expect("box stop web");
        side.transport.accept();
        let replaced = eventually(SOON, || async {
            let state = client.route_state("web.boxapp.localhost").await?;
            (client.host().await["state"] == "connected"
                && state != "reconnecting"
                && state != "ready")
                .then_some(state)
        })
        .await;
        assert!(
            replaced.is_some(),
            "snapshot after reconnect replaced web's state"
        );
        assert!(
            eventually(SOON, || async { echo(echo_port).await.then_some(()) })
                .await
                .is_some(),
            "echo works after reconnect"
        );
        // The new subscription sent this machine's manifest: it reaches "watching"
        // without writing a file (the previous one wrote several).
        let resynced = eventually(SOON, || async {
            let host = client.host().await;
            let sync = host["syncs"].as_array()?.first()?.clone();
            (sync["state"] == "watching" && sync["written"] == 0).then_some(sync)
        })
        .await;
        assert!(
            resynced.is_some(),
            "unchanged files were resent after reconnect: {}",
            client.host().await
        );
        assert_eq!(
            tokio::fs::read(out.join("js/app.js")).await.ok().as_deref(),
            Some(&b"console.log(2)"[..])
        );

        // A link that fails for good unbinds and unroutes, but stays listed.
        side.transport.refuse(true);
        side.transport.last_link().expect("link").sever();
        let failed = eventually(SOON, || async {
            let host = client.host().await;
            (host["state"] == "failed").then_some(host)
        })
        .await
        .expect("link failed");
        assert_eq!(failed["routes"], json!([]), "{failed}");
        let unbound = eventually(SOON, || async {
            TcpStream::connect((Ipv6Addr::LOCALHOST, echo_port))
                .await
                .is_err()
                .then_some(())
        })
        .await;
        assert!(unbound.is_some(), "listeners close when the link fails");
        assert_eq!(client.route_state("web.boxapp.localhost").await, None);
        side.transport.accept();

        // Disconnect unbinds and unroutes.
        client
            .h
            .call(
                Method::Disconnect,
                json!({"host": "box"}),
                Context::default(),
            )
            .await
            .expect("disconnect");
        assert_eq!(client.route_state("web.boxapp.localhost").await, None);
        let unbound = eventually(SOON, || async {
            TcpStream::connect((Ipv6Addr::LOCALHOST, echo_port))
                .await
                .is_err()
                .then_some(())
        })
        .await;
        assert!(unbound.is_some(), "listeners close on disconnect");
        let stored = client.host().await;
        assert_eq!(
            stored["state"], "disconnected",
            "remote_hosts keeps the box: {stored}"
        );

        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

/// A box lane with a serving unit and an idle one.
const POOLED_BOX: &str = r#"project: pooledbox
services:
  web:
    run: "http hello-from-box"
  echo:
    run: tcp-echo
"#;

/// The ports of every unit in `project`'s lanes on `h`.
async fn project_ports(h: &Harness, project: &str) -> Vec<u16> {
    box_lanes(h)
        .await
        .iter()
        .filter(|lane| lane.project == project)
        .flat_map(|lane| {
            lane.units
                .iter()
                .flat_map(|unit| unit.ports.values().copied())
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
/// Box and client allocate from the same pool. Idle box units are not mirrored,
/// the client's lane 0 keeps clear of every box port, and a local fixed block
/// over a mirrored port wins: the mirror lets go before the local service starts.
async fn shared_pool_keeps_box_and_local_ports_apart() {
    if !ipv6_loopback().await {
        eprintln!("skipping shared_pool_keeps_box_and_local_ports_apart: no IPv6 loopback");
        return;
    }
    tokio::time::timeout(LIMIT * 2, async {
        let tmp = temp();
        let pool = "27000-27499";
        let box_repo = repo(&tmp.path, "pooledbox", POOLED_BOX);
        let side = BoxSide::start(&tmp, "box", pool).await;
        side.h
            .call(Method::Start, json!({"units": ["echo"]}), cx(&box_repo))
            .await
            .expect("box start echo");
        let (web, echo_port) = (
            box_port(&side.h, 0, "web").await,
            box_port(&side.h, 0, "echo").await,
        );
        let box_ports = project_ports(&side.h, "pooledbox").await;

        let client = ClientSide::start(&tmp, "client", pool, &side).await;
        client
            .h
            .call(
                Method::Connect,
                client.connect_params("box").await,
                Context::default(),
            )
            .await
            .expect("connect");
        let mirrored = eventually(SOON, || async {
            let ports = client.mirrored().await;
            ports.contains(&echo_port).then_some(ports)
        })
        .await
        .expect("echo mirrored");
        assert!(!mirrored.contains(&web), "idle web mirrored: {mirrored:?}");
        assert!(
            TcpStream::connect((Ipv6Addr::LOCALHOST, web))
                .await
                .is_err(),
            "idle web has no listener"
        );

        // A pool-placed local lane 0 shares no port with box lane 0, although
        // both allocate first-fit from the same pool.
        let local_config = POOLED_BOX.replace("pooledbox", "localapp");
        let local_repo = repo(&tmp.path, "localapp", &local_config);
        client
            .h
            .call(Method::Start, json!({"units": ["web"]}), cx(&local_repo))
            .await
            .expect("local start");
        let local_ports = project_ports(&client.h, "localapp").await;
        assert!(!local_ports.is_empty());
        assert!(
            local_ports.iter().all(|port| !box_ports.contains(port)),
            "local {local_ports:?} overlaps box {box_ports:?}"
        );

        // A local lane whose fixed block covers the mirrored echo port: local wins.
        let fixed_config = format!(
            "project: fixedapp\nlanes:\n  block_size: 1\n  vars:\n    port: {echo_port}\nservices:\n  api:\n    run: sleep\n"
        );
        let fixed_repo = repo(&tmp.path, "fixedapp", &fixed_config);
        client
            .h
            .call(Method::Start, json!({}), cx(&fixed_repo))
            .await
            .expect("local fixed start");
        assert_eq!(project_ports(&client.h, "fixedapp").await, [echo_port]);
        let released = eventually(SOON, || async {
            let host = client.host().await;
            let port = host["ports"]
                .as_array()?
                .iter()
                .find(|port| port["port"] == echo_port)?
                .clone();
            (port["addresses"] == json!([])).then_some(host)
        })
        .await
        .expect("mirror released the local port");
        let local_wins = format!(
            "port {echo_port} is not mirrored because it belongs to local lane fixedapp@0 here"
        );
        assert!(
            released["warnings"].as_array().is_some_and(|w| w
                .iter()
                .any(|m| m.as_str().is_some_and(|m| m.starts_with(&local_wins)))),
            "{released}"
        );
        assert!(
            TcpStream::connect((Ipv6Addr::LOCALHOST, echo_port))
                .await
                .is_err(),
            "the mirror no longer listens on the local lane's port"
        );

        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A box lane whose hostname a local lane already serves is skipped whole, with a
/// warning, and none of its ports are mirrored. Stopping the local lane keeps it
/// skipped; cleaning the local lane mirrors it.
async fn colliding_lane_is_skipped() {
    if !ipv6_loopback().await {
        eprintln!("skipping colliding_lane_is_skipped: no IPv6 loopback");
        return;
    }
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let remote_repo = repo(&tmp.path, "boxrepo", BOX);
        let side = BoxSide::start(&tmp, "box", "29500-29999").await;
        side.h
            .call(Method::Start, json!({}), cx(&remote_repo))
            .await
            .expect("box start");
        let local_repo = repo(&tmp.path, "localrepo", BOX);
        let client = ClientSide::start(&tmp, "client", "28500-28999", &side).await;
        client
            .h
            .call(Method::LaneList, json!({}), cx(&local_repo))
            .await
            .expect("local lane list");
        let mut bus = client.h.engine.subscribe();
        client
            .h
            .call(
                Method::Connect,
                client.connect_params("box").await,
                Context::default(),
            )
            .await
            .expect("connect");
        let skipped = eventually(SOON, || async {
            let host = client.host().await;
            host["skipped_lanes"]
                .as_array()
                .filter(|lanes| lanes.iter().any(|l| l["lane"] == "boxapp@0"))
                .map(|_| host.clone())
        })
        .await
        .expect("lane skipped");
        assert_eq!(skipped["ports"], json!([]), "no ports of the skipped lane");
        let warned = tokio::time::timeout(SOON, async {
            loop {
                match bus.recv().await {
                    Ok(event)
                        if event.event == "remote.warning"
                            && event.data["code"] == "lane_skipped" =>
                    {
                        return true;
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return false,
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(warned, "skip is announced");

        // A stopped local lane keeps its view and routes, so the box lane stays
        // skipped through the reconciles the start and the stop trigger. The
        // mirror shows each by the cause it lists for the skip.
        let skipped_for = |cause: &'static str| {
            let client = &client;
            async move {
                let host = eventually(SOON, || async {
                    let host = client.host().await;
                    host["skipped_lanes"]
                        .as_array()?
                        .iter()
                        .any(|l| l["lane"] == "boxapp@0" && l["cause"] == cause)
                        .then_some(host)
                })
                .await;
                match host {
                    Some(host) => host,
                    None => panic!("skipped for {cause}: {}", client.host().await),
                }
            }
        };
        held_events(&mut bus);
        client
            .h
            .call(Method::Start, json!({"units": ["web"]}), cx(&local_repo))
            .await
            .expect("local start");
        skipped_for("local_running").await;
        client
            .h
            .call(Method::Stop, json!({}), cx(&local_repo))
            .await
            .expect("local stop");
        let host = skipped_for("local_stopped").await;
        assert_eq!(host["ports"], json!([]), "{host}");

        // Cleaning the local lane releases its hostnames: the box lane is mirrored.
        let yes = Context {
            yes: true,
            ..cx(&local_repo)
        };
        client
            .h
            .call(Method::LaneClean, json!({}), yes)
            .await
            .expect("local clean");
        let mirrored = eventually(SOON, || async {
            let host = client.host().await;
            let skipped = host["skipped_lanes"]
                .as_array()
                .is_some_and(|lanes| lanes.iter().any(|l| l["lane"] == "boxapp@0"));
            let ports = host["ports"].as_array().is_some_and(|p| !p.is_empty());
            (!skipped && ports).then_some(host)
        })
        .await;
        assert!(
            mirrored.is_some(),
            "box lane mirrored after the local clean"
        );
        // The clean's reconcile comes after every reconcile the start and the
        // stop triggered and skips nothing. A mirror that gave the lane up
        // before it warns again when it skips the lane once more.
        let again: Vec<Value> = held_events(&mut bus)
            .into_iter()
            .filter(|event| {
                event.event == "remote.warning"
                    && event.data["code"] == "lane_skipped"
                    && event.data["lane"] == "boxapp@0"
            })
            .map(|event| event.data)
            .collect();
        assert!(again.is_empty(), "the lane stayed skipped: {again:?}");
        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

/// A box dialer that refuses while `refuse` is set and dials loopback otherwise.
struct SwitchDialer {
    refuse: AtomicBool,
}

#[async_trait::async_trait]
impl Dialer for SwitchDialer {
    /// Fails like a service that stopped listening, or dials it.
    async fn dial(&self, target: &AuthorizedTarget) -> std::io::Result<BoxDuplex> {
        if self.refuse.load(Ordering::SeqCst) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "refused by the test",
            ));
        }
        LoopbackDialer.dial(target).await
    }
}

/// Connects to `[::1]:<port>` and waits until the mirror closes the connection;
/// false when it did not within [`SOON`].
async fn knock(port: u16) -> bool {
    let attempt = async {
        let mut stream = TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await.ok()?;
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).await.ok()
    };
    matches!(tokio::time::timeout(SOON, attempt).await, Ok(Some(_)))
}

/// The events `bus` holds now. Fails when it fell behind and dropped some,
/// since what is left then cannot show that an event never came.
fn held_events(bus: &mut broadcast::Receiver<Event>) -> Vec<Event> {
    let mut events = Vec::new();
    loop {
        match bus.try_recv() {
            Ok(event) => events.push(event),
            Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                panic!("the test's bus subscription dropped {missed} events")
            }
            Err(_) => return events,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
/// A connection the box refuses shows as the port's `last_error` in `host.list`
/// and emits one `open_failed` warning however often it repeats; the next
/// connection that gets through clears the error.
async fn refused_opens_are_reported() {
    if !ipv6_loopback().await {
        eprintln!("skipping refused_opens_are_reported: no IPv6 loopback");
        return;
    }
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let remote_repo = repo(&tmp.path, "boxrepo", BOX);
        let dialer = Arc::new(SwitchDialer {
            refuse: AtomicBool::new(false),
        });
        let side = BoxSide::start_with(&tmp, "box", "25000-25499", Some(dialer.clone())).await;
        side.h
            .call(Method::Start, json!({"units": ["echo"]}), cx(&remote_repo))
            .await
            .expect("box start");
        let echo_port = box_port(&side.h, 0, "echo").await;
        let client = ClientSide::start(&tmp, "client", "25500-25999", &side).await;
        let mut bus = client.h.engine.subscribe();
        client
            .h
            .call(
                Method::Connect,
                client.connect_params("box").await,
                Context::default(),
            )
            .await
            .expect("connect");
        eventually(SOON, || async {
            client.mirrored().await.contains(&echo_port).then_some(())
        })
        .await
        .expect("echo mirrored");

        dialer.refuse.store(true, Ordering::SeqCst);
        for _ in 0..3 {
            assert!(
                knock(echo_port).await,
                "the mirror closes a refused connection"
            );
        }
        let port_entry = || async {
            client.host().await["ports"]
                .as_array()
                .and_then(|ports| ports.iter().find(|port| port["port"] == echo_port).cloned())
                .unwrap_or(Value::Null)
        };
        let failed = eventually(SOON, || async {
            let port = port_entry().await;
            (port["last_error"]["reason"] == "dial_failed").then_some(port)
        })
        .await
        .expect("the refusal is recorded");
        let message = failed["last_error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("refused by the test"), "{failed}");
        assert!(failed["last_error"]["at_ms"].as_u64().is_some(), "{failed}");

        // The mirror closes a refused connection only after it recorded and
        // warned about the failed open, so every knock's warning is on the bus.
        let warnings: Vec<Value> = held_events(&mut bus)
            .into_iter()
            .filter(|event| event.event == "remote.warning" && event.data["code"] == "open_failed")
            .map(|event| event.data)
            .collect();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0]["host"], "box");
        assert_eq!(warnings[0]["port"], echo_port);
        assert_eq!(warnings[0]["lane"], "boxapp@0");
        assert_eq!(warnings[0]["unit"], "echo");
        assert_eq!(warnings[0]["reason"], "dial_failed");

        dialer.refuse.store(false, Ordering::SeqCst);
        assert!(echo(echo_port).await, "the port works again");
        let cleared = eventually(SOON, || async {
            let port = port_entry().await;
            (port["port"] == echo_port && port["last_error"].is_null()).then_some(())
        })
        .await;
        assert!(cleared.is_some(), "a working open clears last_error");

        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

/// A box project with a routed service, an idle one and a task.
const FEED_BOX: &str = r#"project: feedapp
tasks:
  hello: { run: "echo hi" }
services:
  web:
    run: tcp-echo
    hosts: ["web.${{ lane.domain }}"]
  idle:
    run: tcp-echo
"#;

/// Applies `remote.registry` events from `frames` to `registry` until `done`
/// holds; false when the feed went quiet first.
async fn follow_feed(
    frames: &mut tokio::sync::mpsc::Receiver<Frame>,
    registry: &mut devlanes_transport::Registry,
    done: impl Fn(&devlanes_transport::Registry) -> bool,
) -> bool {
    use devlanes_proto::remote::{REGISTRY_CHANGE_EVENT, REGISTRY_SNAPSHOT_EVENT};
    let follow = async {
        while !done(registry) {
            let Some(frame) = frames.recv().await else {
                return false;
            };
            let Frame::Control(Control::Event(event)) = frame else {
                continue;
            };
            if event.event == REGISTRY_SNAPSHOT_EVENT {
                let snapshot = serde_json::from_value(event.data["snapshot"].clone())
                    .expect("snapshot payload");
                registry.replace(snapshot);
            } else if event.event == REGISTRY_CHANGE_EVENT {
                let change =
                    serde_json::from_value(event.data["change"].clone()).expect("change payload");
                registry.apply(change);
            }
        }
        true
    };
    tokio::time::timeout(SOON, follow).await.unwrap_or(false)
}

/// The unit of the box registry named `name`.
fn feed_unit<'a>(
    registry: &'a devlanes_transport::Registry,
    name: &str,
) -> Option<&'a devlanes_transport::UnitInfo> {
    registry.units().find(|unit| unit.key.name == name)
}

#[tokio::test(flavor = "multi_thread")]
/// `remote.registry` sends a snapshot, then follows a lane coming up, a unit
/// starting and stopping and a task run. The task carries its state only. The
/// requesting client is listed by `status` while the feed lasts.
async fn registry_feed_follows_lanes_units_and_tasks() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "feedrepo", FEED_BOX);
        let h = engine_with(&tmp.path.join("box"), "23000-23499", None, None).await;
        let (session, mut frames) = Session::local(9_003);
        let request = Request {
            id: 1,
            method: Method::RemoteRegistry,
            params: json!({"client": {"pid": 7, "since_ms": 0, "id": "0123abcd", "name": "laptop"}}),
            context: Context::default(),
        };
        let engine = h.engine.clone();
        let feeding = session.clone();
        let feed = tokio::spawn(async move { engine.handle(request, feeding).await });
        let mut registry = devlanes_transport::Registry::default();
        let first = tokio::time::timeout(SOON, frames.recv())
            .await
            .expect("the feed sent nothing")
            .expect("the session closed");
        let Frame::Control(Control::Event(first)) = first else {
            panic!("the feed did not start with an event");
        };
        assert_eq!(
            first.event,
            devlanes_proto::remote::REGISTRY_SNAPSHOT_EVENT,
            "{}",
            first.data
        );
        registry.replace(
            serde_json::from_value(first.data["snapshot"].clone()).expect("snapshot payload"),
        );

        let listed = eventually(SOON, || async {
            let status = h
                .call(Method::Status, json!({"all": true}), Context::default())
                .await
                .expect("status");
            (status["clients"][0]["id"] == "0123abcd").then_some(status)
        })
        .await
        .expect("the client is listed");
        assert_eq!(listed["clients"][0]["name"], "laptop", "{listed}");

        h.call(Method::Start, json!({"units": ["web"]}), cx(&main))
            .await
            .expect("start web");
        let up = follow_feed(&mut frames, &mut registry, |registry| {
            registry.lanes().any(|lane| lane.key.project == "feedapp")
                && feed_unit(registry, "web").is_some_and(|web| {
                    devlanes_transport::serving(&web.state)
                        && !web.ports.is_empty()
                        && web.hosts.iter().any(|host| host.host.starts_with("web."))
                })
                && feed_unit(registry, "idle").is_some_and(|idle| idle.state == "idle")
        })
        .await;
        assert!(up, "lane and web followed: {registry:?}");
        let web_port = feed_unit(&registry, "web")
            .and_then(|web| web.ports.first())
            .map(|port| port.port)
            .expect("web port");
        assert!(registry.mirrored_ports().contains_key(&web_port));

        h.call(Method::Run, json!({"task": "hello"}), cx(&main))
            .await
            .expect("run hello");
        let ran = follow_feed(&mut frames, &mut registry, |registry| {
            feed_unit(registry, "hello").is_some_and(|task| {
                task.key.kind == devlanes_transport::UnitKind::Task && task.state != "running"
            })
        })
        .await;
        assert!(ran, "task followed: {registry:?}");
        let task = feed_unit(&registry, "hello").expect("task");
        assert!(task.ports.is_empty() && task.hosts.is_empty(), "{task:?}");

        h.call(Method::Stop, json!({"units": ["web"]}), cx(&main))
            .await
            .expect("stop web");
        let stopped = follow_feed(&mut frames, &mut registry, |registry| {
            feed_unit(registry, "web").is_some_and(|web| !devlanes_transport::serving(&web.state))
        })
        .await;
        assert!(stopped, "stop followed: {registry:?}");
        assert!(!registry.mirrored_ports().contains_key(&web_port));

        session.close();
        let _ = feed.await;
        let status = h
            .call(Method::Status, json!({"all": true}), Context::default())
            .await
            .expect("status");
        assert!(status.get("clients").is_none(), "{status}");
        h.close().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A client that reconnects before its old feed ended is listed once, as its
/// newest connection, and the old feed ending does not unlist it. Control
/// characters in what it sends are dropped.
async fn a_reconnected_client_is_listed_once() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let h = engine_with(&tmp.path.join("box"), "23500-23999", None, None).await;
        let feed = |session_id: u64, pid: u32| {
            let (session, frames) = Session::local(session_id);
            let request = Request {
                id: 1,
                method: Method::RemoteRegistry,
                params: json!({"client": {
                    "pid": pid, "since_ms": 0, "id": "0123abcd", "name": "lap\u{1b}top"
                }}),
                context: Context::default(),
            };
            let engine = h.engine.clone();
            let feeding = session.clone();
            let task = tokio::spawn(async move { engine.handle(request, feeding).await });
            (session, frames, task)
        };
        let listed = |pid: u32| {
            let h = &h;
            async move {
                eventually(SOON, || async {
                    let status = h
                        .call(Method::Status, json!({"all": true}), Context::default())
                        .await
                        .expect("status");
                    (status["clients"][0]["pid"] == pid).then_some(status)
                })
                .await
                .unwrap_or_else(|| panic!("pid {pid} was never listed"))
            }
        };

        let (old, _old_frames, old_task) = feed(9_004, 7);
        listed(7).await;
        let (new, _new_frames, new_task) = feed(9_005, 8);
        let status = listed(8).await;
        let clients = status["clients"].as_array().expect("clients");
        assert_eq!(clients.len(), 1, "{status}");
        assert_eq!(clients[0]["name"], "laptop", "{status}");

        old.close();
        let _ = old_task.await;
        let status = h
            .call(Method::Status, json!({"all": true}), Context::default())
            .await
            .expect("status");
        assert_eq!(status["clients"][0]["pid"], 8, "{status}");

        new.close();
        let _ = new_task.await;
        let status = h
            .call(Method::Status, json!({"all": true}), Context::default())
            .await
            .expect("status");
        assert!(status.get("clients").is_none(), "{status}");
        h.close().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A box port something on the client holds on `127.0.0.1` (here the box's
/// own service, on this shared machine) is not mirrored on `[::1]` either:
/// it is reported in use with no address bound, while its hostname still
/// reaches the box through a relay.
async fn a_port_held_on_one_loopback_is_not_mirrored_on_the_other() {
    if !ipv6_loopback().await {
        eprintln!("skipping the one-loopback test: no IPv6 loopback");
        return;
    }
    // Port ranges: 19500-19999, below the default pool and the e2e slots,
    // which no other test uses.
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let main = repo(&tmp.path, "familyrepo", BOX);
        let side = BoxSide::start(&tmp, "box", "19500-19749").await;
        side.h
            .call(Method::Start, json!({"units": ["web", "echo"]}), cx(&main))
            .await
            .expect("box start");
        let echo_port = box_port(&side.h, 0, "echo").await;
        let controls = Arc::new(Controls::default());
        controls.both_loopbacks.store(true, Ordering::SeqCst);
        let client =
            ClientSide::start_controlled(&tmp, "client", "19750-19999", &side, controls).await;
        client.connect("box").await;

        let busy = format!("port {echo_port} is not mirrored because ");
        let port = eventually(SOON, || async {
            let host = client.host().await;
            let port = host["ports"]
                .as_array()?
                .iter()
                .find(|port| port["port"] == echo_port)?
                .clone();
            (port["state"] == "in_use").then_some(port)
        })
        .await;
        let Some(port) = port else {
            panic!("echo's port is in use: {}", client.host().await);
        };
        assert_eq!(port["addresses"], json!([]), "{port}");
        let host = client.host().await;
        assert!(
            host["warnings"]
                .as_array()
                .is_some_and(|w| w.iter().any(|m| m
                    .as_str()
                    .is_some_and(|m| m.starts_with(&busy) && m.ends_with(" uses it here")))),
            "{host}"
        );
        assert!(!echo(echo_port).await, "[::1] stays unbound");
        let routed = eventually(SOON, || async {
            http_get(client.proxy_port, "web.boxapp.localhost")
                .await
                .filter(|response| response.contains("hello-from-box"))
        })
        .await;
        assert!(routed.is_some(), "the hostname goes through a relay");

        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A box daemon that stops ends the session: the tunnel's registry feed
/// breaks, and the client's link goes back to reconnecting.
async fn a_stopped_box_daemon_ends_the_session() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let side = BoxSide::start(&tmp, "box", "24000-24499").await;
        let client = ClientSide::start(&tmp, "client", "24500-24999", &side).await;
        let connected = client
            .h
            .call(
                Method::Connect,
                client.connect_params("box").await,
                Context::default(),
            )
            .await
            .expect("connect");
        assert_eq!(connected["state"], "connected", "{connected}");
        side.token.cancel();
        let _ = side.server.await;
        let down = eventually(SOON, || async {
            (client.host().await["state"] == "reconnecting").then_some(())
        })
        .await;
        assert!(down.is_some(), "{}", client.host().await);
        side.accept.abort();
        side.h.close().await;
        client.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A client reads a box unit's log through the tunnel's services and the box
/// daemon's `logs`: the page, then lines written while it follows. A hidden
/// unit's log is refused like an unknown one.
async fn a_box_serves_unit_logs() {
    use devlanes_transport::{LaneKey, LogError, LogEvent, LogRequest, UnitKey, UnitKind};
    use futures_util::StreamExt;
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let config = "project: logbox\nservices:\n  talk:\n    run: \"echo first; hold; echo second; sleep\"\n  quiet:\n    run: \"echo hush; sleep\"\n    hidden: true\n";
        let main = repo(&tmp.path, "logrepo", config);
        let side = BoxSide::start_unpaired(&tmp, "box", "17200-17249").await;
        side.h
            .call(Method::Start, json!({}), cx(&main))
            .await
            .expect("box start");
        let session = devlanes_transport::Session::connect(&side.transport, SessionOptions::new("laptop"))
            .await
            .expect("session");
        let unit = |name: &str| UnitKey {
            lane: LaneKey {
                project: "logbox".into(),
                lane: "0".into(),
            },
            kind: UnitKind::Service,
            name: name.into(),
        };
        let mut request = LogRequest::new(unit("talk"));
        request.follow = true;
        // The first line may land after the page was read; it then follows.
        let mut stream = session.open_logs(request).await.expect("open");
        let mut texts = Vec::new();
        while texts.len() < 2 {
            let lines = match stream.next().await {
                Some(Ok(LogEvent::Page { items, .. }) | Ok(LogEvent::Lines(items))) => items,
                other => panic!("expected lines, got {other:?}"),
            };
            texts.extend(lines.into_iter().map(|line| line.text));
            if texts == ["first"] {
                side.h.runner.release();
            }
        }
        assert_eq!(texts, ["first", "second"]);
        let mut hidden = session
            .open_logs(LogRequest::new(unit("quiet")))
            .await
            .expect("open");
        match hidden.next().await {
            Some(Err(error)) => assert_eq!(error.code(), Some(LogError::NOT_REGISTERED), "{error}"),
            other => panic!("a hidden unit's log was served: {other:?}"),
        }
        session.close();
        side.stop().await;
    })
    .await
    .expect("timeout");
}
