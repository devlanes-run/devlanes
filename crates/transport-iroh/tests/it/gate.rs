//! The direct-path gate against a box only a relay can reach, with the relay
//! running in this process on loopback over plain HTTP.

use std::sync::Arc;
use std::time::{Duration, Instant};

use devlanes_transport::{Alpn, BoxError, PeerAddr, PeerEndpoint, PeerError, PeerId, TUNNEL_ALPN};
use iroh::endpoint::{PortmapperConfig, presets};
use iroh::{Endpoint, RelayMode, RelayUrl};
use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use super::{Everyone, Home, TestResult, bounded};

/// A relay on a free loopback port, without TLS: iroh's relay client takes
/// `http` URLs, so the tests need no certificate.
async fn relay() -> Result<(Server, String), BoxError> {
    let mut config = ServerConfig::default();
    config.relay = Some(RelayConfig::new(([127, 0, 0, 1], 0)));
    let server = Server::spawn(config).await?;
    let addr = server.http_addr().ok_or("the relay has no HTTP address")?;
    Ok((server, format!("http://{addr}")))
}

/// A dial that knows only the box's id and relay still ends on a direct
/// path. A pairing code without addresses gives a dial just that. The relay
/// carries the handshake and the address discovery, then hole punching
/// finds the box.
#[tokio::test]
async fn a_box_known_only_by_its_relay_is_reached_directly() -> TestResult {
    bounded(Duration::from_secs(30), async {
        let (_relay, url) = relay().await?;
        let home = Home::new()?;
        let boxed = home.endpoint("box", vec![url.clone()]);
        let client = home.endpoint("client", vec![url]);
        boxed.listen(Some(Arc::new(Everyone))).await?;
        let found = boxed.addr().await?;
        assert!(found.relay.is_some(), "the box named no relay");
        let addr = PeerAddr {
            direct: Vec::new(),
            ..found
        };
        let connection = client.connect(&addr, Alpn::Tunnel).await?;
        let mut incoming = boxed.accept().await.ok_or("no connection")?.connection;
        let mut stream = connection.open().await?;
        stream.write_all(b"direct").await?;
        let mut boxed_stream = incoming.accept().await.ok_or("no stream")?;
        let mut read = [0; 6];
        boxed_stream.read_exact(&mut read).await?;
        assert_eq!(&read, b"direct");
        client.close().await;
        boxed.close().await;
        Ok(())
    })
    .await
}

/// With a relay that never answers, only the first `addr` after the bind
/// waits for it, and a caller that gave up during that wait left the bind
/// and its deadline in place: the next caller waits out the rest only, and
/// any later one returns at once with the configured relay. The relay is a
/// loopback listener that never accepts.
#[tokio::test]
async fn an_unanswering_relay_delays_only_the_first_addr() -> TestResult {
    bounded(Duration::from_secs(30), async {
        let silent = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", silent.local_addr()?);
        let home = Home::new()?;
        let endpoint = home.endpoint("box", vec![url.clone()]);
        let gave_up = tokio::time::timeout(Duration::from_secs(4), endpoint.addr()).await;
        assert!(gave_up.is_err(), "the silent relay answered");

        let second = Instant::now();
        let addr = endpoint.addr().await?;
        let second = second.elapsed();
        let third = Instant::now();
        endpoint.addr().await?;
        let third = third.elapsed();
        eprintln!("second addr after {second:?}, third after {third:?}");
        // The wait ends 5 s after the bind, about 1 s after the first caller
        // gave up; a bind started again would wait 5 s more.
        assert!(second < Duration::from_secs(3), "waited {second:?}");
        assert!(third < Duration::from_secs(1), "waited {third:?}");
        assert_eq!(addr.relay.as_deref(), Some(url.as_str()));
        endpoint.close().await;
        Ok(())
    })
    .await
}

/// A pairing code naming a relay this machine does not use cannot make the dial
/// contact it: the dial fails as transient, saying why, and a listener
/// standing in for that relay on loopback got no connection by then. The
/// client has a working relay of its own, so the foreign one is dropped by
/// the allow-list, not by a client that cannot use relays at all.
#[tokio::test]
async fn a_relay_this_machine_does_not_use_is_never_contacted() -> TestResult {
    bounded(Duration::from_secs(30), async {
        let (_relay, url) = relay().await?;
        let foreign = std::net::TcpListener::bind("127.0.0.1:0")?;
        foreign.set_nonblocking(true)?;
        let home = Home::new()?;
        let client = home.endpoint("client", vec![url]);
        let addr = PeerAddr {
            id: PeerId(*iroh::SecretKey::generate().public().as_bytes()),
            relay: Some(format!("http://{}", foreign.local_addr()?)),
            direct: Vec::new(),
        };
        let Err(error) = client.connect(&addr, Alpn::Tunnel).await else {
            return Err("a box was reached through no path".into());
        };
        assert!(!error.is_permanent(), "{error}");
        let cause = error.downcast_ref::<PeerError>();
        assert!(
            matches!(cause, Some(PeerError::Unreachable(text)) if text.contains("not one this machine uses")),
            "{error}"
        );
        assert!(
            matches!(foreign.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "the dial contacted the foreign relay"
        );
        client.close().await;
        Ok(())
    })
    .await
}

/// A box with no IP transport, so the relay is its only path, and a dial
/// from a client that knows its relay. The handshake crosses the relay and
/// the box accepts the connection, but the dial fails as transient after the
/// gate's wait, and the box never gets a stream: the client closes the
/// connection instead of using the relay for data.
#[tokio::test]
async fn the_direct_gate_fails_cleanly_on_a_relay_only_box() -> TestResult {
    bounded(Duration::from_secs(30), async {
        let (_relay, url) = relay().await?;
        let boxed = Endpoint::builder(presets::Minimal)
            // iroh maps ports by default, which probes the router.
            .portmapper_config(PortmapperConfig::Disabled)
            .clear_ip_transports()
            .relay_mode(RelayMode::Custom(url.parse::<RelayUrl>()?.into()))
            .alpns(vec![TUNNEL_ALPN.to_vec()])
            .bind()
            .await?;
        boxed.online().await;
        let (accepted_tx, mut accepted) = mpsc::unbounded_channel();
        let accepting = boxed.clone();
        tokio::spawn(async move {
            while let Some(incoming) = accepting.accept().await {
                if let Ok(connection) = incoming.await {
                    let _ = accepted_tx.send(connection);
                }
            }
        });

        let home = Home::new()?;
        let client = home.endpoint("client", vec![url.clone()]);
        let addr = PeerAddr {
            id: PeerId(*boxed.id().as_bytes()),
            relay: Some(url),
            direct: Vec::new(),
        };
        let started = Instant::now();
        let Err(error) = client.connect(&addr, Alpn::Tunnel).await else {
            return Err("a relay-only box was dialed".into());
        };
        assert!(!error.is_permanent(), "{error}");
        assert!(
            matches!(
                error.downcast_ref::<PeerError>(),
                Some(PeerError::NoDirectPath { .. })
            ),
            "{error}"
        );
        assert!(
            started.elapsed() >= Duration::from_secs(15),
            "gave up early"
        );

        let connection = accepted.recv().await.ok_or("the box got no connection")?;
        assert!(
            connection.accept_bi().await.is_err(),
            "a stream reached the box over the relay"
        );
        boxed.close().await;
        Ok(())
    })
    .await
}
