use crate::webdav::Config;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, path::Path};

#[derive(Clone, Serialize, Deserialize)]
pub struct Location {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub mode: String,
    pub dav: Option<Config>,
    token: Option<String>,
    expires_at: i64,
}
impl Location {
    pub fn token(&self) -> Result<&str, String> {
        self.token
            .as_deref()
            .filter(|_| self.expires_at > chrono::Utc::now().timestamp() + 60)
            .ok_or_else(|| "请重新授权百度网盘".into())
    }
}
const FILE: &str = "cloud-locations.json";
pub fn load(dir: &Path) -> Result<Vec<Location>, String> {
    match fs::read(dir.join(FILE)) {
        Ok(b) => return serde_json::from_slice(&b).map_err(|_| "云备份配置损坏".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    let mut items = vec![];
    if dir.join("webdav.json").exists() {
        let dav: Config =
            serde_json::from_slice(&fs::read(dir.join("webdav.json")).map_err(|e| e.to_string())?)
                .map_err(|_| "WebDAV 配置无效")?;
        items.push(Location {
            id: "webdav".into(),
            name: "WebDAV".into(),
            mode: dav.mode.clone(),
            dav: Some(dav),
            enabled: false,
            token: None,
            expires_at: 0,
        });
    }
    if dir.join("baidu-session.json").exists() {
        let v: serde_json::Value = serde_json::from_slice(
            &fs::read(dir.join("baidu-session.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|_| "百度授权无效")?;
        items.push(Location {
            id: "baidu".into(),
            name: "百度网盘".into(),
            mode: "bidirectional".into(),
            dav: None,
            enabled: false,
            token: v["token"].as_str().map(String::from),
            expires_at: v["expires_at"].as_i64().unwrap_or_default(),
        });
    }
    Ok(items)
}
fn save(dir: &Path, items: &[Location]) -> Result<(), String> {
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let bytes = serde_json::to_vec(items).map_err(|e| e.to_string())?;
    fs::write(&tmp, bytes)
        .and_then(|_| fs::rename(&tmp, dir.join(FILE)))
        .map_err(|e| {
            let _ = fs::remove_file(tmp);
            e.to_string()
        })
}
#[tauri::command]
pub async fn cloud_locations(
    app: tauri::AppHandle,
    legacy: HashMap<String, String>,
) -> Result<Vec<serde_json::Value>, String> {
    let _guard = crate::CLOUD_SYNC_LOCK.lock().await;
    let dir = crate::data_dir(&app)?;
    let mut items = load(&dir)?;
    if !dir.join(FILE).exists() {
        for item in &mut items {
            item.enabled = legacy.get(&item.id).is_some_and(|s| s == "true");
            if item.dav.is_none() {
                if let Some(m) = legacy.get("mode") {
                    item.mode = m.clone();
                }
            }
        }
        items.sort_by_key(|i| {
            (
                !i.enabled,
                i.mode == "push",
                legacy.get("selected") != Some(&i.id),
            )
        });
        save(&dir, &items)?;
    }
    Ok(items.iter().map(|i|serde_json::json!({"id":i.id,"name":i.name,"enabled":i.enabled,"mode":i.mode,"dav":i.dav.as_ref().map(|d|serde_json::json!({"url":d.url,"username":d.username,"insecure":d.allow_invalid_cert})),"expired":i.dav.is_none() && i.token().is_err()})).collect())
}
#[derive(Deserialize)]
pub struct Edit {
    pub id: Option<String>,
    pub name: String,
    pub enabled: bool,
    pub mode: String,
}
fn upsert(
    items: &mut Vec<Location>,
    edit: Edit,
    dav: Option<Config>,
    token: Option<String>,
    expires_at: i64,
) -> Result<(), String> {
    if !matches!(edit.mode.as_str(), "push" | "pull" | "bidirectional")
        || edit.name.trim().is_empty()
    {
        return Err("请输入位置名称并选择同步方式".into());
    }
    let item = Location {
        id: edit
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        name: edit.name.trim().into(),
        enabled: edit.enabled,
        mode: edit.mode,
        dav,
        token,
        expires_at,
    };
    if items.iter().any(|i| {
        i.id != item.id
            && (i.name == item.name
                || match (&i.dav, &item.dav) {
                    (Some(a), Some(b)) => a.url == b.url && a.username == b.username,
                    (None, None) => i.token == item.token,
                    _ => false,
                })
    }) {
        return Err("名称或同步位置重复".into());
    }
    if let Some(id) = edit.id {
        let old = items
            .iter_mut()
            .find(|i| i.id == id && i.dav.is_some() == item.dav.is_some())
            .ok_or("位置不存在")?;
        *old = item;
    } else {
        items.push(item)
    }
    Ok(())
}
pub fn authorized(dir: &Path, edit: Edit, token: String, expires: i64) -> Result<(), String> {
    let _guard = crate::CLOUD_SYNC_LOCK
        .try_lock()
        .map_err(|_| "正在同步，请稍后重新授权")?;
    let mut items = load(dir)?;
    upsert(&mut items, edit, None, Some(token), expires)?;
    save(dir, &items)
}
#[tauri::command]
pub async fn cloud_save(
    app: tauri::AppHandle,
    edit: Edit,
    mut dav: Option<Config>,
) -> Result<(), String> {
    let _guard = crate::CLOUD_SYNC_LOCK.lock().await;
    let dir = crate::data_dir(&app)?;
    let mut items = load(&dir)?;
    let old = items
        .iter()
        .find(|i| Some(&i.id) == edit.id.as_ref())
        .cloned();
    if let Some(d) = &mut dav {
        d.mode = edit.mode.clone();
        crate::webdav::validate(d, old.as_ref().and_then(|i| i.dav.as_ref())).await?;
        upsert(&mut items, edit, dav, None, 0)?;
    } else {
        let old = old.ok_or("请先授权")?;
        upsert(&mut items, edit, None, old.token, old.expires_at)?;
    }
    save(&dir, &items)
}
fn change(items: &mut Vec<Location>, id: &str, remove: bool) -> Result<(), String> {
    let idx = items.iter().position(|i| i.id == id).ok_or("位置不存在")?;
    if remove {
        if idx == 0 && items.len() > 1 {
            return Err("请先将其他位置设为主库".into());
        }
        items.remove(idx);
    } else if idx != 0 {
        items.swap(0, idx);
        items[0].mode = "bidirectional".into();
    }
    Ok(())
}
#[tauri::command]
pub async fn cloud_change(app: tauri::AppHandle, id: String, remove: bool) -> Result<(), String> {
    let _guard = crate::CLOUD_SYNC_LOCK.lock().await;
    let dir = crate::data_dir(&app)?;
    let mut items = load(&dir)?;
    change(&mut items, &id, remove)?;
    save(&dir, &items)
}
pub type Outcome = Result<(String, Option<i64>), String>;
async fn sync(
    app: &tauri::AppHandle,
    item: &Location,
    storage: &HashMap<String, String>,
    expected: Option<i64>,
) -> Outcome {
    let mode = if expected.is_some() {
        "push"
    } else {
        &item.mode
    };
    if let Some(mut dav) = item.dav.clone() {
        dav.mode = mode.into();
        crate::webdav::sync(app.clone(), storage, dav, expected).await
    } else {
        crate::baidu_auth::sync(
            app.clone(),
            storage,
            mode.into(),
            item.token()?.to_owned(),
            expected,
        )
        .await
    }
}
#[tauri::command]
pub async fn cloud_sync(
    app: tauri::AppHandle,
    local_storage: HashMap<String, String>,
    automatic: bool,
) -> Result<Vec<String>, String> {
    let _guard = crate::CLOUD_SYNC_LOCK.lock().await;
    let items = load(&crate::data_dir(&app)?)?;
    let (primary, replicas) = items.split_first().ok_or("请先配置主库")?;
    if automatic && !primary.enabled {
        return Ok(vec![]);
    }
    let (msg, time) = sync(&app, primary, &local_storage, None)
        .await
        .map_err(|e| format!("{}：{e}", primary.name))?;
    let mut results = vec![format!("{}：{msg}", primary.name)];
    if time.is_some() {
        for item in replicas.iter().filter(|i| !automatic || i.enabled) {
            let msg = match sync(&app, item, &local_storage, time).await {
                Ok((msg, Some(_))) => msg,
                Ok((_, None)) => "从库数据较新，已跳过，可设为主库后还原".into(),
                Err(e) => format!("备份失败：{e}"),
            };
            results.push(format!("{}：{msg}", item.name));
        }
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Bytes,
        extract::State,
        http::{Method, StatusCode, Uri},
        response::IntoResponse,
        routing::any,
        Router,
    };
    use std::sync::{Arc, Mutex};
    type Files = Arc<Mutex<HashMap<String, Bytes>>>;
    async fn dav(
        State(state): State<Files>,
        method: Method,
        uri: Uri,
        body: Bytes,
    ) -> axum::response::Response {
        let mut files = state.lock().unwrap();
        match method {
            Method::PUT => {
                files.insert(uri.path().into(), body);
                StatusCode::CREATED.into_response()
            }
            Method::GET | Method::HEAD => match files.get(uri.path()) {
                Some(data) => ([("etag", r#""v1""#)], data.clone()).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            },
            _ => StatusCode::OK.into_response(),
        }
    }
    #[test]
    fn replicas_can_restore_and_continue_without_original() {
        tauri::async_runtime::block_on(async {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let png = b"\x89PNG\r\n\x1a\n";
            let image =
                crate::image_store::save(&dir, "pic".into(), "image/png".into(), png).unwrap();
            let db = || rusqlite::Connection::open(dir.join("local.db")).map_err(|e| e.to_string());
            {
                let conn = db().unwrap();
                crate::initialize_database(&conn).unwrap();
                crate::image_store::insert(&conn, 1, &image).unwrap();
                conn.execute("INSERT INTO settings VALUES ('ai_system_prompt','device-only-prompt')", []).unwrap();
                conn.execute("UPDATE sync_clock SET updated_ms=100", [])
                    .unwrap();
            }
            let files = Files::default();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = Router::new().fallback(any(dav)).with_state(files.clone());
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let mut items = vec![];
            for name in ["original", "first", "second"] {
                let config = Config {
                    url: format!("http://{addr}/{name}/"),
                    username: "u".into(),
                    password: name.into(),
                    mode: "push".into(),
                    allow_invalid_cert: false,
                };
                upsert(
                    &mut items,
                    Edit {
                        id: None,
                        name: name.into(),
                        enabled: true,
                        mode: "push".into(),
                    },
                    Some(config.clone()),
                    None,
                    0,
                )
                .unwrap();
                crate::webdav::sync_location(
                    &dir,
                    config,
                    if name == "original" { None } else { Some(100) },
                    db,
                    |_| Ok(()),
                )
                .await
                .unwrap();
                let map = files.lock().unwrap();
                let base = format!("/{name}/app/pagehub");
                assert_eq!(map[&format!("{base}/assets/{}", image.hash)].as_ref(), png);
                let clock: serde_json::Value =
                    serde_json::from_slice(&map[&format!("{base}/pagehub.sync.json")]).unwrap();
                assert_eq!(clock["updated_ms"], 100);
                let marker = b"device-only-prompt";
                assert!(!map[&format!("{base}/pagehub.db")].windows(marker.len()).any(|w| w == marker));
                assert_eq!(
                    clock["database_size"],
                    map[&format!("{base}/pagehub.db")].len()
                );
            }
            let id = items[2].id.clone();
            change(&mut items, &id, false).unwrap();
            assert!(change(&mut items, &id, true).is_err());
            assert_eq!(items[2].name, "original");
            save(&dir, &items[..1]).unwrap();
            let primary = load(&dir).unwrap().remove(0);
            let mut config = primary.dav.unwrap();
            config.mode = primary.mode;
            assert_eq!(config.mode, "bidirectional");
            fs::remove_file(dir.join("assets").join(&image.hash[..2]).join(&image.hash)).unwrap();
            db().unwrap()
                .execute("UPDATE sync_clock SET updated_ms=0", [])
                .unwrap();
            crate::webdav::sync_location(&dir, config.clone(), None, db, |p| {
                assert!(p.is_none());
                Ok(())
            })
            .await
            .unwrap();
            assert_eq!(
                db().unwrap()
                    .query_row("SELECT updated_ms FROM sync_clock", [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                100
            );
            assert_eq!(db().unwrap().query_row("SELECT value FROM settings WHERE key='ai_system_prompt'", [], |r| r.get::<_,String>(0)).unwrap(), "device-only-prompt");
            assert_eq!(
                crate::image_store::refs(&db().unwrap(), Some(1)).unwrap()[0]
                    .bytes(&dir)
                    .await
                    .unwrap(),
                png
            );
            db().unwrap()
                .execute("UPDATE sync_clock SET updated_ms=200", [])
                .unwrap();
            crate::webdav::sync_location(&dir, config, None, db, |p| {
                assert!(p.is_some());
                Ok(())
            })
            .await
            .unwrap();
            let clock: serde_json::Value = serde_json::from_slice(
                &files.lock().unwrap()["/second/app/pagehub/pagehub.sync.json"],
            )
            .unwrap();
            assert_eq!(clock["updated_ms"], 200);
            server.abort();
            fs::remove_dir_all(dir).unwrap();
        });
    }
}
