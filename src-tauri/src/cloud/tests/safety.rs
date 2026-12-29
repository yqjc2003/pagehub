use super::*;
use crate::sync_batch::tests::{accept, automatic};
use crate::sync_delta::tests::open;
use rusqlite::Connection;

const DB: &str = "/app/pagehub/pagehub.db";
const CLOCK: &str = "/app/pagehub/pagehub.sync.json";

async fn fixture() -> (Files, Config, tokio::task::JoinHandle<()>) {
    let files = Files::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config {
        url: format!("http://{}/", listener.local_addr().unwrap()),
        mode: "bidirectional".into(),
        username: "u".into(),
        password: "p".into(),
        allow_invalid_cert: false,
    };
    let router = Router::new().fallback(any(dav)).with_state(files.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (files, config, server)
}

async fn sync(root: &Path, config: &Config, plan: &mut SyncPlan) -> Outcome {
    crate::webdav::sync_location(root, config.clone(), plan, || Ok(open(root)), |_| Ok(())).await
}

fn seed(dir: &Path, title: &str, time: i64) -> Connection {
    let db = open(dir);
    db.execute("INSERT INTO items(title) VALUES(?1)", [title])
        .unwrap();
    db.execute("UPDATE sync_clock SET updated_ms=?1", [time])
        .unwrap();
    db
}

fn titles(db: &Connection) -> String {
    db.query_row(
        "SELECT group_concat(title) FROM (SELECT title FROM items ORDER BY title)",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn replica_replaces_a_newer_or_same_time_remote_and_keeps_the_local_library() {
    tauri::async_runtime::block_on(async {
        for time in [100, 200] {
            let (files, mut config, server) = fixture().await;
            let a = tempfile::tempdir().unwrap();
            let b = tempfile::tempdir().unwrap();
            seed(a.path(), "remote", time);
            sync(a.path(), &config, &mut SyncPlan::default()).await.unwrap();
            let old = files.lock().unwrap()[DB].clone();
            let db = seed(b.path(), "primary", 100);
            let state = crate::sync_delta::fingerprint(&db).unwrap();
            config.mode = "push".into();
            let mut plan = SyncPlan {
                replica_state: Some(state.clone()),
                automatic: true,
                ..SyncPlan::replica(100)
            };
            assert_eq!(sync(b.path(), &config, &mut plan).await.unwrap().1, Some(100));
            assert_eq!(titles(&db), "primary");
            let remote = files.lock().unwrap();
            let record: serde_json::Value = serde_json::from_slice(&remote[CLOCK]).unwrap();
            assert_eq!(record["updated_ms"], 100);
            assert_eq!(record["state_sha256"], state);
            assert_eq!(record["database_sha256"], crate::sync_delta::hash(&remote[DB]));
            let archive = fs::read_dir(b.path().join("backups")).unwrap().next().unwrap().unwrap();
            assert_eq!(fs::read(archive.path()).unwrap(), old);
            server.abort();
        }
    });
}

#[test]
fn parallel_webdav_edits_only_acknowledge_one_writer() {
    tauri::async_runtime::block_on(async {
        let (files, config, server) = fixture().await;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let first = seed(a.path(), "start", 100);
        sync(a.path(), &config, &mut SyncPlan::default())
            .await
            .unwrap();
        sync(b.path(), &config, &mut SyncPlan::default())
            .await
            .unwrap();
        let second = open(b.path());
        accept(&first, a.path());
        accept(&second, b.path());
        first
            .execute_batch("UPDATE items SET title='left'")
            .unwrap();
        second
            .execute_batch("UPDATE items SET title='right'")
            .unwrap();
        let mut left = automatic(&first, a.path(), 100);
        let mut right = automatic(&second, b.path(), 100);
        let (x, y) = futures_util::future::join(
            sync(a.path(), &config, &mut left),
            sync(b.path(), &config, &mut right),
        )
        .await;
        let won = |r: Outcome| matches!(r, Ok((_, Some(_))));
        let winner = won(x);
        assert_ne!(winner, won(y));
        let record: serde_json::Value =
            serde_json::from_slice(&files.lock().unwrap()[CLOCK]).unwrap();
        assert_eq!(
            crate::sync_pair::state(&record),
            if winner {
                left.accepted.as_deref()
            } else {
                right.accepted.as_deref()
            }
        );
        server.abort();
    });
}

#[test]
fn replaced_checkpoint_at_the_base_time_blocks_delta_and_full_upload() {
    tauri::async_runtime::block_on(async {
        let (files, config, server) = fixture().await;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let db = seed(a.path(), "base", 100);
        let mut first = SyncPlan::default();
        sync(a.path(), &config, &mut first).await.unwrap();
        let base = accept(&db, a.path());
        files.lock().unwrap().clear();
        seed(b.path(), "other", 100);
        sync(b.path(), &config, &mut SyncPlan::default())
            .await
            .unwrap();
        let prior = files.lock().unwrap().clone();
        db.execute_batch("UPDATE items SET liked=1").unwrap();
        let mut next = automatic(&db, a.path(), base);
        next.base_state = first.accepted;
        let result = sync(a.path(), &config, &mut next).await.unwrap();
        assert_eq!(result.1, None);
        assert!(next.conflict.is_some());
        assert_eq!(*files.lock().unwrap(), prior);
        server.abort();
    });
}

#[test]
fn same_millisecond_requires_matching_content_and_a_fresh_choice() {
    use crate::sync_decision::Resolution;
    tauri::async_runtime::block_on(async {
        let (files, config, server) = fixture().await;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        seed(a.path(), "only A", 100);
        let db = seed(b.path(), "only B", 100);
        sync(a.path(), &config, &mut SyncPlan::default())
            .await
            .unwrap();
        let prior = files.lock().unwrap().clone();
        let mut plan = SyncPlan::default();
        assert_eq!(sync(b.path(), &config, &mut plan).await.unwrap().1, None);
        let versions = plan.conflict.unwrap();
        let choice = || SyncPlan {
            resolution: Some(Resolution {
                id: "main".into(),
                versions,
                keep_local: false,
            }),
            ..Default::default()
        };
        db.execute_batch("UPDATE items SET title='edited'; UPDATE sync_clock SET updated_ms=100")
            .unwrap();
        assert!(sync(b.path(), &config, &mut choice()).await.is_err());
        assert_eq!(titles(&db), "edited");
        assert_eq!(*files.lock().unwrap(), prior);
        db.execute_batch("UPDATE items SET title='only B'; UPDATE sync_clock SET updated_ms=100")
            .unwrap();
        sync(b.path(), &config, &mut choice()).await.unwrap();
        assert_eq!(titles(&db), "only A");
        assert_eq!(
            sync(b.path(), &config, &mut SyncPlan::default())
                .await
                .unwrap()
                .1,
            Some(100)
        );
        server.abort();
    });
}

#[test]
fn interrupted_initial_upload_only_resumes_the_reserved_snapshot() {
    tauri::async_runtime::block_on(async {
        let (files, config, server) = fixture().await;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let first = seed(a.path(), "original", 100);
        seed(b.path(), "different", 100);
        let snapshot = a.path().join("initial.db");
        crate::local_backup::snapshot(&first, &snapshot).unwrap();
        let initial = crate::sync_pair::initial(100, &fs::read(snapshot).unwrap());
        files
            .lock()
            .unwrap()
            .insert(CLOCK.into(), initial.to_string().into());
        assert!(sync(b.path(), &config, &mut SyncPlan::default())
            .await
            .is_err());
        assert!(!files.lock().unwrap().contains_key(DB));
        sync(a.path(), &config, &mut SyncPlan::default())
            .await
            .unwrap();
        let remote = files.lock().unwrap();
        let record: serde_json::Value = serde_json::from_slice(&remote[CLOCK]).unwrap();
        assert!(record.get("initializing").is_none());
        assert_eq!(record["database_sha256"], initial["database_sha256"]);
        assert_eq!(
            record["database_sha256"],
            crate::sync_delta::hash(&remote[DB])
        );
        server.abort();
    });
}

#[test]
fn concurrent_commit_after_safety_backup_cancels_restore() {
    tauri::async_runtime::block_on(async {
        let (_, config, server) = fixture().await;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        seed(a.path(), "remote", 200);
        sync(a.path(), &config, &mut SyncPlan::default())
            .await
            .unwrap();
        let local = seed(b.path(), "base", 100);
        let before = b.path().join("safety.db");
        let mut thread = None;
        let result = crate::webdav::sync_location(
            b.path(),
            config,
            &mut SyncPlan {
                base: Some(100),
                ..Default::default()
            },
            || Ok(open(b.path())),
            |upload| {
                assert!(upload.is_none());
                crate::local_backup::snapshot(&local, &before)?;
                let writer = open(b.path());
                writer
                    .execute_batch("BEGIN IMMEDIATE; INSERT INTO items(title) VALUES('new local');")
                    .unwrap();
                thread = Some(std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(350));
                    writer.execute_batch("COMMIT").unwrap();
                }));
                Ok(())
            },
        )
        .await;
        thread.unwrap().join().unwrap();
        assert_eq!(result.unwrap_err(), LOCAL_CHANGED);
        assert_eq!(titles(&local), "base,new local");
        assert_eq!(titles(&Connection::open(before).unwrap()), "base");
        server.abort();
    });
}

#[test]
fn mismatched_digest_or_unrelated_pending_hash_never_restores() {
    tauri::async_runtime::block_on(async {
        let (files, config, server) = fixture().await;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        seed(a.path(), "original", 200);
        sync(a.path(), &config, &mut SyncPlan::default())
            .await
            .unwrap();
        let mut bytes = files.lock().unwrap()[DB].to_vec();
        let pos = bytes.windows(8).position(|p| p == b"original").unwrap();
        bytes[pos..pos + 8].copy_from_slice(b"modified");
        files
            .lock()
            .unwrap()
            .insert(DB.into(), bytes.clone().into());
        let local = seed(b.path(), "trusted", 100);
        let mut plan = SyncPlan {
            base: Some(100),
            ..Default::default()
        };
        let record: serde_json::Value =
            serde_json::from_slice(&files.lock().unwrap()[CLOCK]).unwrap();
        for pending in [None, Some(crate::sync_delta::hash(b"another file"))] {
            if let Some(hash) = pending {
                let seal = crate::sync_batch::Batch::seal(&record, &hash);
                files
                    .lock()
                    .unwrap()
                    .insert(CLOCK.into(), seal.to_string().into());
            }
            let prior = files.lock().unwrap().clone();
            assert_eq!(
                sync(b.path(), &config, &mut plan).await.unwrap_err(),
                crate::sync_pair::INVALID
            );
            assert_eq!(titles(&local), "trusted");
            assert_eq!(*files.lock().unwrap(), prior);
        }
        let seal = crate::sync_batch::Batch::seal(&record, &crate::sync_delta::hash(&bytes));
        files
            .lock()
            .unwrap()
            .insert(CLOCK.into(), seal.to_string().into());
        sync(b.path(), &config, &mut plan).await.unwrap();
        assert_eq!(titles(&local), "modified");
        server.abort();
    });
}

#[test]
fn missing_record_blocks_stale_writer_and_preserves_acknowledged_edits() {
    tauri::async_runtime::block_on(async {
        let (files, config, server) = fixture().await;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let first = seed(a.path(), "base", 100);
        sync(a.path(), &config, &mut SyncPlan::default())
            .await
            .unwrap();
        let base = accept(&first, a.path());
        sync(b.path(), &config, &mut SyncPlan::default())
            .await
            .unwrap();
        let second = open(b.path());
        accept(&second, b.path());
        first
            .execute_batch("INSERT INTO items(title) VALUES('added A')")
            .unwrap();
        sync(a.path(), &config, &mut automatic(&first, a.path(), base))
            .await
            .unwrap();
        let newer = accept(&first, a.path());
        let record = files.lock().unwrap().remove(CLOCK).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&record).unwrap()["version"],
            3
        );
        second
            .execute_batch("INSERT INTO items(title) VALUES('added B')")
            .unwrap();
        second
            .execute("UPDATE sync_clock SET updated_ms=?1", [newer + 100])
            .unwrap();
        let prior = files.lock().unwrap().clone();
        for mut plan in [
            automatic(&second, b.path(), base),
            SyncPlan::default(),
            SyncPlan::replica(newer + 100),
        ] {
            assert_eq!(
                sync(b.path(), &config, &mut plan).await.unwrap_err(),
                crate::sync_pair::MISSING
            );
        }
        assert!(
            sync(a.path(), &config, &mut automatic(&first, a.path(), newer))
                .await
                .is_err()
        );
        assert_eq!(titles(&first), "added A,base");
        assert_eq!(titles(&second), "added B,base");
        assert_eq!(*files.lock().unwrap(), prior);
        files.lock().unwrap().clear();
        assert!(
            sync(b.path(), &config, &mut automatic(&second, b.path(), base))
                .await
                .is_err()
        );
        assert!(files.lock().unwrap().is_empty());
        files.lock().unwrap().insert(CLOCK.into(), record);
        assert!(sync(b.path(), &config, &mut SyncPlan::default())
            .await
            .is_err());
        assert!(!files.lock().unwrap().contains_key(DB));
        server.abort();
    });
}
