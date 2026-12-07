# devlanes-transport

The remote protocol between a client's daemon and the daemon on a box, independent of how the bytes travel. The client daemon uses `Session` or `Link` to mirror the box (registry, data streams, syncs); the box daemon runs `serve` behind `devlanes tunnel --stdio`. Transports such as `devlanes-transport-ssh` implement `Transport`.

## Usage

Client side, reconnecting with backoff:

```rust
use std::sync::Arc;
use devlanes_transport::{Backoff, DialTarget, Link, SessionOptions, Transport};

async fn client(transport: Arc<dyn Transport>) -> Result<(), Box<dyn std::error::Error>> {
    let mut options = SessionOptions::new("devlanes 0.1.0");
    options.client_id = "dl_cid_0f3c...".into(); // kept by the client machine across restarts
    options.client_name = "laptop".into();
    // options.pairing = Some(Arc::new(my_pairing)); // stored token, and a code when the box asks
    let link = Link::spawn(transport, options, Backoff::default());
    let session = link.connected().await?;
    println!("box proxy on {:?}", session.box_info().https_port);

    // Ports of non-hidden services and containers, bound locally under the same numbers.
    let ports: Vec<u16> = link.registry().current().mirrored_ports().into_keys().collect();
    if let Some(&port) = ports.first() {
        let _stream = session.open(DialTarget::Port { port }).await?;
    }
    Ok(())
}
```

Box side, over the tunnel's stdio:

```rust
use std::sync::Arc;
use devlanes_transport::{
    BoxServices, LoopbackDialer, NoPairing, NoSync, RegistrySnapshot, ServeOptions,
    SharedRegistry, TUNNEL_PREAMBLE, mux_server, serve, stdio,
};
use tokio::io::AsyncWriteExt;

async fn tunnel() -> Result<(), Box<dyn std::error::Error>> {
    // Before any mux byte, so the client can skip what a login shell printed.
    let mut stdout = tokio::io::stdout();
    stdout.write_all(TUNNEL_PREAMBLE.as_bytes()).await?;
    stdout.flush().await?;
    let registry = SharedRegistry::new(RegistrySnapshot::default(), 256);
    let services = BoxServices::new(
        Arc::new(registry.clone()),
        Arc::new(LoopbackDialer),
        Arc::new(NoSync),
        // Serves every client; a `PairingGate` checks tokens and trades codes instead.
        Arc::new(NoPairing),
    );
    // Without `.with_logs(source)` the box does not offer `unit_logs`.
    let connection = mux_server(Box::new(stdio()));
    serve(connection, services, ServeOptions::new("devlanes 0.1.0")).await?;
    Ok(())
}
```

Publish changes with `registry.publish(event)`. A daemon that only has full snapshots can publish `old.diff(&new)`. A transport that runs the tunnel reads its output with `read_preamble(stream, wait)` and returns `mux_client(Box::new(preamble.stream))` from `connect`. A preamble naming another protocol revision is `PreambleError::Protocol`, which `PreambleError::is_permanent` reports as permanent.

## API

- `Transport`: produces one `Connection` per `connect`.
- `Connection` and `ServerConnection`: the client's and the box's side of one connection; the client opens streams, the box accepts them.
- `mux_client` and `mux_server`: yamux over one byte pipe, for SSH, a command and `devlanes tunnel --stdio`.
- `read_preamble`: skips output before the tunnel's `TUNNEL_PREAMBLE` line, keeping it for errors.
- `Session`: one connection; `open`, `subscribe_sync`, `open_logs` (a `LogStream` of one unit's `LogEvent`s, with `unit_logs`), `report` (what the client mirrors, with `mirror_report`), `features`, `has_feature`, `box_info`, `round_trip` (the latest ping's), `closed`.
- `Link`: keeps a session alive and shares one `ClientRegistry` across reconnects. A transport error classified `TransportError::NeedsAuth` parks it in `LinkState::NeedsAuth` without retrying until `Link::resume`, and a session that needs pairing (`SessionError::is_needs_pairing`) in `LinkState::NeedsPairing` with the box's `PairingReason`. Other failures wait in `LinkState::Retrying`, from half a second up to 2 minutes between attempts, and `Link::resume` ends that wait too. `TransportError::AuthFailed`, rejected credentials on a box that never connected, stops it like `Permanent`, unless the caller knows a prompt went unanswered and turns it into `NeedsAuth` with `into_needs_auth`.
- `Registry`: snapshot plus events; `mirrored_ports`, `advertised_ports`, `authorize`, `diff`.
- `serve` with `BoxServices`: `RegistrySource` (told each client's `ClientInfo`, and handed its mirror reports), `Dialer`, `SyncSource`, `PairingGate`, and an optional `LogSource` (set with `with_logs`).
- `refuse`: answers a client's hello with a reason and ends the session, for a box that takes no connections; the client keeps it as a permanent `SessionError::Refused`.
- `PairingClient` and `PairingGate`: the client's stored token and code, and the box's check of a token and trade of a code.
- `memory::memory_transport`: in-process transport with freeze and sever controls for tests.
- `PeerEndpoint`: a daemon's peer-to-peer endpoint, which dials boxes by `PeerAddr` and lets clients in through an `Admission` during the handshake, for `TUNNEL_ALPN` sessions and `PAIR_ALPN` pairing; `devlanes-transport-iroh` implements it.
- `P2pCode`: a pairing code, a box's `PeerAddr` and a one-time `P2pCodeSecret` as `dlp1` text. `encode` writes it and `parse` reads it; a checksum catches typing mistakes.
- `request_pairing` and `answer_pairing`: the client's and the box's side of the one-request pairing exchange on a `PAIR_ALPN` connection; the box decides with a `PairDesk`.
- `PeerError`: why a peer operation failed, classified as transient or permanent when it becomes a `TransportError`.
- `memory::MemoryPeers`: in-memory peer endpoints for tests; `set_reachable` makes dials fail for lack of a direct path.
- `conformance`, with the `test-support` feature: the checks every connection type and peer endpoint passes, for transport crates' tests.

## Config example

```yaml
# devlanes.yaml on the box
services:
  admin:
    run: ./admin-server
    # Not mirrored to machines connected with devlanes remote connect.
    hidden: true
infra:
  # Containers whose ports are not mirrored either.
  hidden: [postgres]
```

A client running `devlanes remote connect <box>` binds every other service and container port locally under the same number; the box refuses streams to `admin`'s and `postgres`'s ports.

## Behaviour

Only the client opens streams, at most 512 at once; an open beyond that fails alone and the session stays up. With the `mirror_report` feature the client reports what it mirrors on the control stream, at most once per change, and the box hands the newest report of a burst to `RegistrySource::report`. The box dials only ports of running, non-hidden services, containers and external ports (state `external`) in its registry. A client without the `external_units` feature cannot read external ports (`UnitKind::External`), so a registry source leaves them out of that client's feed. An external port may name its loopback address (`PortInfo::address`); `LoopbackDialer` then dials only that address instead of `127.0.0.1`, then `::1`. The box rejects everything else, and closes open streams when their unit stops, disappears or becomes hidden. Tasks are listed with their state but never mirrored or dialed. A data stream whose one side finished and that stays silent for 60 s is closed. No request streams exist: a client never runs commands on the box. On a sync stream the client may send input after its request (`SyncSubscription::send`, then `finish_input` for an explicit end marker); the `SyncSource` reads it from `SyncInput`, and a client sending faster than the source reads waits. With the `sync_zstd` feature the box compresses each chunk zstd makes smaller (chunks under 256 bytes go raw, and so does the rest of a file after a chunk that did not shrink), and `SyncSubscription::next` returns it decompressed; the client compresses its input values the same way. Compressed data may not decode to more than the size its frame declares, at most 8 MiB. With the `unit_logs` feature, which a box lists only when it has a log source, the client may open log streams of the box's services and tasks by exact `UnitKey`, at most 8 per session. The box answers a hidden unit, an unknown one and any other kind with the same `not_registered` error, so a client cannot find hidden units by asking, and ends a stream with that error when its unit goes away or becomes hidden. A stream starts with a page of at most 1000 lines and 256 KiB, then while following carries new lines in batches of about 64 KiB of log text, and `Skipped` when the source dropped lines. `before` pages back and goes with neither `after` nor `follow`; the box refuses those mixes with `invalid_request`. The box cuts each text field of a line at 64 KiB, ending it with `…`, and ends a stream whose frame would still exceed the frame limit with `too_large`. A source that does not start a stream within the handshake limit ends it with `timeout`, and one that cannot reach what it reads from ends it with `unavailable`, which a client may retry. Pages and line batches are zstd-compressed when that makes them smaller. The client reads about two frames ahead, plus the stream window, so a slow reader makes the box wait instead of buffering. `Session::open_logs` against a box without the feature fails with `LogStreamError::Unsupported` and opens nothing. Pings run every 10 s; a session dies after 20 s with neither a pong nor any other incoming frame, so a large transfer does not starve it. On reconnect, the box's snapshot replaces the client's registry; until then the client keeps the last known state. The session ends when the registry feed fails or ends.

Before the welcome, the box's `PairingGate` checks the client's id and token from the hello. A client it does not serve gets `pairing_required` instead, may answer once with a one-time code, and gets a token for it or a refusal that ends the session; it learns nothing about the box until then. The reason is `missing` without a token and `invalid` for one the box does not accept, or `revoked` when the box revoked every pairing of the client and the client lists the `pairing_revoked` feature. A client told `invalid` or `revoked` empties its registry, so it mirrors nothing of the box until it pairs again. Asking a person for the code has no handshake limit, so the `PairingClient` bounds it, and the box waits for the code for `ServeOptions::pairing_timeout`. A box behind `refuse` sends `refused` with its reason instead, after the protocol check, and nothing else.

Both ends must speak the same `PROTOCOL_VERSION`, which also covers devlanes' payload shapes, and a mismatch is a permanent error. It changes only for breaking changes. Additive behaviour is a named feature: both ends list theirs in the handshake (`FEATURES` by default), and a side uses a feature only when the other lists it too.

## License

Apache-2.0
