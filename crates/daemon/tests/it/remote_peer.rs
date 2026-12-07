//! A client paired peer to peer over memory peer endpoints. `remote.connect`
//! with a pairing code pairs with the phase 2 box and keeps the box under
//! its name. The link reconnects while the box has no direct path. It stops
//! for good once the box refuses this machine, also after a restart. A starting daemon restores
//! such boxes from stored rows and gives each its own attempts, however
//! long the machine was off. It never resolves a name paired peer to peer
//! another way. Taken names fail and store nothing. A child of `remote`,
//! whose box and client harness it reuses.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use devlanes_proto::{Context, Method};
use devlanes_state::{P2pBox, RemoteHost, Store};
use devlanes_transport::{
    Admission, Alpn, P2pCode, P2pCodeSecret, PairAnswer, PairDesk, PairRequest, PathKind,
    PeerEndpoint, PeerId, PeerPath, answer_pairing, memory::MemoryPeers,
};
use serde_json::{Value, json};

use super::{
    BOX, BoxSide, ClientSide, SOON, box_port, echo, ipv6_loopback,
    pairing::{client_id, connect_unattended, new_p2p_code},
};
use crate::{LIMIT, cx, eventually, repo, temp};

// Port ranges: 11700-11999, which no other test in this binary uses.

/// The `remote ls` entry of box `name` once `check` holds for it.
async fn host_when(
    client: &ClientSide,
    name: &str,
    check: impl Fn(&Value) -> bool,
) -> Option<Value> {
    eventually(SOON, || async {
        let host = client.host_named(name).await;
        check(&host).then_some(host)
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
/// `remote.connect` with a pairing code pairs. It keeps the box under the
/// name it answered with and the key the pairing code named, connects and
/// mirrors its port. The pairing code then works no more, and a failed
/// pairing stores nothing. A new pairing code for the box keeps its name
/// and permanent pairing, whatever name and kind it comes with, and
/// replaces the link. With no direct path, the link reconnects with that
/// reason and comes back once there is one. Forgetting the box deletes its
/// pairing and record, so a later pairing code pairs it as new. A revoke on
/// the box, which then stops listening, ends the link `failed` with the
/// pair-again text and stores the refusal, so connecting again fails the
/// same way until a new pairing code clears it.
async fn a_p2p_code_pairs_and_connects_until_the_box_refuses_the_key() {
    if !ipv6_loopback().await {
        eprintln!("skipping a_p2p_code_pairs_and_connects_until_the_box_refuses_the_key: no IPv6");
        return;
    }
    tokio::time::timeout(LIMIT * 2, async {
        let tmp = temp();
        let main = repo(&tmp.path, "boxrepo", BOX);
        let peers = MemoryPeers::new();
        let endpoint = peers.endpoint();
        let side = BoxSide::start_peer(&tmp, "box", "11700-11799", endpoint.clone()).await;
        side.h
            .call(Method::Start, json!({"units": ["echo"]}), cx(&main))
            .await
            .expect("box start");
        let echo_port = box_port(&side.h, 0, "echo").await;
        let client =
            ClientSide::start_peer(&tmp, "client", "11800-11899", &[], peers.endpoint()).await;

        let p2p_code = new_p2p_code(&side).await.encode();
        let connected = client
            .h
            .call(
                Method::Connect,
                json!({"p2p_code": p2p_code, "background": true}),
                Context::default(),
            )
            .await
            .expect("connect with a pairing code");
        assert_eq!(connected["state"], "connected", "{connected}");
        let name = connected["host"].as_str().unwrap_or_default().to_owned();
        let key = endpoint.id().await.expect("id");
        let store = Store::open(client.h.home.join("state.db"))
            .await
            .expect("client store");
        let boxes = store.p2p_boxes().await.expect("boxes");
        let [paired] = boxes.as_slice() else {
            panic!("one box paired: {boxes:?}");
        };
        assert_eq!(
            (paired.name.as_str(), paired.peer_key.as_str()),
            (name.as_str(), key.to_string().as_str())
        );
        let mirrored = eventually(SOON, || async { echo(echo_port).await.then_some(()) }).await;
        assert!(
            mirrored.is_some(),
            "echo mirrored over the peer-to-peer pairing"
        );
        let listed = client.host_named(&name).await;
        assert_eq!(listed["transport"], "p2p", "{listed}");
        assert_eq!(
            listed["address"],
            format!("p2p:{}", key.short()),
            "{listed}"
        );

        let reused = client
            .h
            .call(
                Method::Connect,
                json!({"p2p_code": p2p_code, "name": "other", "background": true}),
                Context::default(),
            )
            .await
            .expect_err("a pairing code used twice");
        assert_eq!(reused.code, "pairing_refused", "{reused:?}");
        assert!(
            reused.data["message"]
                .as_str()
                .is_some_and(|message| message.contains("the box has no valid pairing code")),
            "{reused:?}"
        );
        assert_eq!(
            store.p2p_boxes().await.expect("boxes").len(),
            1,
            "the refused pairing stored nothing"
        );

        // A new pairing code for the same box, for a throwaway box and with
        // a name that is taken here, keeps the name and the permanent
        // pairing. It opens a new link.
        tokio::fs::write(
            client.h.home.join("config.yaml"),
            "remote:\n  boxes:\n    lab:\n      command: [devlanes-no-such-program, tunnel]\n",
        )
        .await
        .expect("config");
        let mut bus = client.h.engine.subscribe();
        let again = side
            .h
            .call(
                Method::RemotePair,
                json!({"p2p_code": true, "ephemeral": true}),
                Context::default(),
            )
            .await
            .expect("a pairing code for a throwaway box");
        let repaired = client
            .h
            .call(
                Method::Connect,
                json!({"p2p_code": again["p2p_code"], "name": "lab", "background": true}),
                Context::default(),
            )
            .await
            .expect("pair again");
        assert_eq!(repaired["host"], name.as_str(), "{repaired}");
        assert_eq!(
            repaired["paired"],
            json!({"name": name, "kept": true, "name_ignored": true, "held_by_pairing": null}),
            "{repaired}"
        );
        assert_eq!(repaired["state"], "connected", "{repaired}");
        let boxes = store.p2p_boxes().await.expect("boxes");
        assert!(
            matches!(boxes.as_slice(), [kept] if kept.name == name && !kept.ephemeral),
            "{boxes:?}"
        );
        // The old link was connected before the bus was subscribed and is
        // closed, which can only announce it stopped; `connected` for the
        // box comes from the watcher of a new link, which announces every
        // state it sees.
        let reopened = tokio::time::timeout(SOON, async {
            loop {
                match bus.recv().await {
                    Ok(event)
                        if event.event == devlanes_proto::remote::STATE_EVENT
                            && event.data["host"] == name.as_str()
                            && event.data["state"] == "connected" =>
                    {
                        return true;
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return false,
                }
            }
        })
        .await;
        assert_eq!(reopened, Ok(true), "the pairing replaced the live link");

        client
            .h
            .call(
                Method::Disconnect,
                json!({"host": name}),
                Context::default(),
            )
            .await
            .expect("disconnect");
        peers.set_reachable(key, false);
        connect_unattended(&client, json!({"host": name}))
            .await
            .expect("connect without a direct path");
        let retrying = host_when(&client, &name, |host| {
            host["state"] == "reconnecting"
                && host["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("no direct connection"))
        })
        .await;
        assert!(retrying.is_some(), "{}", client.host_named(&name).await);
        peers.set_reachable(key, true);
        let back = host_when(&client, &name, |host| host["state"] == "connected").await;
        assert!(back.is_some(), "{}", client.host_named(&name).await);

        // Forgetting closes the live link and deletes the pairing, so the
        // next pairing code pairs a box this machine does not know. Only
        // names of boxes paired peer to peer are forgotten. A name in
        // another case is refused with the stored spelling, as a connect is,
        // and forgets nothing.
        let shouted = name.to_uppercase();
        let ambiguous = client
            .h
            .call(
                Method::Disconnect,
                json!({"host": shouted, "forget": true}),
                Context::default(),
            )
            .await
            .expect_err("another case is not this box");
        assert_eq!(ambiguous.code, "box_name_ambiguous", "{ambiguous:?}");
        assert_eq!(
            ambiguous.data["paired_name"],
            name.as_str(),
            "{ambiguous:?}"
        );
        assert!(
            ambiguous.data["message"]
                .as_str()
                .is_some_and(|message| message
                    .contains(&format!("devlanes remote disconnect {name} --forget"))),
            "{ambiguous:?}"
        );
        assert_eq!(store.p2p_boxes().await.expect("boxes").len(), 1);
        let forgot = client
            .h
            .call(
                Method::Disconnect,
                json!({"host": name, "forget": true}),
                Context::default(),
            )
            .await
            .expect("forget");
        assert_eq!(forgot["forgotten"], json!([name]), "{forgot}");
        assert!(store.p2p_boxes().await.expect("boxes").is_empty());
        assert!(
            !store
                .remote_hosts()
                .await
                .expect("hosts")
                .iter()
                .any(|host| host.name == name),
            "the connection record is gone too"
        );
        assert_eq!(client.host_named(&name).await, Value::Null);
        let refused = client
            .h
            .call(
                Method::Disconnect,
                json!({"host": "lab", "forget": true}),
                Context::default(),
            )
            .await
            .expect_err("a remote.boxes entry is not forgotten");
        assert_eq!(refused.code, "box_not_p2p", "{refused:?}");
        let fresh = new_p2p_code(&side).await.encode();
        let paired_again = client
            .h
            .call(
                Method::Connect,
                json!({"p2p_code": fresh, "name": "lab2", "background": true}),
                Context::default(),
            )
            .await
            .expect("pair after forgetting");
        assert_eq!(
            paired_again["paired"],
            json!({"name": "lab2", "kept": false, "name_ignored": false, "held_by_pairing": null}),
            "{paired_again}"
        );
        let name = "lab2".to_owned();

        let id = client_id(&client).await;
        side.h
            .call(
                Method::RemoteRevoke,
                json!({"client": id}),
                Context::default(),
            )
            .await
            .expect("revoke");
        assert!(
            !endpoint.is_listening(),
            "no client and no pairing code is left"
        );
        let failed = host_when(&client, &name, |host| host["state"] == "failed").await;
        let Some(failed) = failed else {
            panic!("the link fails: {}", client.host_named(&name).await);
        };
        let error = failed["error"].as_str().unwrap_or_default();
        assert!(
            error.contains("no longer accepts this machine") && error.contains("<pairing-code>"),
            "{failed}"
        );
        assert_eq!(failed["revoked"], true, "{failed}");

        // The refusal is stored with the pairing, so a new link for it fails
        // as refused at once instead of dialing a box that stopped
        // listening, which would only be unreachable.
        let stored = eventually(SOON, || async {
            store
                .p2p_box(name.clone())
                .await
                .expect("box")
                .filter(|paired| paired.refused)
        })
        .await;
        assert!(stored.is_some(), "the refusal is stored");
        let again = connect_unattended(&client, json!({"host": name}))
            .await
            .expect_err("a pairing the box refused");
        assert!(
            again.data["message"]
                .as_str()
                .is_some_and(|message| message.contains("no longer accepts this machine")),
            "{again:?}"
        );
        assert_eq!(client.host_named(&name).await["revoked"], true);
        // A new pairing code pairs again and clears the refusal.
        let fresh = new_p2p_code(&side).await.encode();
        let repaired = client
            .h
            .call(
                Method::Connect,
                json!({"p2p_code": fresh, "background": true}),
                Context::default(),
            )
            .await
            .expect("pair after the revoke");
        assert_eq!(
            (&repaired["host"], &repaired["state"]),
            (&json!(name), &json!("connected")),
            "{repaired}"
        );
        let paired = store.p2p_box(name.clone()).await.expect("box");
        assert!(paired.is_some_and(|paired| !paired.refused));
        store.close().await.expect("close");
        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// `remote ls` gives a connected box `ping_ms`, and one paired peer to peer
/// the path its connection takes now: direct with the box's address and
/// its scope, or through a relay with no address; none while it has no
/// selected path. The box lists the client's path, and the IP of a direct
/// one as the connection's address. A box reached another way has no path.
/// No event carries an address.
async fn connected_boxes_list_how_their_connection_runs() {
    // Port ranges: 17000-17199, which no other test in this binary uses.
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let peers = MemoryPeers::new();
        let box_endpoint = peers.endpoint();
        let client_endpoint = peers.endpoint();
        let side = BoxSide::start_peer(&tmp, "box", "17000-17099", box_endpoint.clone()).await;
        let client = ClientSide::start_peer(
            &tmp,
            "client",
            "17100-17199",
            &[("box", &side)],
            client_endpoint.clone(),
        )
        .await;
        let mut client_events = client.h.engine.subscribe();
        let mut box_events = side.h.engine.subscribe();
        let p2p_code = new_p2p_code(&side).await.encode();
        let connected = client
            .h
            .call(
                Method::Connect,
                json!({"p2p_code": p2p_code, "name": "peer", "background": true}),
                Context::default(),
            )
            .await
            .expect("connect with a pairing code");
        assert_eq!(connected["state"], "connected", "{connected}");
        assert_eq!(connected.get("path"), None, "{connected}");

        let listed = host_when(&client, "peer", |host| host["path"].is_object()).await;
        let Some(listed) = listed else {
            panic!("no path: {}", client.host_named("peer").await);
        };
        assert_eq!(
            listed["path"],
            json!({"kind": "direct", "address": "127.0.0.1:0", "scope": "same_machine", "relay": null, "rtt_ms": 0}),
            "{listed}"
        );
        assert!(listed.get("ping_ms").is_some(), "{listed}");
        let box_key = box_endpoint.id().await.expect("box id");
        peers.set_path(
            box_key,
            Some(PeerPath {
                kind: PathKind::Relay,
                address: None,
                relay: Some("relay.example.invalid".into()),
                rtt_ms: None,
            }),
        );
        assert_eq!(
            client.host_named("peer").await["path"],
            json!({"kind": "relay", "address": null, "scope": null, "relay": "relay.example.invalid", "rtt_ms": null})
        );
        // A connection with no selected path lists no `path` at all.
        peers.set_path(box_key, None);
        let pathless = client.host_named("peer").await;
        assert_eq!(pathless["state"], "connected", "{pathless}");
        assert_eq!(pathless.get("path"), None, "{pathless}");

        let client_key = client_endpoint.id().await.expect("client id");
        peers.set_path(
            client_key,
            Some(PeerPath {
                kind: PathKind::Direct,
                address: Some("192.168.1.20:41641".parse().expect("address")),
                relay: None,
                rtt_ms: Some(3),
            }),
        );
        let id = client_id(&client).await;
        let connection = || async {
            let clients = side
                .h
                .call(Method::RemoteClients, json!({}), Context::default())
                .await
                .expect("clients");
            clients["items"]
                .as_array()?
                .iter()
                .find(|item| item["id"] == id.as_str())
                .and_then(|item| item["connections"].get(0).cloned())
        };
        let Some(listed) = eventually(SOON, connection).await else {
            panic!("the client is not listed as connected");
        };
        assert_eq!(listed["address"], "192.168.1.20", "{listed}");
        assert_eq!(
            listed["path"],
            json!({"kind": "direct", "address": "192.168.1.20:41641", "scope": "local_network", "relay": null, "rtt_ms": 3}),
            "{listed}"
        );
        peers.set_path(client_key, None);
        let pathless = connection().await.expect("still connected");
        // Without a path, the connection still says it runs peer to peer.
        assert_eq!(
            (
                pathless.get("path"),
                &pathless["address"],
                &pathless["transport"]
            ),
            (None, &Value::Null, &json!("p2p")),
            "{pathless}"
        );

        // The same box under another name, reached through the connector.
        client.connect("box").await;
        let other = client.host().await;
        assert_eq!(other["state"], "connected", "{other}");
        assert!(other.get("ping_ms").is_some(), "{other}");
        assert_eq!(other.get("path"), None, "{other}");

        let mut states = 0;
        for (bus, events) in [("client", &mut client_events), ("box", &mut box_events)] {
            loop {
                let event = match events.try_recv() {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(_) => break,
                };
                if bus == "client" && event.event == devlanes_proto::remote::STATE_EVENT {
                    states += 1;
                }
                let text = event.data.to_string();
                assert!(
                    !text.contains("127.0.0.1:0")
                        && !text.contains("192.168.1.20")
                        && event.data.get("path").is_none(),
                    "{bus}: {}: {text}",
                    event.event
                );
            }
        }
        // The client announced its two connections, so the check saw events.
        assert!(states > 0, "no remote.state event reached the client's bus");
        client.stop().await;
        side.stop().await;
    })
    .await
    .expect("timeout");
}

/// Milliseconds since the Unix epoch, the clock stored times are on.
fn now_ms() -> i64 {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock");
    i64::try_from(elapsed.as_millis()).expect("millis")
}

/// One hour in milliseconds.
const HOUR: i64 = 60 * 60 * 1000;

/// A pairing with box `name`, key `key` repeated to 64 digits, made
/// `paired_hours` ago.
fn paired_box(name: &str, key: char, ephemeral: bool, paired_hours: i64) -> P2pBox {
    P2pBox {
        name: name.into(),
        peer_key: key.to_string().repeat(64),
        relay_url: None,
        direct_addrs: Vec::new(),
        ephemeral,
        paired_at: now_ms() - paired_hours * HOUR,
        refused: false,
    }
}

/// A `remote_hosts` row for box `name` over `transport`, last connected
/// `hours` ago when set.
fn host_row(name: &str, transport: &str, wanted: bool, hours: Option<i64>) -> RemoteHost {
    RemoteHost {
        name: name.into(),
        transport: transport.into(),
        address: name.into(),
        daemon_version: None,
        last_connected: hours.map(|hours| now_ms() - hours * HOUR),
        wanted,
    }
}

/// Writes `boxes`, `hosts` and the user config `config` into the client
/// home `home`, before its engine starts.
async fn seed(home: &Path, boxes: &[P2pBox], hosts: &[RemoteHost], config: Option<&str>) {
    std::fs::create_dir_all(home).expect("home");
    if let Some(config) = config {
        std::fs::write(home.join("config.yaml"), config).expect("config");
    }
    let store = Store::open(home.join("state.db")).await.expect("store");
    for paired in boxes {
        store.add_p2p_box(paired.clone()).await.expect("pairing");
    }
    for host in hosts {
        store
            .upsert_remote_host(host.clone())
            .await
            .expect("connection record");
    }
    store.close().await.expect("close");
}

#[tokio::test(flavor = "multi_thread")]
/// A starting daemon restores boxes paired peer to peer that are offline,
/// and none gives up at its first failed dial, however long ago it was last
/// reached: a box last connected 2 days ago, a throwaway one 10 hours ago,
/// one 23 hours ago and paired 30 hours ago, and one that never connected.
/// Each reconnects with the reason, and every pairing stays.
async fn a_restored_box_keeps_trying_after_the_machine_was_off() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let home = tmp.path.join("client");
        let rows = [
            ("weekend", 'a', false, Some(60), 70),
            ("night", 'b', true, Some(10), 30),
            ("day", 'c', false, Some(23), 30),
            ("never", 'd', false, None, 30),
        ];
        let boxes: Vec<P2pBox> = rows
            .iter()
            .map(|(name, key, ephemeral, _, paired)| paired_box(name, *key, *ephemeral, *paired))
            .collect();
        let hosts: Vec<RemoteHost> = rows
            .iter()
            .map(|(name, _, _, last, _)| host_row(name, "p2p", true, *last))
            .collect();
        seed(&home, &boxes, &hosts, None).await;
        // No endpoint has the stored keys, so every dial is unreachable.
        let client = ClientSide::start_peer(
            &tmp,
            "client",
            "11900-11949",
            &[],
            MemoryPeers::new().endpoint(),
        )
        .await;
        for (name, ..) in rows {
            let retrying = host_when(&client, name, |host| {
                host["state"] == "reconnecting"
                    && host["error"]
                        .as_str()
                        .is_some_and(|error| error.contains("not reachable"))
            })
            .await;
            assert!(
                retrying.is_some(),
                "{name}: {}",
                client.host_named(name).await
            );
        }
        let store = Store::open(home.join("state.db")).await.expect("store");
        assert_eq!(store.p2p_boxes().await.expect("boxes").len(), rows.len());
        store.close().await.expect("close");
        client.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A starting daemon restores a pairing an earlier one stored as refused
/// as `failed` and `revoked` at once, without dialing: no endpoint has the
/// key, so a dial would only be unreachable. A throwaway box stays paired
/// then. A refused pairing with no link is listed the same way and fails a
/// connect, and forgetting it deletes it.
async fn a_refusal_survives_a_restart() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let home = tmp.path.join("client");
        let refused = |name, key, ephemeral| P2pBox {
            refused: true,
            ..paired_box(name, key, ephemeral, 1)
        };
        seed(
            &home,
            &[
                refused("kept", 'e', false),
                refused("spent", 'f', true),
                refused("idle", '7', false),
            ],
            &[
                host_row("kept", "p2p", true, Some(1)),
                host_row("spent", "p2p", true, Some(1)),
            ],
            None,
        )
        .await;
        let client = ClientSide::start_peer(
            &tmp,
            "client",
            "17200-17249",
            &[],
            MemoryPeers::new().endpoint(),
        )
        .await;
        for name in ["kept", "spent", "idle"] {
            let failed = host_when(&client, name, |host| host["state"] == "failed").await;
            let Some(failed) = failed else {
                panic!("{name}: {}", client.host_named(name).await);
            };
            assert_eq!(failed["revoked"], true, "{failed}");
            assert!(
                failed["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("no longer accepts this machine")),
                "{failed}"
            );
        }
        let again = connect_unattended(&client, json!({"host": "idle"}))
            .await
            .expect_err("a pairing the box refused");
        assert!(
            again.data["message"]
                .as_str()
                .is_some_and(|message| message.contains("no longer accepts this machine")),
            "{again:?}"
        );
        client
            .h
            .call(
                Method::Disconnect,
                json!({"host": "idle", "forget": true}),
                Context::default(),
            )
            .await
            .expect("forget");
        let store = Store::open(home.join("state.db")).await.expect("store");
        let names: Vec<String> = store
            .p2p_boxes()
            .await
            .expect("boxes")
            .into_iter()
            .map(|paired| paired.name)
            .collect();
        assert_eq!(names, ["kept", "spent"]);
        store.close().await.expect("close");
        client.stop().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread")]
/// A restored box recorded as paired peer to peer whose pairing is gone
/// fails with `box_pairing_missing` and never becomes an SSH destination. A
/// name that is both a paired box and a `remote.boxes` entry fails with
/// `box_name_ambiguous` on restore and on connect. A pairing that never
/// connected is listed as disconnected. A short code for a box paired peer
/// to peer is refused.
async fn p2p_box_names_are_never_resolved_another_way() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let home = tmp.path.join("client");
        let config =
            "remote:\n  boxes:\n    twice:\n      command: [devlanes-no-such-program, tunnel]\n";
        seed(
            &home,
            &[
                paired_box("solo", '5', false, 1),
                paired_box("twice", '6', false, 1),
            ],
            &[
                host_row("gone", "p2p", true, Some(1)),
                host_row("twice", "p2p", true, Some(1)),
            ],
            Some(config),
        )
        .await;
        let client = ClientSide::start_peer(
            &tmp,
            "client",
            "11950-11974",
            &[],
            MemoryPeers::new().endpoint(),
        )
        .await;
        for (name, text) in [
            ("gone", "no longer has the pairing"),
            (
                "twice",
                "both a box paired peer to peer and an entry of remote.boxes",
            ),
        ] {
            let failed = host_when(&client, name, |host| host["state"] == "failed").await;
            let Some(failed) = failed else {
                panic!("{name}: {}", client.host_named(name).await);
            };
            assert!(
                failed["error"]
                    .as_str()
                    .is_some_and(|error| error.contains(text)),
                "{failed}"
            );
        }
        let ambiguous = connect_unattended(&client, json!({"host": "twice"}))
            .await
            .expect_err("a name claimed twice");
        assert_eq!(ambiguous.code, "box_name_ambiguous", "{ambiguous:?}");
        assert_eq!(ambiguous.data["paired_name"], "twice", "{ambiguous:?}");
        let solo = client.host_named("solo").await;
        assert_eq!(
            (&solo["state"], &solo["transport"], &solo["address"]),
            (
                &json!("disconnected"),
                &json!("p2p"),
                &json!("p2p:55555555")
            ),
            "{solo}"
        );
        // A name that differs from a paired box's only in case is the same
        // conflict, with or without a code, and never an SSH destination
        // sharing the box's sync directory.
        for params in [
            json!({"host": "SOLO"}),
            json!({"host": "SOLO", "code": "ABCD-EFGH"}),
        ] {
            let spelled = connect_unattended(&client, params)
                .await
                .expect_err("a paired box's name in another case");
            assert_eq!(spelled.code, "box_name_ambiguous", "{spelled:?}");
            assert_eq!(
                (&spelled.data["name"], &spelled.data["paired_name"]),
                (&json!("SOLO"), &json!("solo")),
                "{spelled:?}"
            );
            assert!(
                spelled.data["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("over SSH")),
                "{spelled:?}"
            );
        }
        let coded = connect_unattended(&client, json!({"host": "solo", "code": "ABCD-EFGH"}))
            .await
            .expect_err("a short code for a box paired peer to peer");
        assert_eq!(coded.code, "bad_request", "{coded:?}");
        assert!(
            coded.data["message"]
                .as_str()
                .is_some_and(|message| message.contains("takes no short pairing code")),
            "{coded:?}"
        );
        client.stop().await;
    })
    .await
    .expect("timeout");
}

/// Lets every peer in, for both ALPNs.
struct AdmitAll;

impl Admission for AdmitAll {
    /// Always true.
    fn admit(&self, _: &PeerId, _: Alpn) -> bool {
        true
    }
}

/// A box that pairs every request under the name `Mesa`, counting them.
#[derive(Default)]
struct PairsAll {
    answered: AtomicU32,
}

#[async_trait::async_trait]
impl PairDesk for PairsAll {
    /// Pairs, as a box with a valid pairing code would.
    async fn decide(&self, _: &PairRequest) -> PairAnswer {
        self.answered.fetch_add(1, Ordering::SeqCst);
        PairAnswer::Paired {
            name: "Mesa".into(),
            server: "devlanes test-box".into(),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
/// A name another box has here, in any case, fails with `box_name_taken`
/// and says what has it. A given name fails before the dial. A derived one
/// whose suffixes are all taken fails after the box answered. A name that
/// starts like a pairing code is refused. None of them stores anything.
async fn a_taken_name_fails_and_stores_nothing() {
    tokio::time::timeout(LIMIT, async {
        let tmp = temp();
        let home = tmp.path.join("client");
        let mut hosts = vec![host_row("desk", "ssh", false, Some(1))];
        hosts.extend(
            std::iter::once("mesa".to_owned())
                .chain((2..=9).map(|n| format!("mesa-{n}")))
                .map(|name| host_row(&name, "ssh", false, Some(1))),
        );
        let config =
            "remote:\n  boxes:\n    lab:\n      command: [devlanes-no-such-program, tunnel]\n";
        seed(
            &home,
            &[paired_box("acme", 'b', false, 1)],
            &hosts,
            Some(config),
        )
        .await;
        let peers = MemoryPeers::new();
        let fake = peers.endpoint();
        fake.listen(Some(Arc::new(AdmitAll))).await.expect("listen");
        let desk = Arc::new(PairsAll::default());
        let answering = {
            let (fake, desk) = (fake.clone(), desk.clone());
            tokio::spawn(async move {
                while let Some(incoming) = fake.accept().await {
                    let _ = answer_pairing(incoming.connection, &*desk).await;
                }
            })
        };
        let p2p_code = P2pCode {
            addr: fake.addr().await.expect("addr"),
            secret: P2pCodeSecret([7; 16]),
            ephemeral: false,
        }
        .encode();
        let client =
            ClientSide::start_peer(&tmp, "client", "11975-11999", &[], peers.endpoint()).await;
        // (name asked for, code, taken_by, the box used the pairing code)
        let rows = [
            (Some("ACME"), "box_name_taken", Some("p2p"), false),
            (
                Some("desk"),
                "box_name_taken",
                Some("ssh_or_command"),
                false,
            ),
            (Some("Lab"), "box_name_taken", Some("user_config"), false),
            (Some("dlp1lab"), "bad_request", None, false),
            (None, "box_name_taken", Some("ssh_or_command"), true),
        ];
        for (name, code, taken_by, used) in rows {
            let refused = client
                .h
                .call(
                    Method::Connect,
                    json!({"p2p_code": p2p_code, "name": name, "background": true}),
                    Context::default(),
                )
                .await
                .expect_err("paired under a taken name");
            assert_eq!(refused.code, code, "{name:?}: {refused:?}");
            if let Some(taken_by) = taken_by {
                assert_eq!(refused.data["taken_by"], taken_by, "{name:?}: {refused:?}");
            }
            // Only another box paired peer to peer may be this box with an
            // old key.
            let forget = refused.data["message"]
                .as_str()
                .is_some_and(|message| message.contains("--forget"));
            assert_eq!(forget, taken_by == Some("p2p"), "{name:?}: {refused:?}");
            // The hint names the pairing as stored, which `--forget` finds.
            if forget {
                let message = refused.data["message"].as_str().unwrap_or_default();
                assert!(message.contains("disconnect acme --forget"), "{message}");
            }
            assert_eq!(
                refused.data["p2p_code_used"].as_bool().unwrap_or(false),
                used,
                "{name:?}: {refused:?}"
            );
        }
        assert_eq!(
            desk.answered.load(Ordering::SeqCst),
            1,
            "only the derived name reached the box"
        );
        let store = Store::open(home.join("state.db")).await.expect("store");
        let names: Vec<String> = store
            .p2p_boxes()
            .await
            .expect("boxes")
            .into_iter()
            .map(|paired| paired.name)
            .collect();
        assert_eq!(names, ["acme"], "no pairing was kept");

        // An earlier pairing holds the plain name, as when the box's key
        // changed: the box pairs under a suffix and the answer says which
        // pairing holds the name.
        for name in ["mesa", "mesa-2"] {
            store
                .delete_remote_host(name.into(), "ssh".into())
                .await
                .expect("free the name");
        }
        store
            .add_p2p_box(paired_box("Mesa", 'c', false, 1))
            .await
            .expect("an earlier pairing");
        let suffixed = connect_unattended(&client, json!({"p2p_code": p2p_code}))
            .await
            .expect("paired under a suffix");
        assert_eq!(
            suffixed["paired"],
            json!({"name": "mesa-2", "kept": false, "name_ignored": false, "held_by_pairing": "Mesa"}),
            "{suffixed}"
        );
        store.close().await.expect("close");
        answering.abort();
        client.stop().await;
    })
    .await
    .expect("timeout");
}
