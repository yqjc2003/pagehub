use super::*;
use axum::{
    extract::State,
    http::{HeaderMap, Method, Uri},
    response::{IntoResponse, Response},
    routing::any,
    Json, Router,
};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Remote {
    base: String,
    files: HashMap<String, Vec<u8>>,
    fail_clock: bool,
    fail_after_db: bool,
    fail_archive: bool,
    archive_conflicts: usize,
    archive_hidden_reads: usize,
    corrupt_archive: bool,
    archive_puts: usize,
    archive_reads: usize,
    db_reads: usize,
    fail_delta: bool,
    conflict: bool,
    uploads: usize,
    pending: Vec<u8>,
}
impl Remote {
    fn item(&self, name: &str) -> Value {
        let data = &self.files[name];
        json!({"id":name,"size":data.len(),"eTag":format!("\"{:?}\"",ring::digest::digest(&ring::digest::SHA256,data))})
    }
}
type Shared = Arc<Mutex<Remote>>;
async fn graph(
    State(state): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut remote = state.lock().unwrap();
    let path = uri.path();
    if let Some(name) = path.strip_prefix("/session/") {
        assert!(!headers.contains_key("authorization"));
        assert_eq!(method, Method::PUT);
        let range = headers["content-range"].to_str().unwrap();
        let total = range.split_once('/').unwrap().1.parse::<usize>().unwrap();
        let start = remote.pending.len();
        let end = start + body.len();
        assert_eq!(
            headers["content-range"],
            format!("bytes {start}-{}/{total}", end - 1)
        );
        if (name.starts_with("pagehub.delta-") && remote.fail_delta)
            || (name == CLOCK && remote.fail_clock)
            || (name.starts_with("pagehub_") && remote.fail_archive)
        {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        remote.pending.extend_from_slice(&body);
        if end < total {
            assert_eq!(body.len(), CHUNK);
            return StatusCode::ACCEPTED.into_response();
        }
        let data = std::mem::take(&mut remote.pending);
        remote.files.insert(name.into(), data);
        if name == DB && remote.fail_after_db {
            remote.fail_clock = true;
        }
        remote.uploads += 1;
        return Json(remote.item(name)).into_response();
    }
    assert_eq!(headers["authorization"], "Bearer fake");
    if let Some(name) = path
        .strip_prefix("/items/root:/")
        .and_then(|s| s.strip_suffix(":/content"))
    {
        if name == WRITER {
            if remote.files.contains_key(name) {
                return StatusCode::CONFLICT.into_response();
            }
            remote.files.insert(name.into(), body.to_vec());
            return Json(remote.item(name)).into_response();
        }
        assert!(name.starts_with("pagehub_"));
        assert_eq!(method, Method::PUT);
        assert_eq!(uri.query(), Some("@microsoft.graph.conflictBehavior=fail"));
        assert_eq!(headers["content-type"], "application/octet-stream");
        remote.archive_puts += 1;
        if remote.fail_archive {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        if remote.archive_conflicts > 0 {
            remote.archive_conflicts -= 1;
            return StatusCode::CONFLICT.into_response();
        }
        assert!(!remote.files.contains_key(name));
        let mut data = body.to_vec();
        if remote.corrupt_archive {
            data[0] ^= 1;
        }
        remote.files.insert(name.into(), data);
        remote.uploads += 1;
        let mut receipt = remote.item(name);
        receipt["eTag"] = json!("initial-upload-tag");
        return (StatusCode::CREATED, Json(receipt)).into_response();
    }
    if method == Method::POST && path == "/items/root/children" {
        remote.files.insert("assets".into(), vec![]);
        return Json(remote.item("assets")).into_response();
    }
    if method == Method::GET && path == "/items/root/children" {
        let rows: Vec<_> = remote
            .files
            .keys()
            .map(|name| {
                let mut row = remote.item(name);
                row["name"] = json!(name);
                row["lastModifiedDateTime"] = json!("2001-02-03T12:00:00Z");
                row["file"] = json!({});
                row
            })
            .collect();
        return Json(json!({"value":rows})).into_response();
    }
    if method == Method::DELETE {
        let name = path.strip_prefix("/items/root:/").unwrap();
        assert!(
            name == WRITER
                || crate::sync_cleanup::delta(name).is_some()
                || crate::retention::archive_name(name).is_some()
        );
        assert_eq!(
            headers["if-match"].to_str().unwrap(),
            remote.item(name)["eTag"]
        );
        remote.files.remove(name);
        return StatusCode::NO_CONTENT.into_response();
    }
    if path == "/items/assets/children" {
        let values: Vec<_> = remote
            .files
            .iter()
            .filter_map(|(path, bytes)| Some((path.strip_prefix("assets/")?, bytes)))
            .filter(|(name, _)| image_store::valid_hash(name))
            .map(|(name, bytes)| json!({"name":name,"size":bytes.len()}))
            .collect();
        return Json(json!({"value":values})).into_response();
    }
    if let Some(name) = path
        .strip_prefix("/items/assets:/")
        .and_then(|s| s.strip_suffix(":/content"))
    {
        assert!(remote
            .files
            .insert(format!("assets/{name}"), body.to_vec())
            .is_none());
        return StatusCode::CREATED.into_response();
    }
    let path = path
        .strip_prefix("/items/root:/")
        .or_else(|| path.strip_prefix("/items/"))
        .unwrap();
    if let Some(name) = path.strip_suffix("/createUploadSession") {
        let name = name.trim_end_matches(':');
        let request: Value = serde_json::from_slice(&body).unwrap();
        if remote.files.contains_key(name) {
            assert_eq!(
                headers["if-match"].to_str().unwrap(),
                remote.item(name)["eTag"]
            );
            if remote.conflict {
                return StatusCode::PRECONDITION_FAILED.into_response();
            }
        } else {
            assert_eq!(request["item"]["@microsoft.graph.conflictBehavior"], "fail");
        }
        return Json(json!({"uploadUrl":format!("{}/session/{name}",remote.base)})).into_response();
    }
    if let Some(name) = path.strip_suffix("/content") {
        if name == DB {
            remote.db_reads += 1;
        }
        if name.starts_with("pagehub_") {
            remote.archive_reads += 1;
        }
        return remote.files[name].clone().into_response();
    }
    if !remote.pending.is_empty() && path.starts_with("pagehub_") {
        // An in-progress upload can reserve the name. It is not a competing edit.
        return StatusCode::CONFLICT.into_response();
    }
    if remote.files.contains_key(path) {
        if path.starts_with("pagehub_") && remote.archive_hidden_reads > 0 {
            remote.archive_hidden_reads -= 1;
            return StatusCode::NOT_FOUND.into_response();
        }
        return Json(remote.item(path)).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn fake_drive() -> (Drive, Shared, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::new(Mutex::new(Remote {
        base: base.clone(),
        ..Remote::default()
    }));
    let router = Router::new()
        .fallback(any(graph))
        .layer(axum::extract::DefaultBodyLimit::max(SINGLE_PUT))
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let drive = Drive {
        client: Client::builder().no_proxy().build().unwrap(),
        token: "fake".into(),
        base,
        root: "root".into(),
    };
    (drive, state, server)
}

#[test]
fn matching_bound_primary_does_not_download_or_restore_the_database() {
    tauri::async_runtime::block_on(async {
        let (drive,state,server)=fake_drive().await;
        let temp=tempfile::tempdir().unwrap();
        let dir=temp.path();
        let db=|| rusqlite::Connection::open(dir.join("live.db")).map_err(|e|e.to_string());
        crate::initialize_database(&db().unwrap()).unwrap();
        db().unwrap().execute_batch("INSERT INTO items(title) VALUES('local'); UPDATE sync_clock SET updated_ms=100;").unwrap();
        let mut first=SyncPlan::default();
        sync_location(&drive,dir,"bidirectional",&mut first,db,|_|Ok(()),|_|{}).await.unwrap();
        let confirmed=first.accepted.clone().unwrap();
        let before=state.lock().unwrap().db_reads;
        let mut check=SyncPlan { base:Some(100), base_state:Some(confirmed), automatic:true, ..Default::default() };
        let result=sync_location(&drive,dir,"bidirectional",&mut check,db,|_|panic!("no restore/upload when current"),|_|{}).await.unwrap();
        assert_eq!(result.1,Some(100));
        assert_eq!(state.lock().unwrap().db_reads,before);
        assert_eq!(crate::collection_clock(&db().unwrap()).unwrap(),100);
        server.abort();
    });
}
#[test]
fn large_archive_is_verified_after_the_last_chunk() {
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("previous.db");
        let size = SINGLE_PUT + 1;
        fs::write(&file, vec![7; size]).unwrap();
        drive.archive_database(100, &file).await.unwrap();
        let name = sync_decision::dated_archive_path(DB, 100, "").unwrap();
        let remote = state.lock().unwrap();
        assert_eq!(remote.archive_puts, 0);
        assert_eq!(remote.archive_reads, 1);
        assert_eq!(remote.files[&name].len(), size);
        server.abort();
    });
}

#[test]
fn sync_archives_multi_chunk_database_after_name_conflict_and_delayed_visibility() {
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let remote = dir.join("old.db");
        {
            let db = rusqlite::Connection::open(&remote).unwrap();
            crate::initialize_database(&db).unwrap();
            db.execute_batch(
                "INSERT INTO items(title,body) VALUES ('old',hex(zeroblob(2800000)));
                UPDATE sync_clock SET updated_ms=100;",
            )
            .unwrap();
        }
        let original = fs::read(&remote).unwrap();
        assert!(original.len() > CHUNK);
        {
            let mut cloud = state.lock().unwrap();
            cloud.files.insert(DB.into(), original.clone());
            let item: Item = serde_json::from_value(cloud.item(DB)).unwrap();
            cloud.files.insert(
                CLOCK.into(),
                clock(&item, 100, &original).to_string().into_bytes(),
            );
            cloud.archive_conflicts = 1;
            cloud.archive_hidden_reads = 1;
        }
        let db = || rusqlite::Connection::open(dir.join("live.db")).map_err(|e| e.to_string());
        crate::initialize_database(&db().unwrap()).unwrap();
        db().unwrap()
            .execute("INSERT INTO items(title) VALUES ('restored')", [])
            .unwrap();
        sync_location(
            &drive,
            dir,
            "bidirectional",
            &mut SyncPlan {
                base: Some(100),
                ..Default::default()
            },
            db,
            |_| Ok(()),
            |_| {},
        )
        .await
        .unwrap();
        let archive = sync_decision::dated_archive_path(DB, 100, "_2").unwrap();
        let cloud = state.lock().unwrap();
        assert_eq!(cloud.archive_puts, 2);
        assert_eq!(cloud.archive_reads, 1);
        assert_eq!(cloud.files[&archive], original);
        assert_ne!(cloud.files[DB], original);
        assert!(cloud.files.contains_key(CLOCK));
        server.abort();
    });
}

#[test]
fn archive_conflicts_and_wrong_bytes_cannot_replace_the_live_database() {
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let db = || rusqlite::Connection::open(dir.join("live.db")).map_err(|e| e.to_string());
        crate::initialize_database(&db().unwrap()).unwrap();
        let drive = &drive;
        let sync = |base| async move {
            sync_location(
                drive,
                dir,
                "bidirectional",
                &mut SyncPlan {
                    base,
                    ..Default::default()
                },
                db,
                |_| Ok(()),
                |_| {},
            )
            .await
        };
        sync(None).await.unwrap();
        let (old_db, old_clock) = {
            let mut remote = state.lock().unwrap();
            remote.archive_conflicts = 3;
            (remote.files[DB].clone(), remote.files[CLOCK].clone())
        };
        db().unwrap()
            .execute("INSERT INTO items(title) VALUES('new')", [])
            .unwrap();
        assert!(sync(Some(0)).await.unwrap_err().contains("409"));
        {
            let mut remote = state.lock().unwrap();
            assert_eq!(remote.archive_puts, 3);
            remote.corrupt_archive = true;
        }
        assert!(sync(Some(0)).await.unwrap_err().contains("内容"));
        let remote = state.lock().unwrap();
        assert_eq!(remote.files[DB], old_db);
        assert_eq!(remote.files[CLOCK], old_clock);
        server.abort();
    });
}

#[test]
fn graph_backup_repair_restore_and_conflicts() {
    tauri::async_runtime::block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let (drive, state, server) = fake_drive().await;
        state.lock().unwrap().fail_clock = true;
        let db = || rusqlite::Connection::open(dir.join("local.db")).map_err(|e| e.to_string());
        let png = b"\x89PNG\r\n\x1a\n";
        let image = image_store::save(dir, "test".into(), "image/png".into(), png).unwrap();
        {
            let conn = db().unwrap();
            crate::initialize_database(&conn).unwrap();
            image_store::insert(&conn, crate::identity::ID1, &image).unwrap();
            conn.execute(
                "INSERT INTO settings VALUES ('ai_system_prompt','private-setting')",
                [],
            )
            .unwrap();
        }
        let set_time = |time: i64| {
            db().unwrap()
                .execute("UPDATE sync_clock SET updated_ms=?1", [time])
                .unwrap()
        };
        set_time(100);
        let sync = |mode, mut plan: SyncPlan| {
            let drive = &drive;
            async move { sync_location(drive, dir, mode, &mut plan, db, |_| Ok(()), |_| {}).await }
        };
        assert_eq!(sync("pull", SyncPlan::default()).await.unwrap().1, None);
        assert!(state.lock().unwrap().files.is_empty());
        assert!(sync("push", SyncPlan::default())
            .await
            .unwrap_err()
            .contains("503"));
        {
            let mut remote = state.lock().unwrap();
            assert!(!remote.files.contains_key(&format!("assets/{}", image.hash)));
            assert!(!remote.files.contains_key(DB));
            assert!(!remote.files.contains_key(CLOCK));
            remote.fail_clock = false;
        }
        assert_eq!(
            sync("bidirectional", SyncPlan::default()).await.unwrap().1,
            Some(100)
        );
        assert!(!state.lock().unwrap().files.contains_key(&format!("assets/{}", image.hash)));
        drive.upload_images(dir, vec![image.clone()], false).await.unwrap();
        {
            let remote = state.lock().unwrap();
            assert_eq!(remote.files[&format!("assets/{}", image.hash)], png);
            let record: Value = serde_json::from_slice(&remote.files[CLOCK]).unwrap();
            assert_eq!(
                record["database_sha256"],
                crate::sync_delta::hash(&remote.files[DB])
            );
            assert_eq!(record["etag"], remote.item(DB)["eTag"]);
            assert!(record.get("initializing").is_none());
            assert!(!remote.files[DB]
                .windows(15)
                .any(|w| w == b"private-setting"));
        }
        assert_eq!(
            sync("push", SyncPlan::replica(100)).await.unwrap().1,
            Some(100)
        );
        set_time(1);
        assert_eq!(sync("push", SyncPlan::default()).await.unwrap().1, None);
        assert!(sync("push", SyncPlan::replica(2)).await.is_err());
        let mut backed_up = false;
        sync_location(
            &drive,
            dir,
            "pull",
            &mut SyncPlan {
                base: Some(1),
                ..Default::default()
            },
            db,
            |p| {
                backed_up = p.is_none();
                Ok(())
            },
            |_| {},
        )
        .await
        .unwrap();
        assert!(backed_up);
        assert_eq!(
            crate::local_backup::snapshot_time(&dir.join("local.db")).unwrap(),
            100
        );
        assert_eq!(
            db().unwrap()
                .query_row(
                    "SELECT value FROM settings WHERE key='ai_system_prompt'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "private-setting"
        );
        set_time(200);
        let collision = sync_decision::dated_archive_path(DB, 100, "").unwrap();
        let archive = sync_decision::dated_archive_path(DB, 100, "_2").unwrap();
        let (old_db, old_clock) = {
            let mut remote = state.lock().unwrap();
            assert!(!remote.files.keys().any(|name| name.starts_with("pagehub_")));
            remote
                .files
                .insert(collision.clone(), b"another snapshot".to_vec());
            remote.fail_archive = true;
            (remote.files[DB].clone(), remote.files[CLOCK].clone())
        };
        // Replicas also have to archive before an overwrite.
        let replica = || SyncPlan {
            base: Some(100),
            base_state: crate::sync_pair::state(&serde_json::from_slice(&old_clock).unwrap())
                .map(str::to_owned),
            ..SyncPlan::replica(200)
        };
        assert!(sync("push", replica())
            .await
            .unwrap_err()
            .contains("历史备份失败"));
        {
            let mut remote = state.lock().unwrap();
            assert_eq!(remote.files[DB], old_db);
            assert_eq!(remote.files[CLOCK], old_clock);
            assert!(!remote.files.contains_key(&archive));
            remote.fail_archive = false;
            remote.conflict = true;
        }
        assert_eq!(
            sync(
                "push",
                SyncPlan {
                    base: Some(100),
                    ..Default::default()
                }
            )
            .await
            .unwrap_err(),
            CHANGED
        );
        {
            let mut remote = state.lock().unwrap();
            assert_eq!(remote.files[&archive], old_db);
            assert_eq!(remote.files[DB], old_db);
            remote.conflict = false;
        }
        assert_eq!(sync("push", replica()).await.unwrap().1, Some(200));
        {
            let remote = state.lock().unwrap();
            assert_eq!(remote.files[&collision], b"another snapshot");
            assert_eq!(remote.files[&archive], old_db);
            assert_ne!(remote.files[DB], old_db);
            assert_eq!(
                remote
                    .files
                    .keys()
                    .filter(|n| n.starts_with("pagehub_"))
                    .count(),
                2
            );
        }
        let db_200 = state.lock().unwrap().files[DB].clone();
        set_time(300);
        assert_eq!(
            sync(
                "bidirectional",
                SyncPlan {
                    base: Some(200),
                    ..Default::default()
                }
            )
            .await
            .unwrap()
            .1,
            Some(300)
        );
        // Both timestamps fall in the same second. Preserve all three files.
        let third = sync_decision::dated_archive_path(DB, 200, "_3").unwrap();
        assert_eq!(state.lock().unwrap().files[&third], db_200);
        fs::write(dir.join(&archive), &old_db).unwrap();
        let (restored, storage) =
            crate::local_backup::restore_database(&dir.join(&archive), dir, &dir.join("manual.db"))
                .unwrap();
        assert!(storage.is_none());
        assert_eq!(
            image_store::refs(&restored, None).unwrap()[0].hash,
            image.hash
        );
        state.lock().unwrap().files.remove(DB);
        assert!(sync("push", SyncPlan::default())
            .await
            .unwrap_err()
            .contains("缺少数据库"));
        let data = Bytes::from(vec![7; CHUNK + 123]);
        let file = drive.upload("large.db", data.clone(), None).await.unwrap();
        assert_eq!(drive.download(&file, MAX_DB).await.unwrap(), data);
        server.abort();
    });
}

#[test]
fn missing_clock_or_unsealed_replacement_never_repairs_onedrive() {
    use crate::sync_delta::tests::open;
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = open(root);
        db.execute_batch("INSERT INTO items(title) VALUES('trusted')")
            .unwrap();
        let sync = async |plan: &mut SyncPlan| {
            sync_location(
                &drive,
                root,
                "bidirectional",
                plan,
                || Ok(open(root)),
                |_| Ok(()),
                |_| {},
            )
            .await
        };
        let base = sync(&mut SyncPlan::default()).await.unwrap().1;
        let mut plan = SyncPlan {
            base,
            ..Default::default()
        };
        let record = state.lock().unwrap().files.remove(CLOCK).unwrap();
        db.execute_batch("UPDATE items SET title='edit'").unwrap();
        let uploads = state.lock().unwrap().uploads;
        assert_eq!(
            sync(&mut plan).await.unwrap_err(),
            crate::sync_pair::MISSING
        );
        {
            let mut remote = state.lock().unwrap();
            assert_eq!(remote.uploads, uploads);
            assert!(!remote.files.contains_key(CLOCK));
            remote.files.insert(CLOCK.into(), record);
            let bytes = remote.files.get_mut(DB).unwrap();
            let pos = bytes.windows(7).position(|w| w == b"trusted").unwrap();
            bytes[pos..pos + 7].copy_from_slice(b"changed");
        }
        assert_eq!(
            sync(&mut plan).await.unwrap_err(),
            crate::sync_pair::INVALID
        );
        assert_eq!(state.lock().unwrap().uploads, uploads);
        assert_eq!(
            db.query_row("SELECT title FROM items", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "edit"
        );
        server.abort();
    });
}

#[test]
fn incremental_restore_skips_db_and_falls_back_on_damage_or_upload_failure() {
    use crate::sync_delta::{tests::open, Cut};
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        let writer = tempfile::tempdir().unwrap();
        let db = open(writer.path());
        db.execute_batch("INSERT INTO items(title) VALUES('old');")
            .unwrap();
        let base = crate::collection_clock(&db).unwrap();
        let mut initial = SyncPlan {
            cut: Some(Cut::capture(&db, "main", None).unwrap()),
            ..Default::default()
        };
        sync_location(
            &drive,
            writer.path(),
            "bidirectional",
            &mut initial,
            || Ok(open(writer.path())),
            |_| Ok(()),
            |_| {},
        )
        .await
        .unwrap();
        initial.cut.unwrap().acknowledge(&db, base).unwrap();
        let previous = state.lock().unwrap().files[DB].clone();
        db.execute_batch("UPDATE items SET title='new';").unwrap();
        let target = crate::collection_clock(&db).unwrap();
        let mut next = SyncPlan {
            base: Some(base),
            cut: Some(Cut::capture(&db, "main", Some(base)).unwrap()),
            ..Default::default()
        };
        let result = sync_location(
            &drive,
            writer.path(),
            "bidirectional",
            &mut next,
            || Ok(open(writer.path())),
            |_| Ok(()),
            |_| {},
        )
        .await
        .unwrap();
        assert!(result.0.contains("已附加增量包"), "{result:?}");
        next.cut.unwrap().acknowledge(&db, target).unwrap();
        for valid in [true, false] {
            let receiver = tempfile::tempdir().unwrap();
            fs::write(receiver.path().join("pagehub.sqlite3"), &previous).unwrap();
            let before = {
                let mut remote = state.lock().unwrap();
                if !valid {
                    let (_, bytes) = remote
                        .files
                        .iter_mut()
                        .find(|(k, _)| k.starts_with("pagehub.delta-"))
                        .unwrap();
                    bytes[0] = b'!';
                }
                remote.db_reads
            };
            let mut backups = 0;
            let report = sync_location(
                &drive,
                receiver.path(),
                "pull",
                &mut SyncPlan {
                    base: Some(base),
                    startup: true,
                    ..Default::default()
                },
                || Ok(open(receiver.path())),
                |path| {
                    assert!(path.is_none());
                    backups += 1;
                    Ok(())
                },
                |_| {},
            )
            .await
            .unwrap();
            assert_eq!(report.0.contains("增量还原"), valid, "{report:?}");
            assert_eq!(report.1, Some(target));
            assert_eq!(backups, 1);
            assert_eq!(state.lock().unwrap().db_reads - before, usize::from(!valid));
            assert_eq!(
                open(receiver.path())
                    .query_row("SELECT title FROM items", [], |r| r.get::<_, String>(0))
                    .unwrap(),
                "new"
            );
        }
        db.execute_batch("UPDATE items SET title='last';").unwrap();
        state.lock().unwrap().fail_delta = true;
        let mut plan = SyncPlan {
            base: Some(target),
            cut: Some(Cut::capture(&db, "main", Some(target)).unwrap()),
            ..Default::default()
        };
        let report = sync_location(
            &drive,
            writer.path(),
            "bidirectional",
            &mut plan,
            || Ok(open(writer.path())),
            |_| Ok(()),
            |_| {},
        )
        .await
        .unwrap();
        assert!(report.0.contains("完整快照可用"));
        assert_eq!(report.1, Some(crate::collection_clock(&db).unwrap()));
        let remote = state.lock().unwrap();
        let clock: Value = serde_json::from_slice(&remote.files[CLOCK]).unwrap();
        assert_eq!(
            clock["database_sha256"],
            crate::image_store::content_hash(&remote.files[DB])
        );
        server.abort();
    });
}

#[test]
fn automatic_batch_survives_failed_write_downloads_once_and_compacts() {
    use crate::sync_batch::tests::{accept, automatic};
    use crate::sync_delta::tests::open;
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        let writer = tempfile::tempdir().unwrap();
        let root = writer.path();
        let db = open(root);
        db.execute_batch("INSERT INTO items(title) VALUES('old')")
            .unwrap();
        sync_location(
            &drive,
            root,
            "bidirectional",
            &mut SyncPlan::default(),
            || Ok(open(root)),
            |_| Ok(()),
            |_| {},
        )
        .await
        .unwrap();
        let initial = accept(&db, root);
        let original = state.lock().unwrap().files[DB].clone();
        let mut base = initial;
        for i in 1..=8 {
            db.execute("UPDATE items SET title=?1", [format!("edit{i}")])
                .unwrap();
            let mut plan = automatic(&db, root, base);
            if i == 2 {
                let prev = state.lock().unwrap().files[CLOCK].clone();
                state.lock().unwrap().fail_clock = true;
                assert!(sync_location(
                    &drive,
                    root,
                    "bidirectional",
                    &mut plan,
                    || Ok(open(root)),
                    |_| Ok(()),
                    |_| {}
                )
                .await
                .is_err());
                let mut cloud = state.lock().unwrap();
                assert_eq!(cloud.files[CLOCK], prev);
                cloud.fail_clock = false;
            }
            let report = sync_location(
                &drive,
                root,
                "bidirectional",
                &mut plan,
                || Ok(open(root)),
                |_| Ok(()),
                |_| {},
            )
            .await
            .unwrap();
            assert!(report.0.contains("增量上传"), "{report:?}");
            base = accept(&db, root);
            assert!(state.lock().unwrap().files[DB] == original);
        }
        let receiver = tempfile::tempdir().unwrap();
        fs::write(receiver.path().join("pagehub.sqlite3"), &original).unwrap();
        let before = state.lock().unwrap().db_reads;
        let mut plan = SyncPlan {
            base: Some(initial),
            startup: true,
            ..Default::default()
        };
        let report = sync_location(
            &drive,
            receiver.path(),
            "pull",
            &mut plan,
            || Ok(open(receiver.path())),
            |_| Ok(()),
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(report.1, Some(base));
        assert_eq!(state.lock().unwrap().db_reads, before);
        assert_eq!(
            open(receiver.path())
                .query_row("SELECT title FROM items", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "edit8"
        );
        let mut plan = automatic(&db, root, base);
        // Simulate a disconnect after the DB commit but before the clock commit.
        state.lock().unwrap().fail_after_db = true;
        let compact = async |plan: &mut SyncPlan| {
            sync_location(
                &drive,
                root,
                "bidirectional",
                plan,
                || Ok(open(root)),
                |_| Ok(()),
                |_| {},
            )
            .await
        };
        assert!(compact(&mut plan).await.is_err());
        {
            let mut cloud = state.lock().unwrap();
            let clock: Value = serde_json::from_slice(&cloud.files[CLOCK]).unwrap();
            assert_eq!(
                clock["checkpoint_pending"],
                crate::sync_delta::hash(&cloud.files[DB])
            );
            cloud.fail_clock = false;
            cloud.fail_after_db = false;
        }
        compact(&mut automatic(&db, root, base)).await.unwrap();
        let remote = state.lock().unwrap();
        assert!(remote.files[DB] != original);
        let clock: Value = serde_json::from_slice(&remote.files[CLOCK]).unwrap();
        assert_eq!(clock["version"], 2);
        assert_eq!(clock["updated_ms"], base);
        assert_eq!(
            clock["database_sha256"],
            crate::sync_delta::hash(&remote.files[DB])
        );
        server.abort();
    });
}

#[test]
fn cleanup_checks_current_graph_version_and_skips_live_accelerator() {
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        let current = crate::sync_delta::hash(b"current");
        let live = crate::sync_delta::name(&current).unwrap();
        let old = crate::sync_delta::name(&"0".repeat(64)).unwrap();
        {
            let mut cloud = state.lock().unwrap();
            for name in [DB, "pagehub_20241231_235959.db", &live, &old] {
                cloud.files.insert(name.to_string(), b"current".to_vec());
            }
            let db = serde_json::from_value(cloud.item(DB)).unwrap();
            cloud.files.insert(
                CLOCK.to_owned(),
                clock(&db, 123, b"current").to_string().into_bytes(),
            );
        }
        drive.sweep(&"9".repeat(64)).await.unwrap();
        assert_eq!(state.lock().unwrap().files.len(), 5);
        drive.sweep(&current).await.unwrap();
        let remote = state.lock().unwrap();
        assert_eq!(remote.files.len(), 4);
        assert!(!remote.files.contains_key(&old));
        server.abort();
    });
}

#[test]
fn retention_verifies_remote_assets_again_on_confirmation() {
    use crate::retention::{Action, Job};
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        let job = Job {
            repair_dir: None,
            location: "drive",
            action: Action::Preview,
        };
        let bytes = b"\x89PNG\r\n\x1a\nimage";
        let asset = format!("assets/{}", image_store::content_hash(bytes));
        let snapshot = crate::retention::fixture_with_image(Some(bytes));
        {
            let mut cloud = state.lock().unwrap();
            cloud.files.insert(DB.into(), snapshot.clone());
            let db = serde_json::from_value(cloud.item(DB)).unwrap();
            let value = clock(&db, 1735689600000, &cloud.files[DB]);
            cloud
                .files
                .insert(CLOCK.into(), value.to_string().into_bytes());
        }
        assert!(drive
            .retain_archives(&job)
            .await
            .err()
            .unwrap()
            .contains("图片"));
        {
            let mut cloud = state.lock().unwrap();
            cloud.files.insert(asset.clone(), bytes.to_vec());
            for n in 1..=6 {
                cloud
                    .files
                    .insert(format!("pagehub_20200101_00000{n}.db"), snapshot.clone());
            }
        }
        let preview = drive.retain_archives(&job).await.unwrap();
        assert_eq!(preview.verified_images, 1);
        assert_eq!(preview.files.len(), 1);
        let confirm = Job {
            action: Action::Confirm(&preview.token),
            ..job
        };
        state.lock().unwrap().files.get_mut(&asset).unwrap()[9] ^= 1;
        assert!(drive
            .retain_archives(&confirm)
            .await
            .err()
            .unwrap()
            .contains("图片校验失败"));
        let hash = crate::sync_delta::hash(&snapshot);
        let automatic = Job {
            action: Action::Automatic(&hash),
            ..job
        };
        state.lock().unwrap().files.get_mut(&asset).unwrap().pop();
        assert!(drive
            .retain_archives(&automatic)
            .await
            .err()
            .unwrap()
            .contains("图片大小不匹配"));
        assert!(state
            .lock()
            .unwrap()
            .files
            .contains_key(&preview.files[0].name));
        let dir = tempfile::tempdir().unwrap();
        image_store::save(dir.path(), "pic".into(), "image/png".into(), bytes).unwrap();
        let repair = Job {
            repair_dir: Some(dir.path()),
            ..job
        };
        state.lock().unwrap().conflict = true;
        assert!(drive.retain_archives(&repair).await.is_err());
        assert_eq!(state.lock().unwrap().files[&asset].len(), bytes.len() - 1);
        state.lock().unwrap().conflict = false;
        drive.retain_archives(&repair).await.unwrap();
        assert_eq!(state.lock().unwrap().files[&asset], bytes);
        state.lock().unwrap().files.remove(&asset);
        drive.retain_archives(&repair).await.unwrap();
        assert_eq!(state.lock().unwrap().files[&asset], bytes);
        server.abort();
    });
}

#[test]
fn retention_previews_and_revalidates_before_conditional_deletion() {
    use crate::retention::{Action, Job};
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        let job = Job {
            repair_dir: None,
            location: "drive",
            action: Action::Preview,
        };
        let names: Vec<String> = (1..=6)
            .map(|n| format!("pagehub_20200101_00000{n}.db"))
            .collect();
        {
            let mut cloud = state.lock().unwrap();
            let data = crate::retention::fixture();
            for name in names.iter() {
                cloud.files.insert(name.clone(), data.clone());
            }
            cloud
                .files
                .insert("pagehub_20200101_000000_copy.db".into(), vec![1; 4096]);
            cloud.files.insert(DB.into(), data);
            let db = serde_json::from_value(cloud.item(DB)).unwrap();
            let value = clock(&db, 1735689600000, &cloud.files[DB]);
            cloud
                .files
                .insert(CLOCK.into(), value.to_string().into_bytes());
        }
        let first = drive.retain_archives(&job).await.unwrap();
        {
            let mut cloud = state.lock().unwrap();
            cloud.files.get_mut(&names[5]).unwrap()[0] ^= 1;
        }
        assert!(drive
            .retain_archives(&job)
            .await
            .err()
            .unwrap()
            .contains("无法还原"));
        {
            let mut cloud = state.lock().unwrap();
            assert_eq!(cloud.files.len(), 9);
            cloud.files.get_mut(&names[5]).unwrap()[0] ^= 1;
        }
        assert_eq!(first.deleted, 0);
        assert_eq!(first.files.len(), 1);
        assert_eq!(first.files[0].name, names[0]);
        state
            .lock()
            .unwrap()
            .files
            .insert(names[0].clone(), crate::retention::fixture());
        let stale = Job {
            action: Action::Confirm(&first.token),
            ..job
        };
        assert!(drive.retain_archives(&stale).await.is_err());
        assert_eq!(state.lock().unwrap().files.len(), 9);
        let second = drive.retain_archives(&job).await.unwrap();
        let confirmed = Job {
            action: Action::Confirm(&second.token),
            ..job
        };
        assert_eq!(drive.retain_archives(&confirmed).await.unwrap().deleted, 1);
        let cloud = state.lock().unwrap();
        assert!(!cloud.files.contains_key(&names[0]));
        assert_eq!(cloud.files.len(), 8);
        server.abort();
    });
}

#[test]
fn competing_writers_cannot_both_commit_the_same_clock() {
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        state
            .lock()
            .unwrap()
            .files
            .insert(CLOCK.into(), b"before".to_vec());
        let old = drive.metadata(CLOCK).await.unwrap();
        let attempt = async |data: Bytes| {
            drive
                .publish(None, old.as_ref(), drive.upload(CLOCK, data, old.as_ref()))
                .await
        };
        let (a, b) = futures_util::future::join(
            attempt(Bytes::from_static(b"a")),
            attempt(Bytes::from_static(b"b")),
        )
        .await;
        assert_ne!(a.is_ok(), b.is_ok());
        let cloud = state.lock().unwrap();
        assert_eq!(cloud.files[CLOCK], if a.is_ok() { b"a" } else { b"b" });
        assert!(!cloud.files.contains_key(WRITER));
        server.abort();
    });
}

#[test]
fn archive_auto_cleanup_is_bounded_and_requires_the_published_hash() {
    use crate::retention::{Action, Job};
    tauri::async_runtime::block_on(async {
        let (drive, state, server) = fake_drive().await;
        let data = crate::retention::fixture();
        {
            let mut remote = state.lock().unwrap();
            for n in 1..=20 {
                remote
                    .files
                    .insert(format!("pagehub_20191231_1259{n:02}.db"), data.clone());
            }
            remote.files.insert(DB.into(), data.clone());
            let db = serde_json::from_value(remote.item(DB)).unwrap();
            remote.files.insert(
                CLOCK.into(),
                clock(&db, 1735689600000, &data).to_string().into_bytes(),
            );
        }
        let hash = crate::sync_delta::hash(&data);
        let job = Job {
            repair_dir: None,
            location: "drive",
            action: Action::Automatic(&hash),
        };
        let stale = Job {
            action: Action::Automatic("mismatch"),
            ..job
        };
        assert!(drive.retain_archives(&stale).await.is_err());
        assert_eq!(state.lock().unwrap().files.len(), 22);
        assert_eq!(drive.retain_archives(&job).await.unwrap().deleted, 12);
        assert_eq!(drive.retain_archives(&job).await.unwrap().deleted, 3);
        assert_eq!(drive.retain_archives(&job).await.unwrap().deleted, 0);
        let remote = state.lock().unwrap();
        assert_eq!(remote.files.len(), 7);
        for n in 16..=20 {
            assert!(remote
                .files
                .contains_key(&format!("pagehub_20191231_1259{n}.db")));
        }
        server.abort();
    });
}
