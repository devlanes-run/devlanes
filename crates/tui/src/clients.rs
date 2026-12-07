//! Machines connected to this one as a box, as `remote.clients` lists them:
//! the clients paired with it and the ones a tunnel serves now. The boxes
//! view shows them and revokes a pairing.

use serde::Deserialize;
use serde_json::Value;

/// What `remote.clients` answered, with `remote.require_pairing`,
/// `remote.allow_connections` and whether the remote settings are invalid,
/// from this machine's user config when the TUI could read it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Clients {
    pub items: Vec<Client>,
    /// The daemon's clock when it answered, which the times count from.
    pub now_ms: Option<u64>,
    /// `false` when tunnels here serve clients without pairing.
    pub require_pairing: Option<bool>,
    /// `false` when tunnels here turn every client away.
    pub allow_connections: Option<bool>,
    /// True when invalid remote settings in config.yaml turned connections
    /// off.
    pub remote_invalid: bool,
}

/// One client by id: its pairings and its live connections.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Client {
    /// `dl_cid_…`; empty for a client of a release without ids.
    pub id: String,
    pub name: String,
    pub paired: bool,
    /// How many pairings it has: one per box name it paired under.
    pub pairings: u64,
    /// When its first pairing was made.
    pub paired_at_ms: Option<u64>,
    /// When its newest pairing was made; `None` from older daemons.
    pub last_paired_at_ms: Option<u64>,
    /// `p2p` when its newest pairing is peer to peer.
    pub last_paired_transport: Option<String>,
    pub last_seen_ms: Option<u64>,
    pub connections: Vec<Connection>,
    /// `p2p` when one of its pairings is peer to peer.
    pub transport: Option<String>,
}

/// A tunnel serving the client now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Connection {
    /// How it reaches this machine, `p2p`, `ssh` or `command`, as the
    /// daemon knows it; `None` from older daemons.
    pub transport: Option<String>,
    /// The client's address from `$SSH_CONNECTION`, or the IP of a direct
    /// path peer to peer; `None` over a command.
    pub address: Option<String>,
    /// How a connection paired peer to peer runs now; absent while it has
    /// no selected path, for other connections and from older daemons.
    pub path: Option<crate::boxes::ConnPath>,
    pub since_ms: Option<u64>,
    /// The client's devlanes version, from its handshake.
    pub version: Option<String>,
    /// What the client last reported mirroring; `None` before its first
    /// report and from clients that send none.
    pub mirror: Option<Mirror>,
}

/// The counts of a client's mirror report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Mirror {
    pub ports: u64,
    pub bound: u64,
    pub skipped_lanes: u64,
}

/// Characters of a client id the TUI shows and `daemon revoke` takes: the
/// prefix and 8 hex digits, as `devlanes daemon clients` prints it.
pub fn short_id(id: &str) -> String {
    let keep = devlanes_proto::remote::CLIENT_ID_PREFIX.len() + 8;
    id.chars().take(keep).collect()
}

/// Parses `remote.clients` leniently: an item this client cannot read is
/// left out instead of hiding every client.
pub fn parse(value: &Value) -> Clients {
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| serde_json::from_value::<Client>(item.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    Clients {
        items,
        now_ms: value.get("now_ms").and_then(Value::as_u64),
        require_pairing: value.get("require_pairing").and_then(Value::as_bool),
        allow_connections: value.get("allow_connections").and_then(Value::as_bool),
        remote_invalid: value.get("remote_invalid").and_then(Value::as_bool) == Some(true),
    }
}

impl Clients {
    /// How many clients have a tunnel open now.
    pub fn connected(&self) -> usize {
        self.items.iter().filter(|c| c.connected()).count()
    }

    /// How many clients are paired.
    pub fn paired(&self) -> usize {
        self.items.iter().filter(|c| c.paired).count()
    }
}

impl Client {
    /// Whether a tunnel serves it now.
    pub fn connected(&self) -> bool {
        !self.connections.is_empty()
    }

    /// Whether `remote.revoke` can take it: only a pairing can be revoked.
    pub fn revocable(&self) -> bool {
        self.paired && !self.id.is_empty()
    }

    /// When its newest pairing was made and whether it is peer to peer. An
    /// older daemon sends only the first pairing and whether any is peer to
    /// peer, so a pairing again does not show there.
    pub fn newest_pairing(&self) -> Option<(u64, bool)> {
        match self.last_paired_at_ms {
            Some(at) => Some((at, self.last_paired_transport.as_deref() == Some("p2p"))),
            None => Some((self.paired_at_ms?, self.transport.as_deref() == Some("p2p"))),
        }
    }

    /// When its oldest live connection began.
    pub fn connected_since(&self) -> Option<u64> {
        self.connections.iter().filter_map(|c| c.since_ms).min()
    }

    /// The live connection a row describes: the first with a path, else
    /// the first with an address, else the first. The row's kind, address
    /// and path all come from it, so they agree.
    pub fn shown(&self) -> Option<&Connection> {
        self.connections
            .iter()
            .find(|c| c.path.is_some())
            .or_else(|| self.connections.iter().find(|c| c.address.is_some()))
            .or_else(|| self.connections.first())
    }

    /// The address of the connection a row shows.
    pub fn address(&self) -> Option<&str> {
        self.shown()?.address.as_deref()
    }

    /// The devlanes version of its first live connection that sent one.
    pub fn version(&self) -> Option<&str> {
        self.connections.iter().find_map(|c| c.version.as_deref())
    }

    /// The path of the connection a row shows.
    pub fn path(&self) -> Option<&crate::boxes::ConnPath> {
        self.shown()?.path.as_ref()
    }

    /// How the connection a row shows reaches this machine, as
    /// [`Client::via_of`] words it. `None` while it is not connected.
    pub fn via(&self) -> Option<&'static str> {
        self.shown().map(|c| self.via_of(c))
    }

    /// How `connection`, one of its own, reaches this machine: the daemon's
    /// word for it, or from an older daemon `p2p` with a path or for a
    /// client paired peer to peer, `ssh` with an address from
    /// `$SSH_CONNECTION`, else `command`.
    pub fn via_of(&self, connection: &Connection) -> &'static str {
        // A word this release does not know falls back to the guess.
        match connection.transport.as_deref() {
            Some("p2p") => return "p2p",
            Some("ssh") => return "ssh",
            Some("command") => return "command",
            _ => {}
        }
        if connection.path.is_some()
            || (self.transport.as_deref() == Some("p2p") && connection.address.is_none())
        {
            "p2p"
        } else if connection.address.is_some() {
            "ssh"
        } else {
            "command"
        }
    }

    /// The first mirror report among its connections.
    pub fn mirror(&self) -> Option<&Mirror> {
        self.connections.iter().find_map(|c| c.mirror.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Unreadable items are left out; the rest keep their fields, and a
    /// reply without the TUI's addition has no `require_pairing`.
    #[test]
    fn remote_clients_parse_leniently() {
        let parsed = parse(&json!({
            "now_ms": 5_000,
            "items": [
                {"id": "dl_cid_0123456789abcdef", "name": "laptop", "paired": true, "pairings": 2,
                 "paired_at_ms": 1_000, "last_seen_ms": 4_000,
                 "connections": [
                     {"address": "203.0.113.4", "since_ms": 3_000,
                      "mirror": {"ports": 6, "bound": 5, "skipped_lanes": 1}},
                     {"address": null, "since_ms": 2_000, "version": "0.9.0", "mirror": null}
                 ]},
                {"id": "", "name": "old", "paired": false, "pairings": 0,
                 "connections": [{"address": "198.51.100.7", "since_ms": 4_500}]},
                {"id": "dl_cid_ff", "name": "mac", "paired": true, "pairings": 1,
                 "transport": "p2p",
                 "connections": [{"address": "192.0.2.4", "since_ms": 4_800,
                                  "path": {"kind": "direct", "address": "192.0.2.4:41641",
                                           "scope": "local_network", "relay": null, "rtt_ms": 3}}]},
                {"name": 7}
            ]
        }));
        assert_eq!(parsed.items.len(), 3);
        assert_eq!(parsed.now_ms, Some(5_000));
        assert_eq!(parsed.require_pairing, None);
        assert_eq!(parsed.allow_connections, None);
        assert_eq!((parsed.connected(), parsed.paired()), (3, 2));
        // How each connects: a path peer to peer, `$SSH_CONNECTION`'s
        // address over SSH, and neither through a command.
        let mac = &parsed.items[2];
        assert_eq!(mac.path().and_then(|p| p.rtt_ms), Some(3));
        assert_eq!(mac.via(), Some("p2p"));
        assert_eq!(parsed.items[1].via(), Some("ssh"));
        let mut command = parsed.items[1].clone();
        command.connections[0].address = None;
        assert_eq!(command.via(), Some("command"));
        let laptop = &parsed.items[0];
        assert!(laptop.revocable());
        assert_eq!(laptop.connected_since(), Some(2_000));
        assert_eq!(laptop.address(), Some("203.0.113.4"));
        assert_eq!(laptop.mirror().map(|m| m.bound), Some(5));
        assert_eq!(laptop.version(), Some("0.9.0"));
        assert_eq!(parsed.items[1].version(), None);
        assert_eq!(short_id(&laptop.id), "dl_cid_01234567");
        assert!(!parsed.items[1].revocable());
        assert_eq!(parse(&json!({})), Clients::default());
    }

    /// The daemon's kind wins over the guess, which takes a client paired
    /// peer to peer without an address for one connected peer to peer. With
    /// several connections, the kind, the address and the path come from
    /// one: the first with a path, else the first with an address.
    #[test]
    fn the_daemon_says_how_a_client_connects() {
        let shown = |connections: Value| {
            let client: Client = serde_json::from_value(json!({
                "name": "mac", "paired": true, "transport": "p2p", "connections": connections,
            }))
            .expect("client");
            (
                client.via(),
                client.address().map(str::to_owned),
                client.path().is_some(),
            )
        };
        let relay = json!({"kind": "relay", "address": null, "scope": null,
                           "relay": "relay.example.invalid", "rtt_ms": null});
        let ssh = Some("198.51.100.7".to_owned());
        for (connections, expected) in [
            (json!([{"address": null}]), (Some("p2p"), None, false)),
            (
                json!([{"address": null, "transport": "command"}]),
                (Some("command"), None, false),
            ),
            (
                json!([{"address": null, "transport": "later"}]),
                (Some("p2p"), None, false),
            ),
            (
                json!([{"address": null, "transport": "command"},
                       {"address": "198.51.100.7", "transport": "ssh"}]),
                (Some("ssh"), ssh.clone(), false),
            ),
            (
                json!([{"address": null}, {"address": "198.51.100.7"}]),
                (Some("ssh"), ssh.clone(), false),
            ),
            // Over SSH and peer to peer on a relay: the row is the relay
            // connection's, without the SSH address.
            (
                json!([{"address": "198.51.100.7", "transport": "ssh"},
                       {"address": null, "transport": "p2p", "path": relay}]),
                (Some("p2p"), None, true),
            ),
        ] {
            assert_eq!(shown(connections.clone()), expected, "{connections}");
        }
    }
}
