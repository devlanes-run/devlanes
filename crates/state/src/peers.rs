//! Peer-to-peer pairings. On a box, the paired clients, pinned by the key
//! they proved in the handshake. On a client, the paired boxes and where to
//! dial them.

use crate::{Error, Store, models::*, schema::*};
use diesel::prelude::*;
use serde::{Deserialize, Serialize};

/// One key a box paired with peer to peer, and the client it was paired
/// for. There is one row per key. Pairing the key again replaces its row,
/// also under another client id. A client keeps several keys, up to the
/// number the caller of [`Store::add_p2p_client`] keeps. A pairing never
/// replaces another key's row, so claiming another client's id evicts
/// nobody.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct P2pClient {
    /// The client's peer key, 64 lowercase hex digits.
    pub peer_key: String,
    /// The client's `dl_cid_` id.
    pub client_id: String,
    /// The client's host name when it last paired or connected.
    pub name: String,
    /// Unix milliseconds of the pairing.
    pub paired_at: i64,
    /// Unix milliseconds of the last session the box served it.
    pub last_seen: Option<i64>,
}

impl From<P2pClientRow> for P2pClient {
    /// Copies the row.
    fn from(row: P2pClientRow) -> Self {
        Self {
            peer_key: row.peer_key,
            client_id: row.client_id,
            name: row.name,
            paired_at: row.paired_at,
            last_seen: row.last_seen,
        }
    }
}

/// A box this client paired with peer to peer, under the name `remote
/// connect` uses for it. There is one row per box key. Pairing with the same
/// box again keeps the row's name and replaces where it is reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct P2pBox {
    /// The box's name on this client.
    pub name: String,
    /// The box's peer key, 64 lowercase hex digits; every dial is pinned to it.
    pub peer_key: String,
    /// The box's relay from the pairing code.
    pub relay_url: Option<String>,
    /// The socket addresses from the pairing code.
    pub direct_addrs: Vec<String>,
    /// The client forgets the box once its link stays unreachable for an
    /// hour; a disconnected ephemeral box is never forgotten.
    pub ephemeral: bool,
    /// Unix milliseconds of the pairing.
    pub paired_at: i64,
    /// The box refused this machine's key for this pairing, as after
    /// `daemon revoke` there ([`Store::refuse_p2p_pairing`]). A new pairing
    /// stores false.
    pub refused: bool,
}

impl From<P2pBoxRow> for P2pBox {
    /// Copies the row, splitting the addresses at spaces.
    fn from(row: P2pBoxRow) -> Self {
        Self {
            name: row.name,
            peer_key: row.peer_key,
            relay_url: row.relay_url,
            direct_addrs: row
                .direct_addrs
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            ephemeral: row.ephemeral != 0,
            paired_at: row.paired_at,
            refused: row.refused != 0,
        }
    }
}

impl Store {
    /// Stores `paired` and returns the row as stored. A row of the same box
    /// key keeps its name and gets the rest of `paired`, so pairing with a
    /// box again never renames it. A permanent row stays permanent: a
    /// pairing code for a throwaway box never makes a kept box one the
    /// client forgets. A new key takes `paired.name`. A name another key
    /// holds fails with [`Error::Conflict`].
    pub async fn add_p2p_box(&self, paired: P2pBox) -> Result<P2pBox, Error> {
        if paired.name.is_empty() || paired.peer_key.is_empty() {
            return Err(Error::Invalid("empty box name or peer key".into()));
        }
        if paired
            .direct_addrs
            .iter()
            .any(|addr| addr.is_empty() || addr.chars().any(char::is_whitespace))
        {
            return Err(Error::Invalid(
                "a box address is empty or has a space".into(),
            ));
        }
        self.call(move |c| {
            c.immediate_transaction(|c| {
                let kept: Option<(String, i32)> = p2p_boxes::table
                    .filter(p2p_boxes::peer_key.eq(&paired.peer_key))
                    .select((p2p_boxes::name, p2p_boxes::ephemeral))
                    .first(c)
                    .optional()?;
                let (name, ephemeral) = match kept {
                    Some((name, ephemeral)) => (name, ephemeral != 0 && paired.ephemeral),
                    None => (paired.name, paired.ephemeral),
                };
                let row = P2pBoxRow {
                    name,
                    peer_key: paired.peer_key,
                    relay_url: paired.relay_url,
                    direct_addrs: paired.direct_addrs.join(" "),
                    ephemeral: i32::from(ephemeral),
                    paired_at: paired.paired_at,
                    refused: i32::from(paired.refused),
                };
                diesel::insert_into(p2p_boxes::table)
                    .values(&row)
                    .on_conflict(p2p_boxes::peer_key)
                    .do_update()
                    .set((
                        p2p_boxes::relay_url.eq(&row.relay_url),
                        p2p_boxes::direct_addrs.eq(&row.direct_addrs),
                        p2p_boxes::ephemeral.eq(row.ephemeral),
                        p2p_boxes::paired_at.eq(row.paired_at),
                        p2p_boxes::refused.eq(row.refused),
                    ))
                    .execute(c)?;
                Ok(P2pBox::from(row))
            })
        })
        .await
    }

    /// The box paired peer to peer whose key is `peer_key`.
    pub async fn p2p_box_by_key(&self, peer_key: String) -> Result<Option<P2pBox>, Error> {
        self.call(move |c| {
            Ok(p2p_boxes::table
                .filter(p2p_boxes::peer_key.eq(peer_key))
                .select(P2pBoxRow::as_select())
                .first::<P2pBoxRow>(c)
                .optional()?
                .map(P2pBox::from))
        })
        .await
    }

    /// The box paired peer to peer under `name`.
    pub async fn p2p_box(&self, name: String) -> Result<Option<P2pBox>, Error> {
        self.call(move |c| {
            Ok(p2p_boxes::table
                .find(name)
                .select(P2pBoxRow::as_select())
                .first::<P2pBoxRow>(c)
                .optional()?
                .map(P2pBox::from))
        })
        .await
    }

    /// Every box paired peer to peer, by name.
    pub async fn p2p_boxes(&self) -> Result<Vec<P2pBox>, Error> {
        self.call(|c| {
            Ok(p2p_boxes::table
                .order(p2p_boxes::name)
                .select(P2pBoxRow::as_select())
                .load::<P2pBoxRow>(c)?
                .into_iter()
                .map(P2pBox::from)
                .collect())
        })
        .await
    }

    /// Deletes the box paired peer to peer under `name`. False when there
    /// was none.
    pub async fn delete_p2p_box(&self, name: String) -> Result<bool, Error> {
        self.call(move |c| Ok(diesel::delete(p2p_boxes::table.find(name)).execute(c)? > 0))
            .await
    }

    /// Deletes the box paired peer to peer under `name` only while it is the
    /// pairing with key `peer_key` made at `paired_at`, so a pairing made
    /// again since is kept. False when no such row was there.
    pub async fn delete_p2p_pairing(
        &self,
        name: String,
        peer_key: String,
        paired_at: i64,
    ) -> Result<bool, Error> {
        self.call(move |c| {
            let deleted = diesel::delete(
                p2p_boxes::table
                    .find(name)
                    .filter(p2p_boxes::peer_key.eq(peer_key))
                    .filter(p2p_boxes::paired_at.eq(paired_at)),
            )
            .execute(c)?;
            Ok(deleted > 0)
        })
        .await
    }

    /// Records that box `name` refused this machine's key, only while it is
    /// the pairing with key `peer_key` made at `paired_at`, so a pairing made
    /// again since stays usable. False when no such row was there.
    pub async fn refuse_p2p_pairing(
        &self,
        name: String,
        peer_key: String,
        paired_at: i64,
    ) -> Result<bool, Error> {
        self.call(move |c| {
            let changed = diesel::update(
                p2p_boxes::table
                    .find(name)
                    .filter(p2p_boxes::peer_key.eq(peer_key))
                    .filter(p2p_boxes::paired_at.eq(paired_at)),
            )
            .set(p2p_boxes::refused.eq(1))
            .execute(c)?;
            Ok(changed > 0)
        })
        .await
    }

    /// Pins `client`'s key, replacing the row of the same key, and keeps at
    /// most `keep` keys of its client id, the most recently paired, in one
    /// transaction; the key just paired is always kept.
    /// Returns the keys it dropped to stay within that, which the caller
    /// stops admitting.
    pub async fn add_p2p_client(
        &self,
        client: P2pClient,
        keep: usize,
    ) -> Result<Vec<String>, Error> {
        if client.client_id.is_empty() || client.peer_key.is_empty() {
            return Err(Error::Invalid("empty client id or peer key".into()));
        }
        self.call(move |c| {
            c.immediate_transaction(|c| {
                let client_id = client.client_id.clone();
                let row = P2pClientRow {
                    peer_key: client.peer_key,
                    client_id: client.client_id,
                    name: client.name,
                    paired_at: client.paired_at,
                    last_seen: client.last_seen,
                };
                // Deleted and inserted rather than updated, so the key's
                // new row is the newest by rowid.
                diesel::delete(p2p_clients::table.find(&row.peer_key)).execute(c)?;
                diesel::insert_into(p2p_clients::table)
                    .values(&row)
                    .execute(c)?;
                // Insertion order is pairing order. `paired_at` is the wall
                // clock, which may step back, and ordering by it could drop
                // the key just paired, which the caller pins anyway. This
                // relies on SQLite giving a new row the highest rowid in a
                // table without AUTOINCREMENT; the daemon only runs
                // `incremental_vacuum`, which keeps rowids.
                let dropped: Vec<String> = p2p_clients::table
                    .filter(p2p_clients::client_id.eq(&client_id))
                    .order(diesel::dsl::sql::<diesel::sql_types::BigInt>("rowid DESC"))
                    .offset(i64::try_from(keep).unwrap_or(i64::MAX))
                    .select(p2p_clients::peer_key)
                    .load(c)?;
                diesel::delete(p2p_clients::table.filter(p2p_clients::peer_key.eq_any(&dropped)))
                    .execute(c)?;
                Ok(dropped)
            })
        })
        .await
    }

    /// Every client paired peer to peer, by name, then client id.
    pub async fn p2p_clients(&self) -> Result<Vec<P2pClient>, Error> {
        self.call(|c| {
            Ok(p2p_clients::table
                .order((p2p_clients::name, p2p_clients::client_id))
                .select(P2pClientRow::as_select())
                .load::<P2pClientRow>(c)?
                .into_iter()
                .map(P2pClient::from)
                .collect())
        })
        .await
    }

    /// Records a session served at `at` to the client with key `peer_key`,
    /// now called `name`. Returns false when no client has that key.
    pub async fn touch_p2p_client(
        &self,
        peer_key: String,
        name: String,
        at: i64,
    ) -> Result<bool, Error> {
        self.call(move |c| {
            let changed = diesel::update(p2p_clients::table.find(peer_key))
                .set((
                    p2p_clients::name.eq(name),
                    p2p_clients::last_seen.eq(Some(at)),
                ))
                .execute(c)?;
            Ok(changed > 0)
        })
        .await
    }

    /// Deletes every pairing of `client_ids`, by token and peer to peer, in
    /// one transaction. A revoke then never removes one kind and keeps the
    /// other. Returns how many of each there were.
    pub async fn delete_client_pairings(
        &self,
        client_ids: Vec<String>,
    ) -> Result<(usize, usize), Error> {
        self.call(move |c| {
            c.immediate_transaction(|c| {
                let tokens = diesel::delete(
                    remote_pairings::table.filter(remote_pairings::client_id.eq_any(&client_ids)),
                )
                .execute(c)?;
                let keys = diesel::delete(
                    p2p_clients::table.filter(p2p_clients::client_id.eq_any(&client_ids)),
                )
                .execute(c)?;
                Ok((tokens, keys))
            })
        })
        .await
    }
}
