//! Setup records, task history, rollups, remote hosts, retention and reset.

use devlanes_core::{Actor, ActorKind, ExitOutcome, ProcessIdentity};
use devlanes_state::{
    Error, RemoteHost, RollupRow, SCHEMA_VERSION, Store, TaskRunInput, UnitRunInput,
};

use crate::{lane, project, schema};

#[tokio::test]
/// Migration 010 keeps the boxes of earlier daemons, none of them wanted, and
/// adds empty pairing tables; its down script drops those and keeps the hosts.
async fn migration_adds_unwanted_remote_hosts_and_down_keeps_them() {
    use diesel::{migration::MigrationSource, prelude::*};
    use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};
    const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");
    let dir = tempfile::tempdir().expect("directory");
    let path = dir.path().join("hosts.db");
    let mut c = SqliteConnection::establish(path.to_str().expect("path")).expect("connection");
    c.applied_migrations().expect("ledger");
    let migrations = <_ as MigrationSource<diesel::sqlite::Sqlite>>::migrations(&MIGRATIONS)
        .expect("migrations");
    c.run_migrations(&migrations[..9]).expect("v9");
    diesel::insert_into(schema::remote_hosts::table)
        .values((
            schema::remote_hosts::name.eq("box"),
            schema::remote_hosts::transport.eq("ssh"),
            schema::remote_hosts::address.eq("box.example.invalid"),
            schema::remote_hosts::last_connected.eq(Some(5_i64)),
        ))
        .execute(&mut c)
        .expect("legacy host");
    let store = Store::open(&path).await.expect("upgrade");
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    let hosts = store.remote_hosts().await.expect("hosts");
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].last_connected, Some(5));
    assert!(!hosts[0].wanted, "an earlier daemon's box is not restored");
    assert!(
        store
            .set_remote_host_wanted("box".into(), true)
            .await
            .expect("want")
    );
    assert!(store.remote_pairings().await.expect("pairings").is_empty());
    assert_eq!(store.remote_token("box".into()).await.expect("token"), None);
    store
        .set_remote_token("box".into(), "dl_rt_x".into(), 1)
        .await
        .expect("token");
    store.close().await.expect("close");
    // Later migrations go first; 010 is the one under test.
    while c.applied_migrations().expect("ledger").len() > 10 {
        c.revert_last_migration(MIGRATIONS)
            .expect("down a later migration");
    }
    c.revert_last_migration(MIGRATIONS).expect("down 010");
    let names: Vec<String> = schema::remote_hosts::table
        .select(schema::remote_hosts::name)
        .load(&mut c)
        .expect("hosts after down");
    assert_eq!(names, ["box"]);
    let gone = diesel::sql_query("SELECT host FROM remote_tokens").execute(&mut c);
    assert!(gone.is_err(), "down drops the pairing tables");
    c.run_pending_migrations(MIGRATIONS).expect("redo 010");
}

#[tokio::test]
/// Migration 016 adds `p2p_clients` to a version 15 database: one row per
/// key, a pairing never replaces another key's row, a client keeps its
/// newest keys up to the limit, and a revoke or a state reset deletes them.
/// Its down script drops the table.
async fn migration_adds_p2p_clients_and_down_drops_them() {
    use devlanes_state::P2pClient;
    use diesel::{migration::MigrationSource, prelude::*};
    use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};
    const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");
    let dir = tempfile::tempdir().expect("directory");
    let path = dir.path().join("peers.db");
    let mut c = SqliteConnection::establish(path.to_str().expect("path")).expect("connection");
    c.applied_migrations().expect("ledger");
    let migrations = <_ as MigrationSource<diesel::sqlite::Sqlite>>::migrations(&MIGRATIONS)
        .expect("migrations");
    c.run_migrations(&migrations[..15]).expect("v15");
    let store = Store::open(&path).await.expect("upgrade");
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    let client = |key: &str, id: &str, name: &str| P2pClient {
        peer_key: key.repeat(64),
        client_id: format!("dl_cid_{id}"),
        name: name.into(),
        paired_at: 1,
        last_seen: None,
    };
    // Two keys per client here; pairings in one millisecond unless set.
    let pin = |client: P2pClient| {
        let store = store.clone();
        async move { store.add_p2p_client(client, 2).await.expect("pin") }
    };
    assert!(pin(client("a", "laptop", "laptop")).await.is_empty());
    assert!(pin(client("b", "desk", "desk")).await.is_empty());
    // A second key of the laptop keeps the first, and the desk's key is
    // left alone: a pairing never replaces another key's row.
    assert!(pin(client("c", "laptop", "laptop")).await.is_empty());
    // A third key goes over the limit and drops the laptop's oldest.
    assert_eq!(pin(client("d", "laptop", "laptop")).await, ["a".repeat(64)]);
    // The desk's key paired again under another id replaces its own row.
    assert!(pin(client("b", "other", "other")).await.is_empty());
    // After the clock stepped back, the key just paired is still the newest.
    let stepped_back = P2pClient {
        paired_at: 0,
        ..client("e", "laptop", "laptop")
    };
    assert_eq!(pin(stepped_back).await, ["c".repeat(64)]);
    assert!(
        store
            .touch_p2p_client("d".repeat(64), "laptop-2".into(), 9)
            .await
            .expect("touch")
    );
    let pinned: Vec<(String, String, Option<i64>)> = store
        .p2p_clients()
        .await
        .expect("clients")
        .into_iter()
        .map(|client| (client.peer_key, client.client_id, client.last_seen))
        .collect();
    assert_eq!(
        pinned,
        [
            ("e".repeat(64), "dl_cid_laptop".into(), None),
            ("d".repeat(64), "dl_cid_laptop".into(), Some(9)),
            ("b".repeat(64), "dl_cid_other".into(), None),
        ]
    );
    // A revoke deletes a client's pairings of both kinds together.
    store
        .add_remote_pairing(
            devlanes_state::RemotePairing {
                client_id: "dl_cid_laptop".into(),
                name: "laptop".into(),
                token_sha256: "0".repeat(64),
                paired_at: 1,
                last_seen: None,
            },
            8,
        )
        .await
        .expect("token pairing");
    assert_eq!(
        store
            .delete_client_pairings(vec!["dl_cid_laptop".into()])
            .await
            .expect("revoke"),
        (1, 2)
    );
    // `daemon reset-state` forgets every pinned key with the other pairings.
    store.reset().await.expect("reset");
    assert!(store.p2p_clients().await.expect("clients").is_empty());
    store.close().await.expect("close");
    while c.applied_migrations().expect("ledger").len() > 16 {
        c.revert_last_migration(MIGRATIONS)
            .expect("down a later migration");
    }
    c.revert_last_migration(MIGRATIONS).expect("down 016");
    let gone = diesel::sql_query("SELECT peer_key FROM p2p_clients").execute(&mut c);
    assert!(gone.is_err(), "down drops p2p_clients");
    c.run_pending_migrations(MIGRATIONS).expect("redo 016");
}

#[tokio::test]
/// Migration 017 adds `p2p_boxes` to a version 16 database: pairing with a
/// box again keeps its name, takes the new addresses and stays permanent, a
/// name another box key holds is refused, forgetting deletes only the
/// pairing and transport it names, and a state reset deletes the rows. Its
/// down script drops the table.
async fn migration_adds_p2p_boxes_and_down_drops_them() {
    use devlanes_state::{Error, P2pBox};
    use diesel::{migration::MigrationSource, prelude::*};
    use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};
    const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");
    let dir = tempfile::tempdir().expect("directory");
    let path = dir.path().join("boxes.db");
    let mut c = SqliteConnection::establish(path.to_str().expect("path")).expect("connection");
    c.applied_migrations().expect("ledger");
    let migrations = <_ as MigrationSource<diesel::sqlite::Sqlite>>::migrations(&MIGRATIONS)
        .expect("migrations");
    c.run_migrations(&migrations[..16]).expect("v16");
    let store = Store::open(&path).await.expect("upgrade");
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    let paired = |name: &str, key: &str, addrs: &[&str]| P2pBox {
        name: name.into(),
        peer_key: key.repeat(64),
        relay_url: Some("https://relay1.devlanes.run".into()),
        direct_addrs: addrs.iter().map(|addr| (*addr).to_owned()).collect(),
        ephemeral: false,
        paired_at: 1,
        refused: false,
    };
    let first = paired("acme", "a", &["192.0.2.7:4433", "[2001:db8::1]:4433"]);
    assert_eq!(store.add_p2p_box(first.clone()).await.expect("pair"), first);
    assert_eq!(
        store
            .p2p_box_by_key("a".repeat(64))
            .await
            .expect("read by key"),
        Some(first)
    );
    // A new pairing code from the same box, for a throwaway box and under
    // another name, keeps the name and stays permanent.
    let again = P2pBox {
        relay_url: None,
        ephemeral: true,
        ..paired("acme-2", "a", &["192.0.2.8:4433"])
    };
    let kept = P2pBox {
        name: "acme".into(),
        ephemeral: false,
        ..again.clone()
    };
    assert_eq!(store.add_p2p_box(again).await.expect("pair again"), kept);
    assert_eq!(store.p2p_boxes().await.expect("boxes"), [kept]);
    // Another box cannot take the name.
    let taken = store.add_p2p_box(paired("acme", "b", &[])).await;
    assert!(matches!(taken, Err(Error::Conflict { .. })), "{taken:?}");
    // Forgetting deletes only the pairing it was about: not one made again
    // since, and not another transport's row under the name.
    let stale = store
        .delete_p2p_pairing("acme".into(), "a".repeat(64), 0)
        .await
        .expect("forget a stale pairing");
    assert!(!stale && store.p2p_box("acme".into()).await.expect("read").is_some());
    store
        .upsert_remote_host(devlanes_state::RemoteHost {
            name: "acme".into(),
            transport: "ssh".into(),
            address: "acme".into(),
            daemon_version: None,
            last_connected: Some(1),
            wanted: true,
        })
        .await
        .expect("ssh row");
    let other = store
        .delete_remote_host("acme".into(), "p2p".into())
        .await
        .expect("forget a p2p row");
    assert!(!other && store.remote_hosts().await.expect("hosts").len() == 1);
    assert!(
        store
            .delete_p2p_pairing("acme".into(), "a".repeat(64), 1)
            .await
            .expect("forget the pairing")
    );
    store.reset().await.expect("reset");
    assert!(store.p2p_boxes().await.expect("boxes").is_empty());
    store.close().await.expect("close");
    while c.applied_migrations().expect("ledger").len() > 17 {
        c.revert_last_migration(MIGRATIONS)
            .expect("down a later migration");
    }
    c.revert_last_migration(MIGRATIONS).expect("down 017");
    let gone = diesel::sql_query("SELECT name FROM p2p_boxes").execute(&mut c);
    assert!(gone.is_err(), "down drops p2p_boxes");
    c.run_pending_migrations(MIGRATIONS).expect("redo 017");
}

#[tokio::test]
/// Migration 018 keeps a version 17 pairing usable. A refusal is stored
/// only for the pairing it was about, survives reopening the store, and a
/// new pairing with the box clears it. Its down script drops the column.
async fn migration_stores_a_p2p_refusal_until_the_box_is_paired_again() {
    use devlanes_state::P2pBox;
    use diesel::{migration::MigrationSource, prelude::*};
    use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};
    const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");
    let dir = tempfile::tempdir().expect("directory");
    let path = dir.path().join("refused.db");
    let mut c = SqliteConnection::establish(path.to_str().expect("path")).expect("connection");
    c.applied_migrations().expect("ledger");
    let migrations = <_ as MigrationSource<diesel::sqlite::Sqlite>>::migrations(&MIGRATIONS)
        .expect("migrations");
    c.run_migrations(&migrations[..17]).expect("v17");
    diesel::sql_query(format!(
        "INSERT INTO p2p_boxes (name, peer_key, paired_at) VALUES ('acme', '{}', 1)",
        "a".repeat(64)
    ))
    .execute(&mut c)
    .expect("a version 17 pairing");
    let store = Store::open(&path).await.expect("upgrade");
    let read = || async { store.p2p_box("acme".into()).await.expect("read") };
    assert_eq!(read().await.map(|paired| paired.refused), Some(false));
    let stale = store
        .refuse_p2p_pairing("acme".into(), "a".repeat(64), 0)
        .await
        .expect("refuse a stale pairing");
    assert!(!stale && read().await.is_some_and(|paired| !paired.refused));
    assert!(
        store
            .refuse_p2p_pairing("acme".into(), "a".repeat(64), 1)
            .await
            .expect("refuse")
    );
    store.close().await.expect("close");
    let store = Store::open(&path).await.expect("reopen");
    let refused = store.p2p_box("acme".into()).await.expect("read");
    assert_eq!(refused.as_ref().map(|paired| paired.refused), Some(true));
    let again = P2pBox {
        paired_at: 2,
        refused: false,
        ..refused.expect("still paired")
    };
    store.add_p2p_box(again).await.expect("pair again");
    let paired = store.p2p_box("acme".into()).await.expect("read");
    assert_eq!(paired.map(|paired| paired.refused), Some(false));
    store.close().await.expect("close");
    c.revert_last_migration(MIGRATIONS).expect("down 018");
    let gone = diesel::sql_query("SELECT refused FROM p2p_boxes").execute(&mut c);
    assert!(gone.is_err(), "down drops p2p_boxes.refused");
    c.run_pending_migrations(MIGRATIONS).expect("redo 018");
}

#[tokio::test]
/// Migration `task_run_state` names how earlier task runs ended from their exit
/// code: 0 `exited`, another code `failed`, none `stopped`; a run still going
/// has none.
async fn migration_names_how_earlier_task_runs_ended() {
    use devlanes_core::LaneId;
    use diesel::{connection::SimpleConnection, migration::MigrationSource, prelude::*};
    use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};
    const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");
    let dir = tempfile::tempdir().expect("directory");
    let path = dir.path().join("tasks.db");
    let mut c = SqliteConnection::establish(path.to_str().expect("path")).expect("connection");
    c.applied_migrations().expect("ledger");
    let migrations = <_ as MigrationSource<diesel::sqlite::Sqlite>>::migrations(&MIGRATIONS)
        .expect("migrations");
    // Every migration before this one, by name, so a migration added ahead of
    // it does not leave the rows below on the wrong schema.
    let earlier: Vec<_> = migrations
        .into_iter()
        .take_while(|migration| !migration.name().to_string().ends_with("_task_run_state"))
        .collect();
    c.run_migrations(&earlier).expect("earlier migrations");
    let runs = [
        ("ok", Some(5_i64), Some(0)),
        ("bad", Some(5), Some(3)),
        ("killed", Some(5), None),
        ("going", None, None),
    ];
    // The rows need no lane: only the migration reads them.
    c.batch_execute("PRAGMA foreign_keys = OFF")
        .expect("connection settings");
    for (task, ended_at, exit_code) in runs {
        diesel::insert_into(schema::task_runs::table)
            .values((
                schema::task_runs::lane_id.eq(1_i64),
                schema::task_runs::task.eq(task),
                schema::task_runs::trigger.eq("manual"),
                schema::task_runs::started_at.eq(1_i64),
                schema::task_runs::ended_at.eq(ended_at),
                schema::task_runs::exit_code.eq(exit_code),
                schema::task_runs::actor_kind.eq("human"),
            ))
            .execute(&mut c)
            .expect("earlier run");
    }
    let store = Store::open(&path).await.expect("upgrade");
    let states: Vec<(String, Option<String>)> = store
        .last_task_runs(LaneId(1))
        .await
        .expect("runs")
        .into_iter()
        .map(|run| (run.task, run.state))
        .collect();
    let word = |task: &str, state: Option<&str>| (task.to_owned(), state.map(str::to_owned));
    assert_eq!(
        states,
        [
            word("bad", Some("failed")),
            word("going", None),
            word("killed", Some("stopped")),
            word("ok", Some("exited")),
        ]
    );
}

#[tokio::test]
/// A box keeps a client's pairings side by side, the newest `keep` of them,
/// and drops the oldest beyond that; a connection updates the name and last
/// seen time of the pairing it used, and deleting a client removes all of
/// its pairings. A client keeps one token per box, replaced when it pairs
/// again. A reset removes both.
async fn pairings_and_tokens_round_trip() {
    use devlanes_state::RemotePairing;
    let store = Store::open(":memory:").await.expect("store");
    let pairing = |client: &str, hash: &str, at: i64| RemotePairing {
        client_id: client.into(),
        name: "laptop".into(),
        token_sha256: hash.into(),
        paired_at: at,
        last_seen: Some(at),
    };
    let add = |pairing: RemotePairing| store.add_remote_pairing(pairing, 2);
    assert!(
        add(pairing("dl_cid_a", "one", 1))
            .await
            .expect("pair")
            .is_empty()
    );
    assert!(
        add(pairing("dl_cid_a", "two", 2))
            .await
            .expect("second")
            .is_empty()
    );
    assert!(
        add(pairing("dl_cid_b", "other", 2))
            .await
            .expect("other")
            .is_empty()
    );
    let dropped = add(pairing("dl_cid_a", "three", 3)).await.expect("third");
    assert_eq!(dropped, [pairing("dl_cid_a", "one", 1)], "the oldest goes");
    let hashes = |pairings: Vec<RemotePairing>| -> Vec<String> {
        pairings.into_iter().map(|p| p.token_sha256).collect()
    };
    assert_eq!(
        hashes(
            store
                .remote_pairings_of("dl_cid_a".into())
                .await
                .expect("of a")
        ),
        ["three", "two"]
    );
    assert!(
        store
            .touch_remote_pairing("two".into(), "desk".into(), 9)
            .await
            .expect("touch")
    );
    assert!(
        !store
            .touch_remote_pairing("one".into(), "x".into(), 9)
            .await
            .expect("touch a dropped pairing")
    );
    let touched = store
        .remote_pairings_of("dl_cid_a".into())
        .await
        .expect("of a")
        .into_iter()
        .find(|p| p.token_sha256 == "two")
        .expect("two");
    assert_eq!(
        (touched.name.as_str(), touched.last_seen, touched.paired_at),
        ("desk", Some(9), 2)
    );
    assert_eq!(
        store
            .delete_remote_pairings(vec!["dl_cid_a".into(), "dl_cid_c".into()])
            .await
            .expect("delete"),
        2
    );
    assert_eq!(
        hashes(store.remote_pairings().await.expect("all")),
        ["other"],
        "another client keeps its pairing"
    );

    store
        .set_remote_token("box".into(), "dl_rt_1".into(), 1)
        .await
        .expect("token");
    store
        .set_remote_token("box".into(), "dl_rt_2".into(), 2)
        .await
        .expect("token again");
    assert_eq!(
        store
            .remote_token("box".into())
            .await
            .expect("get")
            .as_deref(),
        Some("dl_rt_2")
    );
    add(pairing("dl_cid_a", "four", 4)).await.expect("pair");
    store.reset().await.expect("reset");
    assert_eq!(store.remote_token("box".into()).await.expect("get"), None);
    assert!(store.remote_pairings().await.expect("list").is_empty());
}

#[tokio::test]
/// A lane keeps one choice, replaced by the next. Deleting by lane can be
/// limited to the box it names, deleting by box leaves other boxes' choices,
/// and a reset removes them all.
async fn lane_choices_replace_and_delete_by_lane_or_box() {
    use devlanes_state::RemoteLaneChoice;
    let store = Store::open(":memory:").await.expect("store");
    let choice = |lane: &str, host: &str, at: i64| RemoteLaneChoice {
        lane: lane.into(),
        host: host.into(),
        chosen_at: at,
    };
    let set = |c: RemoteLaneChoice| store.set_remote_lane_choice(c);
    set(choice("acme@0", "fork-a", 1)).await.expect("choose");
    set(choice("acme@0", "fork-b", 2)).await.expect("replace");
    set(choice("acme@1", "fork-a", 3))
        .await
        .expect("second lane");
    set(choice("shop@0", "fork-b", 4))
        .await
        .expect("third lane");
    assert!(set(choice("", "fork-a", 5)).await.is_err(), "empty lane");
    assert_eq!(
        store.remote_lane_choices().await.expect("list"),
        [
            choice("acme@0", "fork-b", 2),
            choice("acme@1", "fork-a", 3),
            choice("shop@0", "fork-b", 4),
        ]
    );
    assert!(
        !store
            .delete_remote_lane_choice("acme@0".into(), Some("fork-a".into()))
            .await
            .expect("delete another box's"),
        "acme@0 names fork-b"
    );
    assert!(
        store
            .delete_remote_lane_choice("acme@0".into(), None)
            .await
            .expect("delete by lane")
    );
    assert_eq!(
        store
            .delete_remote_lane_choices_of("fork-b".into())
            .await
            .expect("delete by box"),
        1
    );
    assert_eq!(
        store.remote_lane_choices().await.expect("list"),
        [choice("acme@1", "fork-a", 3)]
    );
    store.reset().await.expect("reset");
    assert!(store.remote_lane_choices().await.expect("list").is_empty());
}

#[tokio::test]
/// Replacement writes clear nullable fields and history records preserve every value.
async fn all_lifecycle_write_models_round_trip_and_replace() {
    use devlanes_state::{LogSegmentInput, RunSummaryRow};
    let store = Store::open(":memory:").await.expect("store");
    let p = project(&store, "acme").await;
    let lane = lane(&store, p.id, 0).await;
    let run = store
        .record_unit_run(UnitRunInput {
            lane_id: lane.id,
            unit: "web".into(),
            process: ProcessIdentity {
                pid: 10,
                sid: 10,
                start_time: u64::MAX,
            },
            actor: human(),
            log_path: Some("web.log".into()),
            boot_id: None,
        })
        .await
        .expect("run");
    let mut segment = LogSegmentInput {
        unit_run_id: run.id,
        first_seq: 4,
        last_seq: 50,
        min_ts_ms: 100,
        max_ts_ms: 200,
        path: "segment.log".into(),
        compressed: true,
        bytes: 1234,
    };
    store
        .record_log_segment(segment.clone())
        .await
        .expect("segment");
    assert_eq!(
        store.log_segments(run.id).await.expect("segments"),
        [segment.clone()]
    );
    segment.last_seq = 70;
    segment.compressed = false;
    store
        .record_log_segment(segment.clone())
        .await
        .expect("replace segment");
    assert_eq!(
        store.log_segments(run.id).await.expect("segments"),
        [segment]
    );
    let mut summary = RunSummaryRow {
        unit_run_id: run.id,
        series: "web".into(),
        started_ms: 10,
        ended_ms: 500,
        samples: 600,
        mem_p50: 10,
        mem_p95: 20,
        mem_peak: 30,
        cpu_p50: 1.0,
        cpu_p95: 2.0,
        cpu_peak: 3.0,
        rss_peak: 40,
    };
    store
        .record_run_summary(summary.clone())
        .await
        .expect("summary");
    assert_eq!(
        store
            .run_summaries("web".into(), 10)
            .await
            .expect("summaries"),
        [summary.clone()]
    );
    summary.mem_peak = 99;
    store
        .record_run_summary(summary.clone())
        .await
        .expect("replace summary");
    assert_eq!(
        store
            .run_summaries("web".into(), 10)
            .await
            .expect("summaries"),
        [summary]
    );
    let mut row = RollupRow {
        series: "web".into(),
        minute_ms: 60000,
        samples: 60,
        cpu_min: 1.0,
        cpu_avg: 2.0,
        cpu_max: 3.0,
        mem_min: 10,
        mem_avg: 20,
        mem_max: 30,
        rss_max: 40,
    };
    store
        .insert_rollups(vec![row.clone()])
        .await
        .expect("metrics");
    row.samples = u32::MAX;
    row.mem_max = u64::MAX;
    store
        .insert_rollups(vec![row.clone()])
        .await
        .expect("replace metrics");
    row.mem_max = i64::MAX as u64;
    assert_eq!(
        store.rollups("web".into(), 60000).await.expect("metrics"),
        [row]
    );
    assert!(
        store
            .rollups("web".into(), 60001)
            .await
            .expect("cutoff")
            .is_empty()
    );
    store
        .insert_rollups(Vec::new())
        .await
        .expect("empty insert");
    store
        .record_setup(
            lane.id,
            "database".into(),
            Some("old".into()),
            Some("hash".into()),
        )
        .await
        .expect("setup");
    store
        .record_setup(lane.id, "database".into(), None, None)
        .await
        .expect("replace setup");
    let replaced = &store.setup_records(lane.id).await.expect("setup")[0];
    assert_eq!(
        (&replaced.container_started_at, &replaced.spec_hash),
        (&None, &None)
    );
    assert_eq!(
        store.clear_setup(lane.id, None).await.expect("clear all"),
        1
    );
    let mut host = RemoteHost {
        name: "box".into(),
        transport: "ssh".into(),
        address: "example.invalid".into(),
        daemon_version: Some("0.1.0".into()),
        last_connected: Some(123),
        wanted: true,
    };
    store.upsert_remote_host(host.clone()).await.expect("host");
    host.daemon_version = None;
    host.last_connected = None;
    store
        .upsert_remote_host(host.clone())
        .await
        .expect("replace host");
    assert_eq!(store.remote_hosts().await.expect("hosts"), [host.clone()]);
    assert!(
        store
            .set_remote_host_wanted("box".into(), false)
            .await
            .expect("disconnect")
    );
    host.wanted = false;
    assert_eq!(store.remote_hosts().await.expect("hosts"), [host]);
    assert!(
        !store
            .set_remote_host_wanted("unknown".into(), true)
            .await
            .expect("unknown host"),
        "no row for an unknown host"
    );
    assert!(matches!(
        store.reset().await,
        Err(Error::ActiveRuns { units: 1, .. })
    ));
    assert_eq!(
        store.active_unit_runs().await.expect("units"),
        std::slice::from_ref(&run),
        "a refused reset keeps the identity of a possibly running process"
    );
    store
        .finish_unit_run(
            run.id,
            ExitOutcome {
                code: None,
                signal: Some(15),
            },
            None,
        )
        .await
        .expect("finish");
    store.reset().await.expect("reset");
    assert!(store.active_unit_runs().await.expect("units").is_empty());
    assert!(store.unit_runs(lane.id, 10).await.expect("runs").is_empty());
    assert!(
        store
            .log_segments(run.id)
            .await
            .expect("segments")
            .is_empty()
    );
    assert!(
        store
            .run_summaries("web".into(), 10)
            .await
            .expect("summaries")
            .is_empty()
    );
    assert!(
        store
            .rollups("web".into(), 0)
            .await
            .expect("metrics")
            .is_empty()
    );
}

/// A human actor.
fn human() -> Actor {
    Actor {
        kind: ActorKind::Human,
        agent_id: None,
        session_id: None,
    }
}

#[tokio::test]
/// Setup entries keep their container timestamp and spec hash; `lane.create`
/// succeeds once, and its marker keeps the hash of the last successful run.
async fn setup_and_task_history() {
    use devlanes_state::{ProjectConfigPath, TaskCompletion};
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path().join("state.db"))
        .await
        .expect("store");
    assert_eq!(
        store.schema_version().await.expect("version"),
        SCHEMA_VERSION
    );
    let project = project(&store, "demo").await;
    store
        .set_project_config(project.id, "apps/web".into(), "devlanes.prod.yaml".into())
        .await
        .expect("config");
    assert_eq!(
        store.project_configs().await.expect("configs"),
        [ProjectConfigPath {
            project: project.id,
            dir: "apps/web".into(),
            file: "devlanes.prod.yaml".into(),
        }]
    );
    assert!(matches!(
        store
            .set_project_config(project.id, "apps/web".into(), String::new())
            .await,
        Err(Error::Invalid(_))
    ));
    let lane = lane(&store, project.id, 1).await;
    store
        .record_setup(
            lane.id,
            "vhost".into(),
            Some("2026-10-21T10:00:00Z".into()),
            Some("vhost-1".into()),
        )
        .await
        .expect("setup");
    store
        .record_setup(lane.id, "database".into(), None, None)
        .await
        .expect("setup");
    let records = store.setup_records(lane.id).await.expect("records");
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[1].container_started_at.as_deref(),
        Some("2026-10-21T10:00:00Z")
    );
    assert_eq!(records[1].spec_hash.as_deref(), Some("vhost-1"));
    assert_eq!(records[0].spec_hash, None);
    store
        .record_setup(lane.id, "vhost".into(), None, Some("vhost-2".into()))
        .await
        .expect("edited setup");
    assert_eq!(
        store.setup_records(lane.id).await.expect("records")[1]
            .spec_hash
            .as_deref(),
        Some("vhost-2")
    );
    assert_eq!(
        store
            .clear_setup(lane.id, Some("database".into()))
            .await
            .expect("clear"),
        1
    );

    let completion = async |store: &Store| {
        store
            .task_completion(lane.id, "seed".into())
            .await
            .expect("query")
    };
    let seed = async |store: &Store| {
        store
            .start_task_run(TaskRunInput {
                lane_id: lane.id,
                task: "seed".into(),
                trigger: "lane.create".into(),
                actor: human(),
            })
            .await
            .expect("start")
    };
    assert_eq!(completion(&store).await, None);
    let failed = seed(&store).await;
    store
        .finish_task_run(failed.id, Some(1), "failed".into(), Some("seed-1".into()))
        .await
        .expect("finish");
    assert_eq!(completion(&store).await, None, "a failure leaves no marker");
    let ok = seed(&store).await;
    store
        .finish_task_run(ok.id, Some(0), "exited".into(), Some("seed-1".into()))
        .await
        .expect("finish");
    store
        .finish_task_run(ok.id, Some(9), "failed".into(), Some("other".into()))
        .await
        .expect("idempotent");
    let first = completion(&store).await.expect("marker");
    assert_eq!(first.spec_hash.as_deref(), Some("seed-1"));
    let runs = store.task_runs(lane.id, 10).await.expect("runs");
    assert_eq!(
        (runs[0].exit_code, runs[0].state.as_deref()),
        (Some(0), Some("exited")),
        "a second finish changes nothing"
    );
    // An edited task that runs again replaces the marker's hash.
    let edited = seed(&store).await;
    store
        .finish_task_run(edited.id, Some(0), "exited".into(), Some("seed-2".into()))
        .await
        .expect("finish edited");
    let second = completion(&store).await.expect("marker");
    assert_eq!(second.spec_hash.as_deref(), Some("seed-2"));
    assert!(second.succeeded_at >= first.succeeded_at);
    let unhashed = seed(&store).await;
    store
        .finish_task_run(unhashed.id, Some(0), "exited".into(), None)
        .await
        .expect("finish unhashed");
    assert!(matches!(
        completion(&store).await,
        Some(TaskCompletion {
            spec_hash: None,
            ..
        })
    ));
    // A run stopped by request whose process exited 0 on the signal did not succeed.
    let stopped = seed(&store).await;
    store
        .finish_task_run(stopped.id, Some(0), "stopped".into(), Some("seed-3".into()))
        .await
        .expect("finish stopped");
    assert_eq!(
        completion(&store).await.and_then(|marker| marker.spec_hash),
        None,
        "the marker keeps the last success"
    );

    // A clean refused for an unfinished task changes nothing.
    let pending = store
        .start_task_run(TaskRunInput {
            lane_id: lane.id,
            task: "migrate".into(),
            trigger: "manual".into(),
            actor: human(),
        })
        .await
        .expect("start");
    assert!(matches!(
        store.clean_lane(crate::clean(&lane)).await,
        Err(Error::ActiveRuns { units: 0, tasks: 1 })
    ));
    assert_eq!(
        store.setup_records(lane.id).await.expect("records").len(),
        1
    );
    assert!(completion(&store).await.is_some());
    // A restarted daemon cannot finish a task it did not start.
    assert_eq!(
        store
            .abandon_task_runs("stopped".into())
            .await
            .expect("abandon"),
        1
    );
    let abandoned = store.task_runs(lane.id, 1).await.expect("runs");
    assert_eq!(abandoned[0].id, pending.id);
    assert!(abandoned[0].ended_at.is_some() && abandoned[0].exit_code.is_none());
    assert_eq!(
        store
            .abandon_task_runs("stopped".into())
            .await
            .expect("abandon"),
        0
    );

    store.clean_lane(crate::clean(&lane)).await.expect("clean");
    assert!(
        store
            .setup_records(lane.id)
            .await
            .expect("records")
            .is_empty()
    );
    assert_eq!(completion(&store).await, None);
    assert!(store.task_runs(lane.id, 10).await.expect("runs").is_empty());
}

#[tokio::test]
/// Rollups, summaries and remote hosts round-trip; retention keeps unfinished runs.
async fn history_retention_and_reset() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path().join("state.db"))
        .await
        .expect("store");
    let project = project(&store, "demo").await;
    let lane = lane(&store, project.id, 0).await;
    let run = store
        .record_unit_run(UnitRunInput {
            lane_id: lane.id,
            unit: "web".into(),
            process: ProcessIdentity {
                pid: 10,
                sid: 10,
                start_time: 1,
            },
            actor: human(),
            log_path: None,
            boot_id: None,
        })
        .await
        .expect("run");
    let row = RollupRow {
        series: "unit:1:1:web".into(),
        minute_ms: 60_000,
        samples: 60,
        cpu_min: 1.0,
        cpu_avg: 2.0,
        cpu_max: 3.0,
        mem_min: 10,
        mem_avg: 20,
        mem_max: 30,
        rss_max: 40,
    };
    store
        .insert_rollups(vec![row.clone()])
        .await
        .expect("rollups");
    assert_eq!(
        store.rollups(row.series.clone(), 0).await.expect("query"),
        [row]
    );
    store
        .upsert_remote_host(RemoteHost {
            name: "box".into(),
            transport: "ssh".into(),
            address: "box.example".into(),
            daemon_version: Some("0.1.0".into()),
            last_connected: Some(1),
            wanted: true,
        })
        .await
        .expect("host");
    assert_eq!(store.remote_hosts().await.expect("hosts").len(), 1);

    let expire_all = devlanes_state::RetentionPolicy {
        run_history: std::time::Duration::ZERO,
        metrics: std::time::Duration::ZERO,
        ..Default::default()
    };
    let pruned = store
        .prune_at(expire_all.clone(), 120_000)
        .await
        .expect("prune");
    assert_eq!(
        (pruned.unit_runs, pruned.metric_rollups),
        (0, 1),
        "unfinished runs stay"
    );
    assert!(matches!(
        store.reset().await,
        Err(Error::ActiveRuns { units: 1, tasks: 0 })
    ));
    store
        .finish_unit_run(
            run.id,
            ExitOutcome {
                code: Some(0),
                signal: None,
            },
            None,
        )
        .await
        .expect("finish");
    let finished = store.unit_runs(lane.id, 1).await.expect("runs")[0].clone();
    assert_eq!(
        store
            .prune_at(expire_all, finished.ended_at.expect("ended") + 1)
            .await
            .expect("prune")
            .unit_runs,
        1
    );

    store.reset().await.expect("reset");
    assert!(store.projects().await.expect("projects").is_empty());
    assert!(store.remote_hosts().await.expect("hosts").is_empty());
    assert!(
        !store
            .prune(devlanes_state::RetentionPolicy::default())
            .await
            .expect("periodic prune")
            .budget_exceeded
    );
}

#[tokio::test]
/// Startup peaks come back newest first, are capped per series and age out
/// with metrics retention.
async fn startup_peaks_are_capped_and_pruned() {
    use devlanes_state::{RetentionPolicy, STARTUP_PEAKS_PER_SERIES, StartupPeak};
    let store = Store::open(":memory:").await.expect("store");
    let peak = |series: &str, recorded_ms: u64, peak_bytes: u64| StartupPeak {
        series: series.into(),
        recorded_ms,
        peak_bytes,
        duration_ms: 1_500,
    };
    for index in 0..15_u64 {
        store
            .record_startup_peak(peak("unit:1:1:web", 1_000 + index, index << 20))
            .await
            .expect("record");
    }
    store
        .record_startup_peak(peak("unit:1:1:api", 1_000, 7))
        .await
        .expect("other series");
    let web = store
        .startup_peaks("unit:1:1:web".into(), 100)
        .await
        .expect("peaks");
    assert_eq!(web.len(), STARTUP_PEAKS_PER_SERIES);
    assert_eq!(web[0], peak("unit:1:1:web", 1_014, 14 << 20));
    assert_eq!(web.last().map(|p| p.recorded_ms), Some(1_005));
    assert_eq!(
        store
            .startup_peaks("unit:1:1:api".into(), 5)
            .await
            .expect("api")
            .len(),
        1
    );
    let policy = RetentionPolicy::default();
    let later = i64::try_from(policy.metrics.as_millis()).expect("millis") + 1_010;
    store.prune_at(policy, later).await.expect("prune");
    let left = store
        .startup_peaks("unit:1:1:web".into(), 100)
        .await
        .expect("after prune");
    assert_eq!(
        left.iter().map(|p| p.recorded_ms).collect::<Vec<_>>(),
        [1_014, 1_013, 1_012, 1_011, 1_010]
    );
}
