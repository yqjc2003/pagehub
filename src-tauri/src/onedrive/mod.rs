pub mod auth;
use crate::{
    image_store::{self, ImageRef},
    sync_decision::{self, SyncDecision},
};
use axum::body::Bytes;
use futures_util::{stream, TryStreamExt};
use reqwest::{Client, Response, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashMap, fs, path::Path, time::Duration};
use tauri::Emitter;

const DRIVE: &str = "https://graph.microsoft.com/v1.0/me/drive";
const DB: &str = "pagehub.db";
const CLOCK: &str = "pagehub.sync.json";
const MAX_DB: usize = 512 * 1024 * 1024;
const CHUNK: usize = 5 * 1024 * 1024; // 16 x 320 KiB
const CHANGED: &str = "OneDrive 文件已变化，请重新同步";
const LOCAL_CHANGED: &str = "同步期间本地数据发生变化，请重试";

fn client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(300))
        .connect_timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "无法创建 OneDrive 连接".into())
}
fn network(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "OneDrive 连接超时，请重试"
    } else {
        "无法连接 OneDrive，请检查网络后重试"
    }
    .into()
}
fn checked(r: Response) -> Result<Response, String> {
    match r.status() {
        s if s.is_success() => Ok(r),
        StatusCode::UNAUTHORIZED => Err("请重新授权 OneDrive".into()),
        StatusCode::FORBIDDEN => Err("OneDrive 拒绝访问，请检查应用文件夹权限".into()),
        StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT => Err(CHANGED.into()),
        StatusCode::TOO_MANY_REQUESTS => Err("OneDrive 请求过于频繁，请稍后重试".into()),
        StatusCode::INSUFFICIENT_STORAGE => Err("OneDrive 空间不足".into()),
        s => Err(format!("OneDrive 请求失败（HTTP {s}）")),
    }
}
async fn app_root(client: &Client, token: &str) -> Result<String, String> {
    let r = client
        .get(format!("{DRIVE}/special/approot"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(network)?;
    let body: Value = checked(r)?
        .json()
        .await
        .map_err(|_| "OneDrive 应用目录响应无效")?;
    body["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or("未找到 OneDrive 应用目录".into())
}

struct Drive {
    client: Client,
    token: String,
    base: String,
    root: String,
}
#[derive(Deserialize, PartialEq, Debug)]
struct Item {
    id: String,
    #[serde(rename = "eTag")]
    tag: String,
    size: usize,
}
impl Drive {
    async fn connect(dir: &Path, id: &str) -> Result<Self, String> {
        let client = client()?;
        let (root, token) = auth::credentials(dir, id, &client).await?;
        Ok(Self {
            client,
            token,
            base: DRIVE.into(),
            root,
        })
    }
    fn item(&self, id: &str) -> String {
        format!("{}/items/{}", self.base, id)
    }
    async fn get(&self, url: String) -> Result<Response, String> {
        self.client
            .get(url)
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(network)
    }
    async fn metadata(&self, path: &str) -> Result<Option<Item>, String> {
        let r = self
            .get(format!("{}:/{path}", self.item(&self.root)))
            .await?;
        if r.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let item: Item = checked(r)?
            .json()
            .await
            .map_err(|_| "OneDrive 文件信息无效")?;
        if item.tag.is_empty() || item.id.is_empty() {
            return Err("OneDrive 文件缺少版本信息".into());
        }
        Ok(Some(item))
    }
    async fn download(&self, file: &Item, max: usize) -> Result<Vec<u8>, String> {
        if file.size > max {
            return Err("OneDrive 文件超过大小限制".into());
        }
        let mut r = self.get(format!("{}/content", self.item(&file.id))).await?;
        // Graph issues a preauthenticated download URL. Never forward the Graph bearer token.
        if r.status() == StatusCode::FOUND {
            let url = r
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .filter(|s| s.starts_with("https://"))
                .ok_or("OneDrive 下载地址无效")?;
            r = self.client.get(url).send().await.map_err(network)?;
        }
        let mut r = checked(r)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(network)? {
            if bytes.len() + chunk.len() > file.size {
                return Err(CHANGED.into());
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() != file.size {
            return Err(CHANGED.into());
        }
        Ok(bytes)
    }
    async fn check(&self, name: &str, old: Option<&Item>) -> Result<(), String> {
        if self.metadata(name).await?.as_ref() != old {
            return Err(CHANGED.into());
        }
        Ok(())
    }
    async fn upload(&self, name: &str, bytes: Bytes, old: Option<&Item>) -> Result<Item, String> {
        self.check(name, old).await?;
        let (url, behavior) = match old {
            Some(file) => (
                format!("{}/createUploadSession", self.item(&file.id)),
                "replace",
            ),
            None => (
                format!("{}:/{name}:/createUploadSession", self.item(&self.root)),
                "fail",
            ),
        };
        let mut post = self.client.post(url).bearer_auth(&self.token);
        if let Some(file) = old {
            post = post.header("If-Match", &file.tag);
        }
        let r = post
            .json(&json!({"item":{"@microsoft.graph.conflictBehavior":behavior,"name":name}}))
            .send()
            .await
            .map_err(network)?;
        let session: Value = checked(r)?
            .json()
            .await
            .map_err(|_| "无法创建 OneDrive 上传会话")?;
        let url = session["uploadUrl"]
            .as_str()
            .filter(|s| {
                s.starts_with("https://") || (cfg!(test) && s.starts_with("http://127.0.0.1:"))
            })
            .ok_or("OneDrive 上传地址无效")?;
        let total = bytes.len();
        for offset in (0..total).step_by(CHUNK) {
            let end = (offset + CHUNK).min(total);
            if end == total && offset > 0 {
                self.check(name, old).await?;
            }
            let r = self
                .client
                .put(url)
                .header(
                    "Content-Range",
                    format!("bytes {offset}-{}/{total}", end - 1),
                )
                .body(bytes.slice(offset..end))
                .send()
                .await
                .map_err(network)?;
            let r = checked(r)?;
            if end == total {
                let file: Item = r.json().await.map_err(|_| "OneDrive 未确认上传完成")?;
                if file.size != total || file.tag.is_empty() {
                    return Err("OneDrive 上传大小或版本异常".into());
                }
                return Ok(file);
            }
            if r.status() != StatusCode::ACCEPTED {
                return Err("OneDrive 分片上传失败".into());
            }
        }
        Err("无法上传空文件".into())
    }

    async fn assets(&self) -> Result<(String, HashMap<String, usize>), String> {
        let folder = match self.metadata("assets").await? {
            Some(item) => item.id,
            None => {
                let r = self.client.post(format!("{}/children", self.item(&self.root)))
                    .bearer_auth(&self.token)
                    .json(&json!({"name":"assets","folder":{},"@microsoft.graph.conflictBehavior":"fail"}))
                    .send().await.map_err(network)?;
                let body: Value = checked(r)?
                    .json()
                    .await
                    .map_err(|_| "无法创建 OneDrive 图片目录")?;
                body["id"].as_str().ok_or("图片目录无效")?.to_owned()
            }
        };
        let mut files = HashMap::new();
        let mut next = Some(format!("{}/children?$select=name,size", self.item(&folder)));
        while let Some(url) = next {
            if !url.starts_with("https://graph.microsoft.com/")
                && !url.starts_with(&format!("{}/", self.base))
            {
                return Err("图片目录分页地址无效".into());
            }
            let page: Value = checked(self.get(url).await?)?
                .json()
                .await
                .map_err(|_| "无法列出 OneDrive 图片")?;
            for entry in page["value"].as_array().ok_or("图片列表无效")? {
                if let (Some(name), Some(size)) = (entry["name"].as_str(), entry["size"].as_u64()) {
                    files.insert(name.to_owned(), size as usize);
                }
            }
            next = page["@odata.nextLink"].as_str().map(String::from);
        }
        Ok((folder, files))
    }
    async fn upload_images(&self, dir: &Path, images: Vec<ImageRef>) -> Result<(), String> {
        if images.is_empty() {
            return Ok(());
        }
        let (folder, files) = self.assets().await?;
        let folder = self.item(&folder);
        stream::iter(images.into_iter().map(Ok::<_, String>))
            .try_for_each_concurrent(4, |image| {
                let folder = &folder;
                let files = &files;
                async move {
                    if let Some(size) = files.get(&image.hash) {
                        return if *size == image.size {
                            Ok(())
                        } else {
                            Err(format!("云端图片长度不匹配：{}", image.hash))
                        };
                    }
                    let data = image.bytes(dir).await?;
                    let r = self
                        .client
                        .put(format!(
                            "{folder}:/{}:/content?@microsoft.graph.conflictBehavior=fail",
                            image.hash
                        ))
                        .bearer_auth(&self.token)
                        .header("Content-Type", "application/octet-stream")
                        .body(data)
                        .send()
                        .await
                        .map_err(network)?;
                    checked(r)?;
                    Ok(())
                }
            })
            .await
    }
}

pub async fn fetch_image(dir: &Path, id: &str, image: &ImageRef) -> Result<Vec<u8>, String> {
    let drive = Drive::connect(dir, id).await?;
    let file = drive
        .metadata(&format!("assets/{}", image.hash))
        .await?
        .ok_or("OneDrive 中没有此图片")?;
    drive.download(&file, image.size).await
}

fn clock(file: &Item, time: i64, bytes: &[u8]) -> Value {
    let mut value = sync_decision::snapshot_clock(
        time,
        bytes.len() as u64,
        ring::digest::digest(&ring::digest::SHA256, bytes),
    );
    value["etag"] = json!(file.tag);
    value
}

pub async fn sync(
    app: &tauri::AppHandle,
    storage: &HashMap<String, String>,
    id: &str,
    mode: &str,
    expected: Option<i64>,
) -> crate::cloud::Outcome {
    let dir = crate::data_dir(app)?;
    let drive = Drive::connect(&dir, id).await?;
    let mut restored = false;
    let result = sync_location(
        &drive,
        &dir,
        mode,
        expected,
        || crate::database(app),
        |path| {
            restored = path.is_none();
            crate::save_sync_backup(app, storage, path)
        },
        |message| {
            let _ = app.emit("cloud-sync-progress", json!({"message":message}));
        },
    )
    .await;
    if restored && result.is_ok() {
        let _ = app.emit("collection-changed", ());
    }
    result
}

async fn sync_location(
    drive: &Drive,
    dir: &Path,
    mode: &str,
    expected: Option<i64>,
    database: impl Fn() -> Result<rusqlite::Connection, String>,
    mut backup: impl FnMut(Option<&Path>) -> Result<(), String>,
    progress: impl Fn(&str),
) -> crate::cloud::Outcome {
    progress("正在检查 OneDrive 备份");
    let observer = database()?;
    let version = crate::database_version(&observer).map_err(|e| e.to_string())?;
    let local: i64 = observer
        .query_row("SELECT updated_ms FROM sync_clock WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(|_| "本地更新时间无效")?;
    if expected.is_some_and(|t| t != local) {
        return Err("主库同步后本地数据已变化，请重新同步".into());
    }
    let temp = tempfile::tempdir_in(dir).map_err(|_| "无法创建同步目录")?;
    let remote_path = temp.path().join("remote.db");
    let local_path = temp.path().join("local.db");
    let file = drive.metadata(DB).await?;
    let record = drive.metadata(CLOCK).await?;
    let previous = match record.as_ref() {
        Some(_) if file.is_none() => {
            return Err("OneDrive 缺少数据库，已停止同步。请先在回收站恢复 pagehub.db。".into())
        }
        Some(item) => serde_json::from_slice::<Value>(&drive.download(item, 65536).await?).ok(),
        None => None,
    };
    // The DB is authoritative after an interrupted clock upload. Only skip downloading
    // unchanged content when the record is bound to this exact Graph version.
    let mut repaired = None;
    let remote = if let Some(db) = &file {
        let cached = previous
            .as_ref()
            .filter(|v| v["version"] == 2 && v["etag"] == db.tag && v["database_size"] == db.size);
        if cached.is_some_and(|v| v["updated_ms"] == local) {
            Some(local)
        } else {
            progress("正在下载并校验 OneDrive 数据库");
            let bytes = drive.download(db, MAX_DB).await?;
            fs::write(&remote_path, &bytes).map_err(|_| "无法保存 OneDrive 临时快照")?;
            let time = crate::baidu_auth::snapshot_time(&remote_path)?;
            let value = clock(db, time, &bytes);
            if cached.is_some_and(|v| v != &value) {
                return Err("OneDrive 同步记录与数据库校验不一致，已停止同步".into());
            }
            if cached.is_none() {
                repaired = Some(value);
            }
            Some(time)
        }
    } else {
        None
    };
    let decision = sync_decision::decide(local, remote, file.is_some())?;
    if crate::database_version(&observer).map_err(|e| e.to_string())? != version {
        return Err(LOCAL_CHANGED.into());
    }
    match sync_decision::allow_mode(decision, mode)? {
        None => Ok(("当前同步方向不允许覆盖较旧的一端，已跳过".into(), None)),
        Some(SyncDecision::Unchanged) => {
            if mode != "pull" {
                let images = image_store::refs(&observer, None)?;
                drive.upload_images(dir, images).await?;
            }
            drive.check(DB, file.as_ref()).await?;
            if mode != "pull" {
                if let Some(value) = repaired {
                    drive
                        .upload(CLOCK, Bytes::from(value.to_string()), record.as_ref())
                        .await?;
                }
            }
            Ok(("本地与 OneDrive 已是最新".into(), Some(local)))
        }
        Some(SyncDecision::Upload) => {
            crate::local_backup::snapshot(&observer, &local_path)?;
            if crate::baidu_auth::snapshot_time(&local_path)? != local {
                return Err(LOCAL_CHANGED.into());
            }
            if expected.is_none() {
                backup(Some(&local_path))?;
            }
            progress("正在补齐 OneDrive 图片");
            drive
                .upload_images(dir, image_store::snapshot_refs(&local_path)?)
                .await?;
            let bytes = Bytes::from(fs::read(&local_path).map_err(|_| "无法读取本地快照")?);
            if bytes.len() > MAX_DB {
                return Err("OneDrive 数据库超过 512 MiB".into());
            }
            drive.check(CLOCK, record.as_ref()).await?;
            if crate::database_version(&observer).map_err(|e| e.to_string())? != version {
                return Err(LOCAL_CHANGED.into());
            }
            progress("正在上传 OneDrive 数据库");
            let uploaded = drive.upload(DB, bytes.clone(), file.as_ref()).await?;
            let value = clock(&uploaded, local, &bytes);
            drive.check(DB, Some(&uploaded)).await?;
            drive
                .upload(CLOCK, Bytes::from(value.to_string()), record.as_ref())
                .await?;
            Ok(("已同步到 OneDrive".into(), Some(local)))
        }
        Some(SyncDecision::Download) => {
            progress("正在备份并还原本地数据库");
            let staged = image_store::prepare_restore(&remote_path, dir)?;
            drive.check(DB, file.as_ref()).await?;
            backup(None)?;
            let mut target = database()?;
            crate::local_backup::preserve_ai(&staged, &target)?;
            if crate::database_version(&observer).map_err(|e| e.to_string())? != version {
                return Err(LOCAL_CHANGED.into());
            }
            let copy =
                rusqlite::backup::Backup::new(&staged, &mut target).map_err(|e| e.to_string())?;
            copy.run_to_completion(128, Duration::from_millis(50), None)
                .map_err(|e| e.to_string())?;
            Ok(("已从 OneDrive 还原，还原前数据已备份".into(), remote))
        }
    }
}

#[cfg(test)]
mod tests;
