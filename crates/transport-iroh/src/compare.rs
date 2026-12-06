//! The check `devlanes doctor --p2p` makes of whether the router changes
//! ports per destination over IPv4. iroh's own report compares two relays
//! only when it needs a second answer, which on a network with IPv4 and
//! IPv6 it never does, so this asks every relay of the endpoint itself:
//! one new UDP socket, one QUIC address discovery exchange per relay, and
//! the addresses they saw compared.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use futures_util::StreamExt;
use iroh_relay::quic::{QUIC_ADDR_DISC_CLOSE_CODE, QUIC_ADDR_DISC_CLOSE_REASON, QuicClient};

/// How long closing the probe's socket may wait for the relays to learn
/// the exchanges ended.
const CLOSE_WAIT: Duration = Duration::from_millis(500);

/// A relay to ask.
pub(crate) struct Target {
    /// The name the relay's certificate carries.
    pub(crate) host: String,
    /// Where its address discovery listens, over IPv4.
    pub(crate) addr: SocketAddrV4,
}

/// What the relays that answered saw of the probe's socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Compared {
    /// Whether ports change per destination; `None` with fewer than two
    /// answers.
    pub(crate) varies: Option<bool>,
    /// How many relays answered.
    pub(crate) answers: usize,
    /// The public IPv4 address the first answer saw, to tell a later
    /// report on another network from the one this was made on.
    pub(crate) public: Option<Ipv4Addr>,
}

/// Asks every target at once, from one new IPv4 UDP socket, which address
/// it sees, and compares the answers that came in time; the whole check,
/// closing the socket included, ends by `wait`. A relay that does not
/// answer costs no more than that, and the others answer meanwhile. `tls` is the endpoint's own configuration, so only the
/// relays' real certificates are accepted.
pub(crate) async fn compare(
    targets: &[Target],
    tls: rustls::ClientConfig,
    wait: Duration,
) -> std::io::Result<Compared> {
    // The close comes out of `wait` too, so the whole check ends by it.
    let exchange = wait.saturating_sub(CLOSE_WAIT);
    let endpoint = noq::Endpoint::client(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))?;
    let client = QuicClient::new(endpoint.clone(), tls);
    let asks = targets.iter().map(|target| {
        let client = client.clone();
        async move {
            let seen = tokio::time::timeout(exchange, async {
                let connection = match client.create_conn(target.addr.into(), &target.host).await
                {
                    Ok(connection) => connection,
                    Err(error) => {
                        tracing::debug!(host = %target.host, %error, "the relay did not take the port check");
                        return None;
                    }
                };
                let seen = connection.observed_external_addr().next().await;
                connection.close(QUIC_ADDR_DISC_CLOSE_CODE, QUIC_ADDR_DISC_CLOSE_REASON);
                seen
            })
            .await;
            if seen.is_err() {
                tracing::debug!(host = %target.host, "the relay did not answer the port check in time");
            }
            seen.ok()
                .flatten()
                .map(|seen| SocketAddr::new(seen.ip().to_canonical(), seen.port()))
        }
    });
    let seen: Vec<SocketAddr> = futures_util::future::join_all(asks)
        .await
        .into_iter()
        .flatten()
        .collect();
    endpoint.close(0u32.into(), b"");
    let _ = tokio::time::timeout(CLOSE_WAIT, endpoint.wait_idle()).await;
    Ok(Compared {
        varies: varies(&seen),
        answers: seen.len(),
        public: seen.first().and_then(|seen| match seen.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        }),
    })
}

/// Whether ports change per destination, from what relays saw of one
/// socket: `None` with fewer than two answers, `true` when any two differ.
/// A different address counts like a different port, as in iroh's own
/// comparison: either way the box cannot reach the address it learned.
pub(crate) fn varies(seen: &[SocketAddr]) -> Option<bool> {
    let (first, rest) = seen.split_first()?;
    if rest.is_empty() {
        return None;
    }
    Some(rest.iter().any(|addr| addr != first))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use iroh_relay::server::{QuicConfig, Server, ServerConfig, testing};

    use super::*;

    /// Two answers that agree mean stable ports, any that differ in port or
    /// address mean changing ones, and fewer than two answers tell nothing.
    #[test]
    fn answers_compare_by_address_and_port() {
        let at = |text: &str| text.parse::<SocketAddr>().expect("address");
        let cases = [
            ("no answer", vec![], None),
            ("one answer", vec![at("203.0.113.7:4000")], None),
            (
                "the same port",
                vec![at("203.0.113.7:4000"), at("203.0.113.7:4000")],
                Some(false),
            ),
            (
                "another port",
                vec![at("203.0.113.7:4000"), at("203.0.113.7:4001")],
                Some(true),
            ),
            (
                "another address",
                vec![at("203.0.113.7:4000"), at("198.51.100.9:4000")],
                Some(true),
            ),
            (
                "a third that differs",
                vec![
                    at("203.0.113.7:4000"),
                    at("203.0.113.7:4000"),
                    at("203.0.113.7:4002"),
                ],
                Some(true),
            ),
        ];
        for (name, seen, expected) in cases {
            assert_eq!(varies(&seen), expected, "{name}");
        }
    }

    /// A relay with address discovery on loopback, with the certificate
    /// that names `localhost`.
    async fn relay()
    -> Result<(Server, Vec<rustls::pki_types::CertificateDer<'static>>), Box<dyn std::error::Error>>
    {
        let (certs, server_config) = testing::self_signed_tls_certs_and_config();
        let mut quic = QuicConfig::new((Ipv4Addr::LOCALHOST, 0));
        quic.server_config = Some(server_config);
        let mut config = ServerConfig::default();
        config.quic = Some(quic);
        Ok((Server::spawn(config).await?, certs))
    }

    /// Two relays on this machine see the probe's one socket at the same
    /// address and port, so the ports do not change; a relay that never
    /// answers costs the wait and leaves the other answers standing.
    #[tokio::test]
    async fn two_relays_see_one_socket_alike() -> Result<(), Box<dyn std::error::Error>> {
        tokio::time::timeout(Duration::from_secs(20), async {
            let (first, certs) = relay().await?;
            let (second, more) = relay().await?;
            let mut roots = rustls::RootCertStore::empty();
            for cert in certs.into_iter().chain(more) {
                roots.add(cert)?;
            }
            let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth();
            let target = |server: &Server| -> Result<Target, Box<dyn std::error::Error>> {
                let port = server.quic_addr().ok_or("no QUIC address")?.port();
                Ok(Target {
                    host: "localhost".into(),
                    addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
                })
            };
            // Nothing listens on this port, so it never answers.
            let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
            let targets = [
                target(&first)?,
                target(&second)?,
                Target {
                    host: "localhost".into(),
                    addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, silent.local_addr()?.port()),
                },
            ];
            let compared = compare(&targets, tls, Duration::from_secs(2)).await?;
            assert_eq!(
                compared,
                Compared {
                    varies: Some(false),
                    answers: 2,
                    public: Some(Ipv4Addr::LOCALHOST),
                }
            );
            first.shutdown().await?;
            second.shutdown().await?;
            Ok(())
        })
        .await?
    }
}
