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
        let total = if name == "large.db" {
            CHUNK + 123
        } else {
            body.len()
        };
        let start = remote.pending.len();
        let end = start + body.len();
        assert_eq!(
            headers["content-range"],
            format!("bytes {start}-{}/{total}", end - 1)
        );
        if name == CLOCK && remote.fail_clock {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        remote.pending.extend_from_slice(&body);
        if end < total {
            assert_eq!(body.len(), CHUNK);
            return StatusCode::ACCEPTED.into_response();
        }
        let data = std::mem::take(&mut remote.pending);
        remote.files.insert(name.into(), data);
        remote.uploads += 1;
        return Json(remote.item(name)).into_response();
    }
    assert_eq!(headers["authorization"], "Bearer fake");
    if method == Method::POST && path == "/items/root/children" {
        remote.files.insert("assets".into(), vec![]);
        return Json(remote.item("assets")).into_response();
    }
    if path == "/items/assets/children" {
        let values: Vec<_> = remote
            .files
            .iter()
            .filter(|(name, _)| image_store::valid_hash(name))
            .map(|(name, bytes)| json!({"name":name,"size":bytes.len()}))
            .collect();
        return Json(json!({"value":values})).into_response();
    }
    if let Some(name) = path
        .strip_prefix("/items/assets:/")
        .and_then(|s| s.strip_suffix(":/content"))
    {
        assert!(remote.files.insert(name.into(), body.to_vec()).is_none());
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
        return remote.files[name].clone().into_response();
    }
    if remote.files.contains_key(path) {
        return Json(remote.item(path)).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

#[test]
fn graph_backup_repair_restore_and_conflicts() {
    tauri::async_runtime::block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(Remote {
            base: base.clone(),
            fail_clock: true,
            ..Remote::default()
        }));
        let router = Router::new()
            .fallback(any(graph))
            .layer(axum::extract::DefaultBodyLimit::max(CHUNK))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let drive = Drive {
            client: Client::builder().no_proxy().build().unwrap(),
            token: "fake".into(),
            base,
            root: "root".into(),
        };
        let db = || rusqlite::Connection::open(dir.join("local.db")).map_err(|e| e.to_string());
        let png = b"\x89PNG\r\n\x1a\n";
        let image = image_store::save(dir, "test".into(), "image/png".into(), png).unwrap();
        {
            let conn = db().unwrap();
            crate::initialize_database(&conn).unwrap();
            image_store::insert(&conn, 1, &image).unwrap();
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
        let sync =
            |mode, expected| sync_location(&drive, dir, mode, expected, db, |_| Ok(()), |_| {});
        assert_eq!(sync("pull", None).await.unwrap().1, None);
        assert!(state.lock().unwrap().files.is_empty());
        assert!(sync("push", None).await.unwrap_err().contains("503"));
        {
            let mut remote = state.lock().unwrap();
            assert_eq!(remote.files[&image.hash], png);
            assert!(!remote.files[DB]
                .windows(15)
                .any(|w| w == b"private-setting"));
            assert!(!remote.files.contains_key(CLOCK));
            remote.fail_clock = false;
        }
        assert_eq!(sync("bidirectional", None).await.unwrap().1, Some(100));
        assert_eq!(state.lock().unwrap().uploads, 2);
        assert_eq!(sync("push", Some(100)).await.unwrap().1, Some(100));
        set_time(1);
        assert_eq!(sync("push", Some(1)).await.unwrap().1, None);
        assert!(sync("push", Some(2)).await.is_err());
        let mut backed_up = false;
        sync_location(
            &drive,
            dir,
            "pull",
            None,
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
            crate::baidu_auth::snapshot_time(&dir.join("local.db")).unwrap(),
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
        state.lock().unwrap().conflict = true;
        assert_eq!(sync("push", None).await.unwrap_err(), CHANGED);
        state.lock().unwrap().conflict = false;
        assert_eq!(sync("push", None).await.unwrap().1, Some(200));
        state.lock().unwrap().files.remove(DB);
        assert!(sync("push", None).await.unwrap_err().contains("缺少数据库"));
        let data = Bytes::from(vec![7; CHUNK + 123]);
        let file = drive.upload("large.db", data.clone(), None).await.unwrap();
        assert_eq!(drive.download(&file, MAX_DB).await.unwrap(), data);
        server.abort();
    });
}
