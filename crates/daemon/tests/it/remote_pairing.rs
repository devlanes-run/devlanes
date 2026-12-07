//! Pairing over the in-memory transport: a box that requires it serves a
//! client only after the client traded a one-time code for a remote token,
//! the client presents the token from then on, also after its daemon
//! restarts, and `daemon revoke` ends the client's session and refuses it
//! until it pairs again. A box that pairs with a pairing code admits only
//! the keys it pinned, over memory peer endpoints. A child of `remote`, whose box and
//! client harness it reuses.

use std::{net::Ipv6Addr, path::Path, sync::Arc};

use bytes::Bytes;
use devlanes_daemon::{Handler, Session};
use devlanes_ipc::Frame;
use devlanes_pki::CertificateAuthority;
use devlanes_proto::{
    Context, Control, Method, Request, RpcError,
    remote::{CLIENTS_EVENT, PAIRING_CODE_TTL_MS, PROMPT_EVENT, TOKEN_PREFIX, is_random_id},
};
use devlanes_state::Store;
use devlanes_transport::{
    Alpn, DialTarget, P2pCode, PairAnswer, PairRequest, PeerAddr, PeerEndpoint, PeerError,
    Session as BoxSession, SessionError, SessionOptions,
    memory::{MemoryPeer, MemoryPeers},
    request_pairing,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use super::{BOX, BoxSide, ClientSide, SOON, box_port, echo, http_get, ipv6_loopback};
use crate::{LIMIT, cx, eventually, repo, temp};

// Port ranges: 15400-15799 and 16000-16999, between the DNS server's 15353
// and `remote_sync.rs`'s 17000, and 11300-11699 and 17200-17449, which no
// other test in this binary uses. Each test has its own slice, given where it starts its box.

/// The `fix` of a client waiting for pairing with box `host`.
fn pair_fix(host: &str) -> String {
    format!(
        "devlanes daemon pair --short on {host}, then devlanes remote connect {host} --code <code>"
    )
}

/// `connect` with `params` from a CLI that cannot answer prompts: its
/// session is gone before the daemon asks anything.
pub(super) async fn connect_unattended(
    client: &ClientSide,
    params: Value,
) -> Result<Value, RpcError> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(9_400);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (session, frames) = Session::local(id);
    drop(frames);
    let request = Request {
        id,
        method: Method::Connect,
        params,
        context: Context::default(),
    };
    client.h.engine.handle(request, session).await
}

/// Milliseconds since the Unix epoch, the clock `expires_at_ms` is on.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// The id a client engine keeps in its home.
pub(super) async fn client_id(client: &ClientSide) -> String {
    tokio::fs::read_to_string(client.h.home.join("client-id"))
        .await
        .expect("the client stored its id")
        .trim()
        .to_owned()
}

/// The remote token the client under `home` keeps for box `host`.
async fn stored_token(home: &Path, host: &str) -> Option<String> {
    let store = Store::open(home.join("state.db")).await.expect("store");
    let token = store.remote_token(host.into()).await.expect("token");
    store.close().await.expect("close");
    token
}

/// The box's `daemon clients` entry of the client with id `id`.
async fn listed(side: &BoxSide, id: &str) -> Option<Value> {
    let clients = side
        .h
        .call(Method::RemoteClients, json!({}), Context::default())
        .await
        .expect("daemon clients");
    // The times are measured against the box's own clock, which it sends.
    assert!(clients["now_ms"].as_u64().is_some(), "{clients}");
    clients["items"]
        .as_array()?
        .iter()
        .find(|item| item["id"] == id)
        .cloned()
}

#[tokio::test(flavor = "multi_thread")]
/// A client with no token and nobody to type a code waits in `needs_pairing`,
/// and the box tells it nothing. With a code it pairs: it keeps a `dl_rt_`
/// token, the box only the token's SHA-256, and `daemon clients` lists it
/// paired and connected. The code is then used up. A restarted client daemon
/// connects again with the token alone.
async fn a_code_pairs_a_client_whose_token_serves_later_connections() {
    if !ipv6_loopback().await {
        eprintln!("skipping a_code_pairs_a_client_whose_token_serves_later_connections: no IPv6");
        return;
    }
    tokio::time::timeout(LIMIT * 2, async {
        let tmp = temp();
        let main = repo(&tmp.path, "boxrepo", BOX);
        let side = BoxSide::start(&tmp, "box", "16000-16124").await;
        side.h
            .call(Method::Start, json!({"units": ["echo"]}), cx(&main))
            .await
            .expect("box start");
        let echo_port = box_port(&side.h, 0, "echo").await;
        let client = ClientSide::start(&tmp, "client", "16125-16249", &side).await;

        let refused = connect_unattended(&client, json!({"host": "box", "background": true}))
            .await
            .expect_err("connected without pairing");
        assert_eq!(refused.code, "remote_needs_pairing", "{refused:?}");
        assert_eq!(refused.data["fix"], pair_fix("box"), "{refused:?}");
        let host = client.host().await;
        assert_eq!(host["state"], "needs_pairing", "{host}");
        assert!(
            host["error"]
                .as_str()
                .is_some_and(|error| error.contains("devlanes daemon pair")),
            "{host}"
        );
        assert_eq!(host["lanes"], 0, "the box sent no registry: {host}");
        let id = client_id(&client).await;
        assert_eq!(
            listed(&side, &id).await,
            None,
            "nothing about it on the box"
        );

        let code = side.code().await;
        let connected = client
            .h
            .call(
                Method::Connect,
                json!({"host": "box", "background": true, "code": code}),
                Context::default(),
            )
            .await
            .expect("connect with a code");
        assert_eq!(connected["state"], "connected", "{connected}");
        let mirrored = eventually(SOON, || async { echo(echo_port).await.then_some(()) }).await;
        assert!(mirrored.is_some(), "echo mirrored after pairing");

        let token = stored_token(&client.h.home, "box")
            .await
            .expect("the client kept a token");
        assert!(is_random_id(&token, TOKEN_PREFIX), "{token}");
        let entry = listed(&side, &id).await.expect("the box lists the client");
        assert_eq!(entry["paired"], true, "{entry}");
        assert_eq!(
            entry["connections"].as_array().map(Vec::len),
            Some(1),
            "{entry}"
        );
        assert_eq!(
            entry["connections"][0]["version"],
            devlanes_version::VERSION,
            "{entry}"
        );
        let box_store = Store::open(side.h.home.join("state.db"))
            .await
            .expect("box store");
        let pairings = box_store
            .remote_pairings_of(id.clone())
            .await
            .expect("pairings");
        box_store.close().await.expect("close");
        let [pairing] = pairings.as_slice() else {
            panic!("one pairing: {pairings:?}");
        };
        assert_ne!(pairing.token_sha256, token, "only a hash is kept");
        assert_eq!(pairing.token_sha256.len(), 64, "{}", pairing.token_sha256);

        // The code is used up: a session that offers it again is refused.
        let mut options = devlanes_transport::SessionOptions::new("probe");
        options.client_id = format!("dl_cid_{}", "1".repeat(64));
        options.pairing = Some(super::OneCode::new(code));
        let reused = devlanes_transport::Session::connect(&side.transport, options).await;
        assert!(
            reused.as_ref().is_err_and(|error| error.is_needs_pairing()),
            "{reused:?}"
        );

        client.stop().await;
        let client = ClientSide::start(&tmp, "client", "16125-16249", &side).await;
        let restored = eventually(SOON, || async {
            (client.host().await["state"] == "connected" && echo(echo_port).await).then_some(())
        })
        .await;
        assert!(
            restored.is_some(),
            "the token served the restarted daemon: {}",
            client.host().await
        );
        assert_eq!(
            stored_token(&client.h.home, "box").await.as_deref(),
            Some(token.as_str()),
            "the token did not change"
        );

        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// `daemon revoke` deletes the pairing and ends the client's session at once.
/// The box refuses the client's token as revoked, and the client waits in
/// `needs_pairing` with `revoked`, its listener, route and the box's HTTPS
/// port gone. A wrong code then keeps it that way. A new code pairs it
/// again and mirrors the box again, its HTTPS port included.
async fn revoking_a_client_ends_its_session_until_it_pairs_again() {
    if !ipv6_loopback().await {
        eprintln!("skipping revoking_a_client_ends_its_session_until_it_pairs_again: no IPv6");
        return;
    }
    tokio::time::timeout(LIMIT * 2, async {
        let tmp = temp();
        let path = tmp.path.join("ca");
        let ca = Arc::new(
            tokio::task::spawn_blocking(move || CertificateAuthority::load_or_create(&path))
                .await
                .expect("ca task")
                .expect("ca"),
        );
        let main = repo(&tmp.path, "boxrepo", BOX);
        // Past the block the box's single lane takes.
        let side = BoxSide::start_on_https(&tmp, "box", "16250-16374", 16370).await;
        side.h
            .call(Method::Start, json!({"units": ["web", "echo"]}), cx(&main))
            .await
            .expect("box start");
        let echo_port = box_port(&side.h, 0, "echo").await;
        // The client's own HTTPS port differs, so it opens the box's.
        let client = ClientSide::start_with(
            &tmp,
            "client",
            "16375-16499",
            &[("box", &side)],
            Some((1, ca)),
        )
        .await;
        client.connect("box").await;
        let box_port_open = || async { client.host().await["proxy"]["open"] == true };
        let served = eventually(SOON, || async {
            let web = http_get(client.proxy_port, "web.boxapp.localhost").await?;
            (web.contains("hello-from-box") && echo(echo_port).await && box_port_open().await)
                .then_some(())
        })
        .await;
        assert!(
            served.is_some(),
            "the box is mirrored: {}",
            client.host().await
        );

        let id = client_id(&client).await;
        let mut bus = side.h.engine.subscribe();
        let revoked = side
            .h
            .call(
                Method::RemoteRevoke,
                json!({"client": id}),
                Context::default(),
            )
            .await
            .expect("revoke");
        assert_eq!(revoked["revoked"][0]["id"], id.as_str(), "{revoked}");
        assert_eq!(revoked["ended"], 1, "{revoked}");
        // A TUI showing the clients hears of it: the revoke announces it before
        // answering, so the event is queued when the call returns.
        let announced =
            std::iter::from_fn(|| bus.try_recv().ok()).any(|event| event.event == CLIENTS_EVENT);
        assert!(announced, "no {CLIENTS_EVENT} when the revoke returned");

        let host = eventually(SOON, || async {
            let host = client.host().await;
            (host["state"] == "needs_pairing").then_some(host)
        })
        .await;
        let Some(host) = host else {
            panic!("the client needs pairing: {}", client.host().await);
        };
        assert_eq!(host["fix"], pair_fix("box"), "{host}");
        assert_eq!(host["revoked"], true, "{host}");
        assert_eq!(host["lanes"], 0, "{host}");
        assert!(
            host["error"]
                .as_str()
                .is_some_and(|error| error.contains("revoked")),
            "{host}"
        );
        let dropped = eventually(SOON, || async {
            let closed = TcpStream::connect((Ipv6Addr::LOCALHOST, echo_port))
                .await
                .is_err();
            let unrouted = client.route_state("web.boxapp.localhost").await.is_none();
            (closed && unrouted && !box_port_open().await).then_some(())
        })
        .await;
        assert!(
            dropped.is_some(),
            "the listener, the route and the HTTPS port go with the revoke: {}",
            client.host().await
        );

        // A wrong code is refused for a revoked client: it stays revoked,
        // and the box's HTTPS port stays closed.
        let wrong = connect_unattended(
            &client,
            json!({"host": "box", "background": true, "code": "0000-0000"}),
        )
        .await
        .expect_err("paired with a wrong code");
        assert_eq!(wrong.code, "remote_needs_pairing", "{wrong:?}");
        let host = client.host().await;
        assert_eq!(host["state"], "needs_pairing", "{host}");
        assert_eq!(host["revoked"], true, "{host}");
        assert_eq!(host["proxy"]["open"], false, "{host}");
        let gone = eventually(SOON, || async {
            listed(&side, &id).await.is_none().then_some(())
        })
        .await;
        assert!(gone.is_some(), "{:?}", listed(&side, &id).await);
        let again = side
            .h
            .call(
                Method::RemoteRevoke,
                json!({"client": id}),
                Context::default(),
            )
            .await
            .expect_err("revoked twice");
        assert_eq!(again.code, "client_not_found", "{again:?}");

        // A new code pairs the same link again.
        client.connect("box").await;
        let back = eventually(SOON, || async {
            let routed = client.route_state("web.boxapp.localhost").await.is_some();
            (echo(echo_port).await && routed && box_port_open().await).then_some(())
        })
        .await;
        assert!(
            back.is_some(),
            "the port, the route and the HTTPS port come back: {}",
            client.host().await
        );
        let entry = listed(&side, &id).await.expect("paired again");
        assert_eq!(entry["paired"], true, "{entry}");

        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A client that lost its token, whose session then ends, sends no token
/// and waits in `needs_pairing` without `revoked`, keeping its listener and
/// its route, which serves the pairing page.
async fn a_client_without_its_token_keeps_its_mirror_while_it_waits() {
    use diesel::{Connection, RunQueryDsl};
    if !ipv6_loopback().await {
        eprintln!("skipping a_client_without_its_token_keeps_its_mirror_while_it_waits: no IPv6");
        return;
    }
    // Port ranges: 17200-17449, which no other test in this binary uses.
    tokio::time::timeout(LIMIT * 2, async {
        let tmp = temp();
        let main = repo(&tmp.path, "boxrepo", BOX);
        let side = BoxSide::start(&tmp, "box", "17200-17324").await;
        side.h
            .call(Method::Start, json!({"units": ["web", "echo"]}), cx(&main))
            .await
            .expect("box start");
        let echo_port = box_port(&side.h, 0, "echo").await;
        let client = ClientSide::start(&tmp, "client", "17325-17449", &side).await;
        client.connect("box").await;
        let served = eventually(SOON, || async {
            let web = http_get(client.proxy_port, "web.boxapp.localhost").await?;
            (web.contains("hello-from-box") && echo(echo_port).await).then_some(())
        })
        .await;
        assert!(served.is_some(), "the box is mirrored");

        let db = client.h.home.join("state.db");
        let mut c = diesel::SqliteConnection::establish(db.to_str().expect("path")).expect("db");
        diesel::sql_query("DELETE FROM remote_tokens")
            .execute(&mut c)
            .expect("forget the token");
        drop(c);
        // Ends the session; the next attempt goes without a token.
        let id = client_id(&client).await;
        side.h
            .call(
                Method::RemoteRevoke,
                json!({"client": id}),
                Context::default(),
            )
            .await
            .expect("revoke");

        let host = eventually(SOON, || async {
            let host = client.host().await;
            (host["state"] == "needs_pairing").then_some(host)
        })
        .await;
        let Some(host) = host else {
            panic!("the client needs pairing: {}", client.host().await);
        };
        assert_eq!(host.get("revoked"), None, "{host}");
        assert_eq!(host["lanes"], 1, "{host}");
        assert!(
            TcpStream::connect((Ipv6Addr::LOCALHOST, echo_port))
                .await
                .is_ok(),
            "the listener stays while the box waits for pairing"
        );
        let route = eventually(SOON, || async {
            let state = client.route_state("web.boxapp.localhost").await;
            (state.as_deref() == Some("pairing_needed")).then_some(())
        })
        .await;
        assert!(route.is_some(), "the route waits for pairing");
        let page = http_get(client.proxy_port, "web.boxapp.localhost")
            .await
            .unwrap_or_default();
        assert!(page.contains("box-pairing-needed"), "{page}");
        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A box with `remote.require_pairing: false` serves a client that brings
/// no code, which `daemon clients` lists as connected but not paired and
/// `daemon revoke` cannot revoke.
async fn a_box_without_pairing_serves_every_client() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let side = BoxSide::start_unpaired(&tmp, "box", "16500-16562").await;
        let client = ClientSide::start(&tmp, "client", "16563-16624", &side).await;
        let connected = connect_unattended(&client, json!({"host": "box", "background": true}))
            .await
            .expect("connect without a code");
        assert_eq!(connected["state"], "connected", "{connected}");
        let id = client_id(&client).await;
        let entry = eventually(SOON, || async { listed(&side, &id).await }).await;
        let Some(entry) = entry else {
            panic!("the box lists the client");
        };
        assert_eq!(entry["paired"], false, "{entry}");
        assert_eq!(stored_token(&client.h.home, "box").await, None);
        let refused = side
            .h
            .call(
                Method::RemoteRevoke,
                json!({"client": id}),
                Context::default(),
            )
            .await
            .expect_err("revoked an unpaired client");
        assert_eq!(refused.code, "client_not_found", "{refused:?}");
        assert_eq!(refused.data["unpaired"], true, "{refused:?}");
        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// Without `--code`, the attached `remote connect` is asked for the code
/// with a `code` prompt, and its answer pairs the client.
async fn the_attached_cli_is_asked_for_the_code() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let side = BoxSide::start(&tmp, "box", "16625-16687").await;
        let client = ClientSide::start(&tmp, "client", "16688-16749", &side).await;
        let code = side.code().await;
        let (session, mut frames) = Session::local(9_450);
        let engine = client.h.engine.clone();
        let attached = session.clone();
        let mut connecting = tokio::spawn(async move {
            let request = Request {
                id: 1,
                method: Method::Connect,
                params: json!({"host": "box", "background": true}),
                context: Context::default(),
            };
            engine.handle(request, attached).await
        });
        let engine = client.h.engine.clone();
        let mut kinds = Vec::new();
        let connected = loop {
            tokio::select! {
                result = &mut connecting => break result.expect("connect task"),
                frame = frames.recv() => match frame {
                    None => break (&mut connecting).await.expect("connect task"),
                    Some(Frame::Control(Control::Event(event))) if event.event == PROMPT_EVENT => {
                        kinds.push(event.data["kind"].as_str().unwrap_or_default().to_owned());
                        let stream = event.data["stream_id"].as_u64().expect("stream id");
                        engine
                            .input(stream, Bytes::from(code.clone()), session.clone())
                            .await
                            .expect("answer");
                    }
                    Some(_) => {}
                },
            }
        };
        let connected = connected.expect("the typed code pairs");
        assert_eq!(connected["state"], "connected", "{connected}");
        assert_eq!(kinds, ["code"]);
        assert!(stored_token(&client.h.home, "box").await.is_some());
        session.close();
        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A wrong code voids the box's outstanding codes, so the right one fails
/// after it. After five failures `daemon pair` hands out no code and says
/// how long, every code is refused, and the client keeps the time the box
/// takes codes again, not a wait that goes stale.
async fn wrong_codes_void_codes_and_lock_out_pairing() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let side = BoxSide::start(&tmp, "box", "16750-16812").await;
        let client = ClientSide::start(&tmp, "client", "16813-16874", &side).await;
        let attempt = |code: String| {
            let client = &client;
            async move {
                connect_unattended(
                    client,
                    json!({"host": "box", "background": true, "code": code}),
                )
                .await
                .expect_err("paired with a refused code")
            }
        };
        let good = side.code().await;
        let wrong = attempt("0000-0000".into()).await;
        assert_eq!(wrong.code, "remote_needs_pairing", "{wrong:?}");
        let message = wrong.data["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("wrong, expired or already used"),
            "{wrong:?}"
        );
        let voided = attempt(good).await;
        assert!(
            voided.data["message"]
                .as_str()
                .is_some_and(|message| message.contains("already used")),
            "{voided:?}"
        );
        for _ in 0..3 {
            attempt("0000-0000".into()).await;
        }
        let paused = side
            .h
            .call(Method::RemotePair, json!({}), Context::default())
            .await
            .expect_err("a code while paused");
        assert_eq!(paused.code, "pairing_paused", "{paused:?}");
        let wait = paused.data["retry_after_ms"].as_u64().unwrap_or_default();
        assert!(wait > 0 && wait <= 10 * 60_000, "{paused:?}");
        let locked = attempt("0000-0000".into()).await;
        assert!(
            locked.data["message"]
                .as_str()
                .is_some_and(|message| message.contains("after 5 wrong codes")),
            "{locked:?}"
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or_default();
        let retry_at = locked.data["retry_at_ms"].as_u64().unwrap_or_default();
        assert!(retry_at > now, "{locked:?}");
        let host = client.host().await;
        assert_eq!(host["state"], "needs_pairing", "{host}");
        assert_eq!(host["pairing_retry_at_ms"], retry_at, "{host}");
        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A tunnel that requires pairing gets no feed for a client without a
/// pairing, which closes the gap between its token check and a revoke.
async fn the_feed_refuses_a_client_without_a_pairing() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let side = BoxSide::start(&tmp, "box", "16875-16937").await;
        let id = format!("dl_cid_{}", "2".repeat(64));
        let refused = side
            .h
            .call(
                Method::RemoteRegistry,
                json!({"client": {"pid": 1, "since_ms": 0, "id": id}, "paired": true}),
                Context::default(),
            )
            .await
            .expect_err("a feed for an unpaired client");
        assert_eq!(refused.code, "client_not_paired", "{refused:?}");
        assert_eq!(listed(&side, &id).await, None, "the client is not listed");
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// Revoking one client ends its session only: another client of the same
/// box stays connected and listed.
async fn revoking_one_client_leaves_another_connected() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let side = BoxSide::start(&tmp, "box", "16938-16958").await;
        let first = ClientSide::start(&tmp, "first", "16959-16979", &side).await;
        let second = ClientSide::start(&tmp, "second", "16980-16999", &side).await;
        first.connect("box").await;
        second.connect("box").await;
        let (first_id, second_id) = (client_id(&first).await, client_id(&second).await);
        let both = eventually(SOON, || async {
            let a = listed(&side, &first_id).await?;
            let b = listed(&side, &second_id).await?;
            (a["connections"].as_array()?.len() == 1 && b["connections"].as_array()?.len() == 1)
                .then_some(())
        })
        .await;
        assert!(both.is_some(), "both clients are connected");

        let revoked = side
            .h
            .call(
                Method::RemoteRevoke,
                json!({"client": first_id}),
                Context::default(),
            )
            .await
            .expect("revoke");
        assert_eq!(revoked["ended"], 1, "{revoked}");
        let waiting = eventually(SOON, || async {
            (first.host().await["state"] == "needs_pairing").then_some(())
        })
        .await;
        assert!(waiting.is_some(), "{}", first.host().await);
        // The revoke ends a session only by ending its feed, before it
        // answers, and counts each in `ended`: the one it ended is the first's.
        assert_eq!(second.host().await["state"], "connected");
        let entry = listed(&side, &second_id).await.expect("still paired");
        assert_eq!(entry["paired"], true, "{entry}");
        assert_eq!(
            entry["connections"].as_array().map(Vec::len),
            Some(1),
            "{entry}"
        );
        first.stop().await;
        second.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// `daemon reset-state` on the box deletes every pairing: a connected client
/// loses its session and waits in `needs_pairing` as revoked, and a code handed out
/// before the reset no longer works. A client paired peer to peer loses its
/// session and its key, and the box stops listening.
async fn a_state_reset_on_the_box_ends_every_pairing() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let peers = MemoryPeers::new();
        let endpoint = peers.endpoint();
        let side = BoxSide::start_peer(&tmp, "box", "15400-15499", endpoint.clone()).await;
        let client = ClientSide::start(&tmp, "client", "15500-15599", &side).await;
        client.connect("box").await;
        let laptop = peers.endpoint();
        let laptop_id = format!("dl_cid_{}", "c".repeat(64));
        let p2p_code = new_p2p_code(&side).await;
        let answer = pair_p2p(&laptop, &p2p_code, &laptop_id).await;
        assert!(matches!(answer, PairAnswer::Paired { .. }), "{answer:?}");
        let served = peer_session(&laptop, &p2p_code.addr, &laptop_id)
            .await
            .expect("a session for the paired key");
        let before = side.code().await;
        let yes = Context {
            yes: true,
            ..Context::default()
        };
        side.h
            .call(Method::DaemonResetState, json!({}), yes)
            .await
            .expect("reset");
        assert!(
            !endpoint.is_listening(),
            "the reset left no client and no pairing code"
        );
        tokio::time::timeout(SOON, served.closed())
            .await
            .expect("the session paired peer to peer ended");
        // Listening again for a new pairing code, the box no longer knows the key.
        let fresh = new_p2p_code(&side).await;
        let Err(forgotten) = laptop.connect(&fresh.addr, Alpn::Tunnel).await else {
            panic!("a key from before the reset opened a session");
        };
        assert!(refused_key(&forgotten), "{forgotten:?}");
        let waiting = eventually(SOON, || async {
            (client.host().await["state"] == "needs_pairing").then_some(())
        })
        .await;
        assert!(waiting.is_some(), "{}", client.host().await);
        assert_eq!(
            client.host().await["revoked"],
            true,
            "a reset revokes every client"
        );
        let refused = connect_unattended(
            &client,
            json!({"host": "box", "background": true, "code": before}),
        )
        .await
        .expect_err("a code from before the reset");
        assert!(
            refused.data["message"]
                .as_str()
                .is_some_and(|message| message.contains("already used")),
            "{refused:?}"
        );
        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A machine that reaches one box under two names pairs once per name, and
/// the second pairing leaves the first working: the box lists one client
/// with two pairings, refuses a token it does not know without calling the
/// client revoked, and a restarted client connects under both names with
/// their tokens.
async fn two_names_for_one_box_keep_both_pairings() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let side = BoxSide::start(&tmp, "box", "15600-15699").await;
        let boxes = [("box", &side), ("alias", &side)];
        let client = ClientSide::start_with(&tmp, "client", "15700-15799", &boxes, None).await;
        client.connect("box").await;
        client.connect("alias").await;
        let id = client_id(&client).await;
        let entry = listed(&side, &id).await.expect("paired");
        assert_eq!(entry["pairings"], 2, "{entry}");
        assert_ne!(
            stored_token(&client.h.home, "box").await,
            stored_token(&client.h.home, "alias").await,
            "one token per name"
        );
        // A token the box does not know, from a client that still has its
        // pairings, is refused without calling the client revoked.
        let verdict = side
            .h
            .call(
                Method::RemotePairingVerify,
                json!({"id": id, "name": "client", "token": format!("{TOKEN_PREFIX}{}", "0".repeat(64))}),
                Context::default(),
            )
            .await
            .expect("verify");
        assert_eq!(
            (&verdict["paired"], &verdict["reason"], &verdict["revoked"]),
            (&json!(false), &json!("invalid"), &json!(false)),
            "{verdict}"
        );
        client.stop().await;

        let client = ClientSide::start_with(&tmp, "client", "15700-15799", &boxes, None).await;
        let restored = eventually(SOON, || async {
            (client.host_named("box").await["state"] == "connected"
                && client.host_named("alias").await["state"] == "connected")
                .then_some(())
        })
        .await;
        assert!(
            restored.is_some(),
            "both names connect with their tokens: {} {}",
            client.host_named("box").await,
            client.host_named("alias").await
        );
        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A box with `remote.allow_connections: false` turns the client away before
/// pairing: `connect` fails with the box's reason, and the link stays failed
/// with it instead of retrying.
async fn a_box_that_takes_no_connections_fails_the_link_with_its_reason() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let reason =
            "the box does not accept connections. Set remote.allow_connections to true there";
        let side = BoxSide::start_refusing(&tmp, "box", "18200-18224", reason).await;
        let client = ClientSide::start(&tmp, "client", "18225-18249", &side).await;
        let refused = connect_unattended(&client, json!({"host": "box", "background": true}))
            .await
            .expect_err("connected to a box that takes no connections");
        assert_eq!(refused.code, "remote_failed", "{refused:?}");
        assert_eq!(refused.data["message"], reason, "{refused:?}");
        let host = client.host().await;
        assert_eq!(host["state"], "failed", "{host}");
        assert_eq!(host["error"], reason, "{host}");
        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// `daemon pair` gives no short code or pairing code while
/// `remote.allow_connections` is false, or while the remote settings it is read with are invalid, and
/// gives one again once connections are allowed.
async fn pairing_needs_connections_to_be_allowed() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let endpoint = MemoryPeers::new().endpoint();
        let side = BoxSide::start_peer(&tmp, "box", "18200-18224", endpoint.clone()).await;
        let config = side.h.home.join("config.yaml");
        let pair = |params: Value| {
            let side = &side;
            async move {
                side.h
                    .call(Method::RemotePair, params, Context::default())
                    .await
            }
        };
        for (source, invalid) in [
            ("remote:\n  allow_connections: false\n", false),
            ("remote:\n  allow_connections: nope\n", true),
        ] {
            tokio::fs::write(&config, source).await.expect("config");
            for params in [json!({}), json!({"p2p_code": true})] {
                let refused = pair(params).await.expect_err("a code with connections off");
                assert_eq!(refused.code, "connections_off", "{refused:?}");
                assert_eq!(refused.data["invalid"], invalid, "{refused:?}");
            }
            assert!(
                !endpoint.is_listening(),
                "a refused pairing code opens nothing"
            );
        }
        tokio::fs::write(&config, "remote:\n  allow_connections: true\n")
            .await
            .expect("config");
        let before = now_ms();
        let paired = pair(json!({})).await.expect("a code");
        assert!(paired["code"].as_str().is_some(), "{paired}");
        // Today's clients ask for no pairing code and get the answer they
        // always did.
        assert_eq!(paired.get("p2p_code"), None, "{paired}");
        assert!(!endpoint.is_listening(), "a code alone opens nothing");
        // The TUI counts down from `valid_ms`, the CLI from `expires_at_ms`.
        assert_eq!(paired["valid_ms"], PAIRING_CODE_TTL_MS, "{paired}");
        let expires = paired["expires_at_ms"].as_u64().unwrap_or_default();
        assert!(
            (before + PAIRING_CODE_TTL_MS..=now_ms() + PAIRING_CODE_TTL_MS).contains(&expires),
            "{paired}"
        );
        side.stop().await;
    })
    .await
    .expect("timeout");
}

/// A pairing code from `daemon pair` on `side`.
pub(super) async fn new_p2p_code(side: &BoxSide) -> P2pCode {
    let answer = side
        .h
        .call(
            Method::RemotePair,
            json!({"p2p_code": true}),
            Context::default(),
        )
        .await
        .expect("daemon pair with a pairing code");
    assert_eq!(
        answer.get("code"),
        None,
        "no short code comes with it: {answer}"
    );
    assert_eq!(answer["valid_ms"], PAIRING_CODE_TTL_MS, "{answer}");
    P2pCode::parse(answer["p2p_code"].as_str().unwrap_or_default()).expect("a pairing code")
}

/// The box's answer to `peer` pairing with `p2p_code` as client `client_id`.
async fn pair_p2p(peer: &MemoryPeer, p2p_code: &P2pCode, client_id: &str) -> PairAnswer {
    let connection = peer
        .connect(&p2p_code.addr, Alpn::Pair)
        .await
        .expect("the box admits a pairing dial");
    let request = PairRequest::new(
        &p2p_code.secret,
        client_id.to_owned(),
        "laptop".into(),
        "devlanes test-client".into(),
    );
    request_pairing(connection, request)
        .await
        .expect("an answer")
}

/// A session of `peer` with the box at `addr`, introducing itself as
/// `client_id`.
async fn peer_session(
    peer: &MemoryPeer,
    addr: &PeerAddr,
    client_id: &str,
) -> Result<BoxSession, SessionError> {
    let connection = peer.connect(addr, Alpn::Tunnel).await?;
    let mut options = SessionOptions::new("devlanes test-client");
    options.client_id = client_id.to_owned();
    options.client_name = "laptop".into();
    BoxSession::establish(connection, options).await
}

/// Whether `error` is the box refusing this machine's key for good.
fn refused_key(error: &devlanes_transport::TransportError) -> bool {
    error.is_permanent() && matches!(error.downcast_ref(), Some(PeerError::Refused))
}

#[tokio::test(flavor = "multi_thread")]
/// Pairing with a pairing code. A box listens only once a pairing code is
/// valid. A key it never pinned is refused in the handshake and nothing
/// about it reaches the box's services, and its wrong secrets pause
/// nothing. A key that paired reaches the box's services under its own
/// client id only. While connections are off a pairing is refused without
/// using the pairing code up, and a paired key's session is turned away
/// with the reason. A restarted box listens for its pinned clients at once.
/// `daemon revoke` ends a client's session and refuses its next dial. Once
/// no client and no pairing code is left, the box stops listening.
async fn a_p2p_code_pins_the_only_key_that_reaches_the_box_until_revoked() {
    tokio::time::timeout(LIMIT * 2, async {
        let tmp = temp();
        let main = repo(&tmp.path, "boxrepo", BOX);
        let peers = MemoryPeers::new();
        let endpoint = peers.endpoint();
        let side = BoxSide::start_peer(&tmp, "box", "11300-11499", endpoint.clone()).await;
        side.h
            .call(Method::Start, json!({"units": ["echo"]}), cx(&main))
            .await
            .expect("box start");
        let echo_port = box_port(&side.h, 0, "echo").await;
        let (laptop, desk, stranger) = (peers.endpoint(), peers.endpoint(), peers.endpoint());
        let laptop_id = format!("dl_cid_{}", "a".repeat(64));
        let desk_id = format!("dl_cid_{}", "b".repeat(64));

        assert!(!endpoint.is_listening(), "no pairing code and no client");
        let p2p_code = new_p2p_code(&side).await;
        assert!(endpoint.is_listening());
        assert_eq!(p2p_code.addr.id, endpoint.id().await.expect("id"));

        let Err(unpaired) = stranger.connect(&p2p_code.addr, Alpn::Tunnel).await else {
            panic!("a key the box never paired opened a session");
        };
        assert!(refused_key(&unpaired), "{unpaired:?}");
        let clients = side
            .h
            .call(Method::RemoteClients, json!({}), Context::default())
            .await
            .expect("daemon clients");
        assert_eq!(clients["items"], json!([]), "nothing reached the services");
        // Wrong secrets from a stranger, more than would pause short codes,
        // pause nothing.
        let mut guess = p2p_code.clone();
        guess.secret.0[0] ^= 1;
        for _ in 0..6 {
            let answer = pair_p2p(&stranger, &guess, &laptop_id).await;
            assert!(
                matches!(&answer, PairAnswer::Refused { message, retry_after_ms: None } if message.contains("wrong, expired or already used")),
                "{answer:?}"
            );
        }

        let answer = pair_p2p(&laptop, &p2p_code, &laptop_id).await;
        assert!(
            matches!(&answer, PairAnswer::Paired { server, .. } if server == "devlanes test-box"),
            "{answer:?}"
        );
        let entry = listed(&side, &laptop_id).await.expect("listed as paired");
        assert_eq!(entry["transport"], "p2p", "{entry}");
        assert_eq!(entry["key"], laptop.id().await.expect("id").short(), "{entry}");

        let posing = peer_session(&laptop, &p2p_code.addr, &desk_id).await;
        assert!(
            posing.as_ref().is_err_and(SessionError::is_needs_pairing),
            "the laptop's key served as another client: {:?}",
            posing.map(|session| session.server().to_owned())
        );
        let served = peer_session(&laptop, &p2p_code.addr, &laptop_id)
            .await
            .expect("a session for the paired key");
        assert_eq!(served.server(), "devlanes test-box");
        let mut stream = served
            .open(DialTarget::Port { port: echo_port })
            .await
            .expect("a stream to the box's echo");
        stream.write_all(b"ping\n").await.expect("write");
        let mut echoed = [0u8; 5];
        stream.read_exact(&mut echoed).await.expect("read");
        assert_eq!(&echoed, b"ping\n");

        let desk_p2p_code = new_p2p_code(&side).await;
        let config = side.h.home.join("config.yaml");
        tokio::fs::write(&config, "remote:\n  allow_connections: false\n")
            .await
            .expect("config");
        let answer = pair_p2p(&desk, &desk_p2p_code, &desk_id).await;
        assert!(
            matches!(&answer, PairAnswer::Refused { message, .. } if message.contains("remote.allow_connections")),
            "{answer:?}"
        );
        tokio::fs::remove_file(&config).await.expect("config");
        let answer = pair_p2p(&desk, &desk_p2p_code, &desk_id).await;
        assert!(
            matches!(answer, PairAnswer::Paired { .. }),
            "the refusal left the pairing code usable: {answer:?}"
        );
        tokio::fs::write(&config, "remote:\n  allow_connections: false\n")
            .await
            .expect("config");
        let off = peer_session(&desk, &p2p_code.addr, &desk_id).await;
        assert!(
            matches!(&off, Err(SessionError::Refused(reason)) if reason.contains("remote.allow_connections")),
            "{:?}",
            off.map(|session| session.server().to_owned())
        );
        tokio::fs::remove_file(&config).await.expect("config");

        let revoked = side
            .h
            .call(
                Method::RemoteRevoke,
                json!({"client": laptop_id}),
                Context::default(),
            )
            .await
            .expect("revoke");
        assert_eq!(revoked["ended"], 1, "{revoked}");
        tokio::time::timeout(SOON, served.closed())
            .await
            .expect("the revoked session ended");
        let Err(again) = laptop.connect(&p2p_code.addr, Alpn::Tunnel).await else {
            panic!("the revoked key opened a session");
        };
        assert!(refused_key(&again), "{again:?}");
        assert!(endpoint.is_listening(), "the desk is still paired");

        side.stop().await;
        let endpoint = peers.endpoint();
        let side = BoxSide::start_peer(&tmp, "box", "11300-11499", endpoint.clone()).await;
        let listening = eventually(SOON, || async { endpoint.is_listening().then_some(()) }).await;
        assert!(listening.is_some(), "the restarted box listens for the desk");
        let addr = PeerAddr {
            id: endpoint.id().await.expect("id"),
            relay: None,
            direct: Vec::new(),
        };
        let desk_session = peer_session(&desk, &addr, &desk_id)
            .await
            .expect("the desk's session after the restart");

        side.h
            .call(
                Method::RemoteRevoke,
                json!({"client": desk_id}),
                Context::default(),
            )
            .await
            .expect("revoke");
        assert!(!endpoint.is_listening(), "no client and no pairing code is left");
        tokio::time::timeout(SOON, desk_session.closed())
            .await
            .expect("the revoked session ended");
        let Err(gone) = desk.connect(&addr, Alpn::Tunnel).await else {
            panic!("a box that stopped listening took a session");
        };
        assert!(!gone.is_permanent(), "{gone:?}");
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A client that pairs peer to peer from a second key keeps the first one
/// served, and `daemon clients` counts both. Past 8 keys, as with token
/// pairings, the box drops the oldest: its session ends, its next dial is
/// refused, and the newest key is served.
async fn a_client_keeps_its_newest_keys_up_to_the_limit() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let peers = MemoryPeers::new();
        let endpoint = peers.endpoint();
        let side = BoxSide::start_peer(&tmp, "box", "11500-11599", endpoint.clone()).await;
        let id = format!("dl_cid_{}", "d".repeat(64));
        let keys: Vec<Arc<MemoryPeer>> = (0..9).map(|_| peers.endpoint()).collect();
        let mut addr = None;
        let mut first = None;
        for (index, key) in keys.iter().enumerate() {
            let p2p_code = new_p2p_code(&side).await;
            let answer = pair_p2p(key, &p2p_code, &id).await;
            assert!(matches!(answer, PairAnswer::Paired { .. }), "{answer:?}");
            if index == 0 {
                first = Some(
                    peer_session(key, &p2p_code.addr, &id)
                        .await
                        .expect("the first key's session"),
                );
            }
            if index == 1 {
                let entry = listed(&side, &id).await.expect("listed");
                assert_eq!(entry["pairings"], 2, "{entry}");
                // Pins change before `Paired` is sent, so this reads the
                // admission as the second pairing left it.
                let still = keys[0].connect(&p2p_code.addr, Alpn::Tunnel).await;
                assert!(
                    still.is_ok(),
                    "a second key unpinned the first: {:?}",
                    still.err()
                );
            }
            addr = Some(p2p_code.addr);
        }
        let (Some(addr), Some(first)) = (addr, first) else {
            panic!("no pairing ran");
        };
        tokio::time::timeout(SOON, first.closed())
            .await
            .expect("the dropped key's session ended");
        let Err(dropped) = keys[0].connect(&addr, Alpn::Tunnel).await else {
            panic!("the dropped key opened a session");
        };
        assert!(refused_key(&dropped), "{dropped:?}");
        let newest = peer_session(&keys[8], &addr, &id).await;
        assert!(newest.is_ok(), "{:?}", newest.err());
        let entry = listed(&side, &id).await.expect("listed");
        assert_eq!(entry["pairings"], 8, "{entry}");
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// `daemon pair` for a pairing code fails with why when the box has no
/// peer-to-peer endpoint or its endpoint cannot listen. Short codes keep
/// working for SSH clients.
async fn a_p2p_code_that_cannot_be_made_leaves_short_codes_working() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let plain = BoxSide::start(&tmp, "plain", "11600-11649").await;
        let endpoint = MemoryPeers::new().endpoint();
        let stopped = BoxSide::start_peer(&tmp, "stopped", "11650-11699", endpoint.clone()).await;
        endpoint.close().await;
        for (side, code) in [(&plain, "not_supported_yet"), (&stopped, "p2p_unavailable")] {
            let failed = side
                .h
                .call(
                    Method::RemotePair,
                    json!({"p2p_code": true}),
                    Context::default(),
                )
                .await
                .expect_err("a pairing code");
            assert_eq!(failed.code, code, "{failed:?}");
            let paired = side
                .h
                .call(Method::RemotePair, json!({}), Context::default())
                .await
                .expect("a short code after the failed pairing code");
            assert!(paired["code"].as_str().is_some(), "{paired}");
        }
        plain.stop().await;
        stopped.stop().await;
    })
    .await
    .expect("timeout");
}

/// A memory endpoint that records which `listen` calls the daemon made
/// (true for `Some`, false for `None`, failed ones included) and can make
/// `listen(Some)` fail, as a key file error or a failed bind would.
struct Recording {
    inner: Arc<MemoryPeer>,
    listens: std::sync::Mutex<Vec<bool>>,
    failing: bool,
}

impl Recording {
    /// Wraps a new endpoint of `peers`; `failing` makes every `listen(Some)`
    /// fail.
    fn new(peers: &MemoryPeers, failing: bool) -> Arc<Self> {
        Arc::new(Self {
            inner: peers.endpoint(),
            listens: std::sync::Mutex::default(),
            failing,
        })
    }

    /// The `listen` calls so far.
    fn listens(&self) -> Vec<bool> {
        self.listens.lock().expect("listens").clone()
    }
}

#[async_trait::async_trait]
impl PeerEndpoint for Recording {
    /// The inner endpoint's id.
    async fn id(&self) -> Result<devlanes_transport::PeerId, PeerError> {
        self.inner.id().await
    }

    /// The inner endpoint's address.
    async fn addr(&self) -> Result<PeerAddr, PeerError> {
        self.inner.addr().await
    }

    /// Dials through the inner endpoint.
    async fn connect(
        &self,
        addr: &PeerAddr,
        alpn: Alpn,
    ) -> Result<devlanes_transport::BoxConnection, devlanes_transport::TransportError> {
        self.inner.connect(addr, alpn).await
    }

    /// Records the call, then fails it or listens on the inner endpoint.
    async fn listen(
        &self,
        admission: Option<Arc<dyn devlanes_transport::Admission>>,
    ) -> Result<(), PeerError> {
        self.listens
            .lock()
            .expect("listens")
            .push(admission.is_some());
        if self.failing && admission.is_some() {
            return Err(PeerError::Bind("the test refuses to listen".into()));
        }
        self.inner.listen(admission).await
    }

    /// The inner endpoint's next connection.
    async fn accept(&self) -> Option<devlanes_transport::PeerIncoming> {
        self.inner.accept().await
    }

    /// Closes the peer's sessions on the inner endpoint.
    fn close_peer(&self, peer: &devlanes_transport::PeerId) {
        self.inner.close_peer(peer);
    }

    /// The inner endpoint's report.
    async fn report(&self) -> Option<devlanes_transport::NetworkReport> {
        self.inner.report().await
    }

    /// Closes the inner endpoint.
    async fn close(&self) {
        self.inner.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
/// A box that cannot read its clients paired peer to peer hands out no
/// pairing code, says why and what to run, and never listens or forgets its
/// ports. Those clients then find it unreachable, which they retry, instead
/// of refused. Short codes for SSH clients still work.
async fn a_box_that_cannot_read_its_paired_clients_hands_out_no_p2p_code() {
    use diesel::{Connection, RunQueryDsl};
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let peers = MemoryPeers::new();
        let side =
            BoxSide::start_peer(&tmp, "box", "11800-11899", Recording::new(&peers, false)).await;
        side.stop().await;
        let db = tmp.path.join("box").join("state.db");
        let mut c = diesel::SqliteConnection::establish(db.to_str().expect("path")).expect("db");
        diesel::sql_query("DROP TABLE p2p_clients")
            .execute(&mut c)
            .expect("drop the table");
        drop(c);

        let broken = Recording::new(&peers, false);
        let side = BoxSide::start_peer(&tmp, "box", "11800-11899", broken.clone()).await;
        let refused = side
            .h
            .call(
                Method::RemotePair,
                json!({"p2p_code": true}),
                Context::default(),
            )
            .await
            .expect_err("a pairing code without the paired clients");
        assert_eq!(refused.code, "p2p_unavailable", "{refused:?}");
        let message = refused.data["message"].as_str().unwrap_or_default();
        assert!(message.contains("devlanes daemon restart"), "{refused:?}");
        let code = side
            .h
            .call(Method::RemotePair, json!({}), Context::default())
            .await
            .expect("a code");
        assert!(code["code"].as_str().is_some(), "{code}");
        // Doctor is where the owner sees it, with nothing that contradicts it.
        let doctor = side
            .h
            .call(Method::Doctor, json!({}), Context::default())
            .await
            .expect("doctor");
        let p2p = &doctor["p2p"];
        assert_eq!(
            (&p2p["load_failed"], &p2p["listening"], &p2p["clients"]),
            (&json!(true), &json!(false), &json!(0)),
            "{p2p}"
        );
        side.stop().await;
        assert_eq!(
            broken.listens(),
            Vec::<bool>::new(),
            "neither listened nor forgot its ports"
        );
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// At daemon start a box tells its endpoint once to stop listening when no
/// client is paired peer to peer, which forgets the ports an earlier listener
/// kept. With a client paired it never does, also when its listen fails,
/// so the box keeps its ports for the next attempt. Stopping the box waits
/// for the startup decision, so the calls are read once it was made.
async fn startup_forgets_kept_ports_only_when_no_client_is_paired() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let peers = MemoryPeers::new();
        let fresh = Recording::new(&peers, false);
        let side = BoxSide::start_peer(&tmp, "box", "11700-11799", fresh.clone()).await;
        side.stop().await;
        assert_eq!(
            fresh.listens(),
            [false],
            "one listen(None) and nothing else"
        );

        let pairing = Recording::new(&peers, false);
        let side = BoxSide::start_peer(&tmp, "box", "11700-11799", pairing.clone()).await;
        let laptop = peers.endpoint();
        let p2p_code = new_p2p_code(&side).await;
        let id = format!("dl_cid_{}", "e".repeat(64));
        let answer = pair_p2p(&laptop, &p2p_code, &id).await;
        assert!(matches!(answer, PairAnswer::Paired { .. }), "{answer:?}");
        side.stop().await;

        let failing = Recording::new(&peers, true);
        let side = BoxSide::start_peer(&tmp, "box", "11700-11799", failing.clone()).await;
        // Nothing retries the failed listen, so doctor is where the owner
        // learns that the paired client cannot connect, and why.
        let p2p = eventually(SOON, || async {
            let doctor = side
                .h
                .call(Method::Doctor, json!({}), Context::default())
                .await
                .ok()?;
            Some(doctor["p2p"].clone()).filter(|p2p| !p2p["listen_error"].is_null())
        })
        .await
        .expect("doctor names the failed listen");
        assert_eq!(
            (&p2p["clients"], &p2p["listening"]),
            (&json!(1), &json!(false)),
            "{p2p}"
        );
        assert!(
            p2p["listen_error"]
                .as_str()
                .is_some_and(|error| error.contains("the test refuses to listen")),
            "{p2p}"
        );
        side.stop().await;
        assert_eq!(
            failing.listens(),
            [true],
            "a failed listen with a client paired keeps the ports"
        );
    })
    .await
    .expect("timeout");
}
