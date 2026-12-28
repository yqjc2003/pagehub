pub mod auth;
mod cleanup;
pub(crate) mod retention;
use crate::{
    image_store::{self, ImageRef},
    sync_decision::{self, SyncDecision, SyncPlan, LOCAL_CHANGED},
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
const WRITER: &str = "pagehub.writer.lock";
const MAX_DB: usize = 512 * 1024 * 1024;
const CHUNK: usize = 5 * 1024 * 1024; // 16 x 320 KiB
                                      // Keep ordinary archive creation to one request. Larger transfers use resumable uploads.
const SINGLE_PUT: usize = 32 * 1024 * 1024;
const CHANGED: &str = "OneDrive 文件已变化，请重新同步";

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
#[derive(Clone, Deserialize, PartialEq, Debug)]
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
    async fn content(&self, file: &Item) -> Result<Response, String> {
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
        Ok(r)
    }
    async fn download(&self, file: &Item, max: usize) -> Result<Vec<u8>, String> {
        if file.size > max {
            return Err("OneDrive 文件超过大小限制".into());
        }
        let mut r = checked(self.content(file).await?)?;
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
    async fn unlock(&self, owner: &Item) -> Result<(), String> {
        checked(
            self.client
                .delete(format!("{}:/{WRITER}", self.item(&self.root)))
                .bearer_auth(&self.token)
                .header("If-Match", &owner.tag)
                .send()
                .await
                .map_err(network)?,
        )?;
        Ok(())
    }

    // An upload session's original If-Match is not a lock on its last chunk.
    // Serialize the final publication and check both versions inside the lease.
    async fn publish<T>(
        &self,
        db: Option<&Item>,
        record: Option<&Item>,
        work: impl std::future::Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        use crate::sync_writer::{self, BUSY};
        if let Some(old) = self.metadata(WRITER).await? {
            if !sync_writer::expired(&self.download(&old, 128).await?) {
                return Err(BUSY.into());
            }
            self.unlock(&old).await?;
        }
        let ticket = sync_writer::ticket();
        let response = self
            .create_archive(WRITER, Bytes::from(ticket.clone()))
            .await?;
        if response.status() == StatusCode::CONFLICT {
            return Err(BUSY.into());
        }
        let receipt: Item = checked(response)?.json().await.map_err(|_| CHANGED)?;
        let owner = self.metadata(WRITER).await?.ok_or(CHANGED)?;
        if owner.id != receipt.id || self.download(&owner, 128).await? != ticket.as_bytes() {
            return Err(BUSY.into());
        }
        let result = tokio::time::timeout(sync_writer::WINDOW, async {
            self.check(DB, db).await?;
            self.check(CLOCK, record).await?;
            let value = work.await?;
            self.check(WRITER, Some(&owner)).await?;
            Ok(value)
        })
        .await
        .map_err(|_| "OneDrive 发布超时，请稍后重试")?;
        let _ = self.unlock(&owner).await;
        result
    }

    async fn upload(&self, name: &str, bytes: Bytes, old: Option<&Item>) -> Result<Item, String> {
        self.check(name, old).await?;
        let total = bytes.len();
        let r = self.upload_session(name, bytes, old).await?;
        let file: Item = checked(r)?
            .json()
            .await
            .map_err(|_| "OneDrive 未确认上传完成")?;
        if file.size != total || file.tag.is_empty() || file.id.is_empty() {
            return Err("OneDrive 上传大小或版本异常".into());
        }
        if name == DB || name == CLOCK {
            self.check(name, Some(&file)).await?;
        }
        Ok(file)
    }

    async fn upload_session(
        &self,
        name: &str,
        bytes: Bytes,
        old: Option<&Item>,
    ) -> Result<Response, String> {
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
            .json(&json!({"item":{"@microsoft.graph.conflictBehavior":behavior,"name":name.rsplit('/').next().unwrap()}}))
            .send()
            .await
            .map_err(network)?;
        if !r.status().is_success() {
            return Ok(r);
        }
        let session: Value = r.json().await.map_err(|_| "无法创建 OneDrive 上传会话")?;
        let url = session["uploadUrl"]
            .as_str()
            .filter(|s| {
                s.starts_with("https://") || (cfg!(test) && s.starts_with("http://127.0.0.1:"))
            })
            .ok_or("OneDrive 上传地址无效")?;
        let total = bytes.len();
        for offset in (0..total).step_by(CHUNK) {
            let end = (offset + CHUNK).min(total);
            // For creates the server enforces conflictBehavior=fail at commit.
            // Only replacements have an existing version to re-check here.
            if end == total && old.is_some() {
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
            if end == total || !r.status().is_success() {
                return Ok(r);
            }
            if r.status() != StatusCode::ACCEPTED {
                return Err("OneDrive 分片上传失败".into());
            }
        }
        Err("无法上传空文件".into())
    }

    async fn create_archive(&self, name: &str, bytes: Bytes) -> Result<Response, String> {
        if bytes.len() > SINGLE_PUT {
            return self.upload_session(name, bytes, None).await;
        }
        self.client
            .put(format!(
                "{}:/{name}:/content?@microsoft.graph.conflictBehavior=fail",
                self.item(&self.root)
            ))
            .bearer_auth(&self.token)
            .header("Content-Type", "application/octet-stream")
            .body(bytes)
            .send()
            .await
            .map_err(network)
    }

    // Verify the named file itself, independently of the upload response's eTag.
    // Compare as we stream, without allocating another database-sized buffer.
    async fn matches_archive(
        &self,
        name: &str,
        file: &Item,
        mut expected: &[u8],
    ) -> Result<bool, String> {
        if file.size != expected.len() {
            return Ok(false);
        }
        let response = self.content(file).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        let mut response = checked(response)?;
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            let Some(rest) = expected.strip_prefix(chunk.as_ref()) else {
                return Ok(false);
            };
            expected = rest;
        }
        Ok(expected.is_empty() && self.metadata(name).await?.as_ref() == Some(file))
    }

    // A path lookup can briefly lag a successful upload. Retry only verification,
    // never an unconditional write. The live DB still uses strict version checks.
    async fn verify_archive(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        for delay in [0, 250, 750, 1500] {
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            if let Some(file) = self.metadata(name).await? {
                if self.matches_archive(name, &file, bytes).await? {
                    return Ok(());
                }
            }
        }
        Err(format!("未能确认历史文件 {name} 的内容与旧库一致"))
    }

    async fn archive_database(&self, time: i64, path: &Path) -> Result<(), String> {
        let bytes = Bytes::from(fs::read(path).map_err(|_| "无法读取 OneDrive 旧快照")?);
        let mut conflicts = 0;
        for number in 1..=u32::MAX {
            let suffix = if number == 1 {
                String::new()
            } else {
                format!("_{number}")
            };
            let name = sync_decision::dated_archive_path(DB, time, &suffix)?;
            if let Some(existing) = self
                .metadata(&name)
                .await
                .map_err(|e| format!("查询 {name} 失败，{e}"))?
            {
                if self.matches_archive(&name, &existing, &bytes).await? {
                    return Ok(());
                }
                continue;
            }
            let r = self
                .create_archive(&name, bytes.clone())
                .await
                .map_err(|e| format!("上传 {name} 失败，{e}"))?;
            if matches!(
                r.status(),
                StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED
            ) {
                // A concurrent create (or a reserved name) isn't a live DB conflict.
                if let Some(file) = self.metadata(&name).await? {
                    if self.matches_archive(&name, &file, &bytes).await? {
                        return Ok(());
                    }
                }
                conflicts += 1;
                if conflicts >= 3 {
                    return Err(format!(
                        "连续 3 次创建历史文件冲突，最后一次为 {name}（HTTP {}）",
                        r.status()
                    ));
                }
                continue;
            }
            checked(r).map_err(|e| format!("创建 {name} 失败，{e}"))?;
            return self
                .verify_archive(&name, &bytes)
                .await
                .map_err(|e| format!("回读历史备份失败，{e}"));
        }
        Err("OneDrive 历史备份数量过多".into())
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
    async fn verified_image(
        &self,
        dir: Option<&Path>,
        image: &ImageRef,
    ) -> Result<Vec<u8>, String> {
        let path = format!("assets/{}", image.hash);
        let old = self.metadata(&path).await?;
        let reason = match &old {
            Some(file) if file.size == image.size => {
                let bytes = self.download(file, image.size).await?;
                self.check(&path, Some(file)).await?;
                match image.verify(&bytes) {
                    Ok(()) => return Ok(bytes),
                    Err(error) => error,
                }
            }
            Some(_) => "图片大小不匹配".to_owned(),
            None => "OneDrive 中没有此图片".to_owned(),
        };
        let dir = dir.ok_or_else(|| reason.clone())?;
        let bytes = image
            .bytes(dir)
            .await
            .map_err(|e| format!("{reason}，没有可用的修复副本：{e}"))?;
        if old.is_none() && self.metadata("assets").await?.is_none() {
            self.assets().await?;
        }
        let file = self.upload(&path, Bytes::from(bytes), old.as_ref()).await?;
        let data = self.download(&file, image.size).await?;
        image.verify(&data)?;
        self.check(&path, Some(&file)).await?;
        Ok(data)
    }

    async fn upload_images(
        &self,
        dir: &Path,
        images: Vec<ImageRef>,
        deep: bool,
    ) -> Result<(), String> {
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
                    if deep
                        || files
                            .get(&image.hash)
                            .is_some_and(|size| *size != image.size)
                    {
                        return self.verified_image(Some(dir), &image).await.map(|_| ());
                    }
                    if files.contains_key(&image.hash) {
                        return Ok(());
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
    plan: &mut SyncPlan,
) -> crate::cloud::Outcome {
    let dir = crate::data_dir(app)?;
    let drive = Drive::connect(&dir, id).await?;
    let mut restored = false;
    let result = sync_location(
        &drive,
        &dir,
        mode,
        plan,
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
    if result.is_ok() {
        if let Some(hash) = plan.checkpoint.as_deref() {
            crate::sync_cleanup::sweep(drive.sweep(hash)).await;
        }
    }
    if restored && result.is_ok() {
        let _ = app.emit("collection-changed", ());
    }
    result
}

async fn sync_location(
    drive: &Drive,
    dir: &Path,
    mode: &str,
    plan: &mut SyncPlan,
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
    let temp = crate::sync_cleanup::workdir(dir).map_err(|_| "无法创建同步目录")?;
    let remote_path = temp.path().join("remote.db");
    let local_path = temp.path().join("local.db");
    let file = drive.metadata(DB).await?;
    let record = drive.metadata(CLOCK).await?;
    let previous = match record.as_ref() {
        Some(item) => Some(
            serde_json::from_slice::<Value>(&drive.download(item, 65536).await?)
                .map_err(|_| crate::sync_batch::INVALID)?,
        ),
        None => None,
    };
    crate::sync_pair::check_presence(plan, file.is_some(), previous.as_ref())?;
    let mut batch = previous
        .as_ref()
        .map(crate::sync_pair::parse)
        .transpose()?
        .flatten();
    let mut repaired = None;
    let mut verified = None;
    if let (Some(db), Some(value)) = (&file, previous.as_ref()) {
        let bound = value["etag"] == db.tag && value["database_size"] == db.size;
        if !bound || value.get("checkpoint_pending").is_some() {
            let bytes = drive.download(db, MAX_DB).await?;
            fs::write(&remote_path, &bytes).map_err(|e| e.to_string())?;
            let time = crate::local_backup::snapshot_time(&remote_path)?;
            let actual = clock(db, time, &bytes);
            if crate::sync_pair::verify(
                value,
                actual["database_sha256"].as_str().unwrap(),
                bytes.len(),
                time,
            )? {
                batch = None;
            }
            if let Some(active) = &batch {
                active.from_checkpoint(&remote_path)?;
                plan.staged_hash = Some(active.head.clone());
                verified = Some(active.time);
            } else {
                repaired = Some(actual);
                verified = Some(time);
            }
        }
        if bound && crate::sync_batch::candidate(plan, mode, local, value, batch.as_ref()) {
            let fast = temp.path().join("fast.db");
            crate::local_backup::snapshot(&observer, &fast)?;
            if let Some(next) = crate::sync_batch::prepare(&observer, plan, &fast, value) {
                plan.accepted = crate::sync_pair::state(&next).map(str::to_owned);
                backup(Some(&fast))?;
                drive
                    .upload_images(dir, image_store::snapshot_refs(&fast)?, false)
                    .await?;
                drive.check(DB, file.as_ref()).await?;
                drive
                    .publish(
                        file.as_ref(),
                        record.as_ref(),
                        drive.upload(CLOCK, Bytes::from(next.to_string()), record.as_ref()),
                    )
                    .await?;
                drive.check(DB, file.as_ref()).await?;
                return Ok(("已增量上传到 OneDrive".into(), Some(local)));
            }
        }
    }
    let mut incremental = false;
    let remote = if verified.is_some() {
        verified
    } else if let Some(active) = batch.as_ref() {
        let db = file.as_ref().ok_or(crate::sync_batch::INVALID)?;
        let unchanged = active.time == local
            && plan.can_skip(&observer, previous.as_ref().unwrap())
            && !plan.both_changed(local, local, mode)
            && (!plan.compact(batch.as_ref()) || mode == "pull");
        if !unchanged {
            incremental = active
                .from_local(plan, mode, &observer, &remote_path, local)
                .is_ok();
            if !incremental {
                fs::write(&remote_path, drive.download(db, MAX_DB).await?)
                    .map_err(|e| e.to_string())?;
                active.from_checkpoint(&remote_path)?;
            }
            plan.staged_hash = Some(active.head.clone());
        }
        Some(active.time)
    } else if let Some(db) = &file {
        let cached = previous.as_ref().filter(|v| {
            v["version"] == 2
                && v.get("checkpoint_pending").is_none()
                && v["etag"] == db.tag
                && v["database_size"] == db.size
        });
        // Only a clock tied to this exact driveItem can authorize a delta.
        let packet = crate::sync_delta::optional(async {
            let record = cached?;
            let time = record["updated_ms"].as_i64()?;
            let hash = record["database_sha256"].as_str()?;
            if !crate::sync_delta::eligible(plan, mode, local, time) {
                return None;
            }
            let name = crate::sync_delta::name(hash)?;
            let file = drive.metadata(&name).await.ok()??;
            let bytes = drive
                .download(&file, crate::sync_delta::MAX_BYTES)
                .await
                .ok()?;
            Some((time, hash, bytes))
        })
        .await;
        let staged = packet.and_then(|(time, hash, bytes)| {
            crate::sync_delta::stage_incoming(
                plan,
                &observer,
                &remote_path,
                &bytes,
                local,
                time,
                hash,
            )
            .ok()?;
            Some(time)
        });
        if staged.is_some() {
            incremental = true;
            staged
        } else if cached.is_some_and(|v| v["updated_ms"] == local && plan.can_skip(&observer, v))
            && !plan.both_changed(local, local, mode)
        {
            Some(local)
        } else {
            progress("正在下载并校验 OneDrive 数据库");
            let bytes = drive.download(db, MAX_DB).await?;
            fs::write(&remote_path, &bytes).map_err(|_| "无法保存 OneDrive 临时快照")?;
            let time = crate::local_backup::snapshot_time(&remote_path)?;
            let mut value = clock(db, time, &bytes);
            if let Some(state) = cached.and_then(crate::sync_pair::state) {
                value["state_sha256"] = state.into();
            }
            if cached != Some(&value) {
                return Err(crate::sync_pair::INVALID.into());
            }
            Some(time)
        }
    } else {
        None
    };
    if crate::database_version(&observer).map_err(|e| e.to_string())? != version {
        return Err(LOCAL_CHANGED.into());
    }
    if let (Some(time), Some(record)) = (remote, previous.as_ref()) {
        let state =
            crate::sync_pair::verified_state(repaired.as_ref().unwrap_or(record), &remote_path)?;
        if let Some(clock) = &mut repaired {
            clock["state_sha256"] = json!(state);
        }
        plan.inspect(&observer, local, time, state)?;
    }
    let decision = plan.decision(
        local,
        remote,
        mode,
        remote == Some(local)
            && !plan.both_changed(local, local, mode)
            && plan.compact(batch.as_ref()),
    )?;
    match decision {
        None => Ok(("当前同步方向不允许覆盖较旧的一端，已跳过".into(), None)),
        Some(SyncDecision::Unchanged) if plan.startup => {
            Ok(("本地与 OneDrive 已是最新".into(), Some(local)))
        }
        Some(SyncDecision::Unchanged) => {
            if mode != "pull" {
                let images = image_store::refs(&observer, None)?;
                drive.upload_images(dir, images, !plan.automatic).await?;
            }
            drive.check(DB, file.as_ref()).await?;
            if mode != "pull" {
                if !plan.automatic && batch.is_none() {
                    plan.checkpoint = repaired
                        .as_ref()
                        .or(previous.as_ref())
                        .and_then(|v| v["database_sha256"].as_str())
                        .map(str::to_owned);
                }
                if let Some(value) = repaired {
                    drive
                        .publish(
                            file.as_ref(),
                            record.as_ref(),
                            drive.upload(CLOCK, Bytes::from(value.to_string()), record.as_ref()),
                        )
                        .await?;
                }
            }
            Ok(("本地与 OneDrive 已是最新".into(), Some(local)))
        }
        Some(SyncDecision::Upload) => {
            if let Some(active) = &batch {
                active.verify(plan)?
            } else {
                plan.verify_publish(&remote_path)?;
            }
            crate::local_backup::snapshot(&observer, &local_path)?;
            if crate::local_backup::snapshot_time(&local_path)? != local {
                return Err(LOCAL_CHANGED.into());
            }
            if plan.replica.is_none() {
                backup(Some(&local_path))?;
            }
            progress("正在补齐 OneDrive 图片");
            drive
                .upload_images(
                    dir,
                    image_store::snapshot_refs(&local_path)?,
                    !plan.automatic,
                )
                .await?;
            if fs::metadata(&local_path)
                .map_err(|_| "无法读取本地快照")?
                .len()
                > MAX_DB as u64
            {
                return Err("OneDrive 数据库超过 512 MiB".into());
            }
            if let (Some(old), Some(time)) = (&file, remote) {
                drive.check(DB, Some(old)).await?;
                progress("正在归档 OneDrive 旧版数据库");
                drive
                    .archive_database(time, &remote_path)
                    .await
                    .map_err(|e| format!("OneDrive 历史备份失败，已停止覆盖：{e}"))?;
            }
            plan.upload_state(&local_path)?;
            let bytes = Bytes::from(fs::read(&local_path).map_err(|_| "无法读取本地快照")?);
            drive.check(CLOCK, record.as_ref()).await?;
            let value = drive
                .publish(file.as_ref(), record.as_ref(), async {
                    let mut record = record.clone();
                    // Reserve the clock before replacing its checkpoint. A concurrent
                    // incremental writer must see a new eTag even for the first edit.
                    if file.is_none() {
                        let initial = crate::sync_pair::initial(local, &bytes);
                        if let Some(value) = &previous {
                            if value != &initial {
                                return Err(crate::sync_pair::MISSING.into());
                            }
                        } else {
                            record = Some(
                                drive
                                    .upload(CLOCK, Bytes::from(initial.to_string()), None)
                                    .await?,
                            );
                        }
                    } else {
                        let seal = crate::sync_batch::Batch::seal(
                            repaired.as_ref().or(previous.as_ref()).unwrap(),
                            &crate::sync_delta::hash(&bytes),
                        );
                        record = Some(
                            drive
                                .upload(CLOCK, Bytes::from(seal.to_string()), record.as_ref())
                                .await?,
                        );
                    }
                    progress("正在上传 OneDrive 数据库");
                    let uploaded = drive.upload(DB, bytes.clone(), file.as_ref()).await?;
                    let mut value = clock(&uploaded, local, &bytes);
                    value["state_sha256"] = json!(plan.accepted);
                    drive.check(DB, Some(&uploaded)).await?;
                    drive
                        .upload(CLOCK, Bytes::from(value.to_string()), record.as_ref())
                        .await?;
                    drive.check(DB, Some(&uploaded)).await?;
                    Ok(value)
                })
                .await?;
            if remote.is_some() {
                plan.archived = true;
                plan.checkpoint = value["database_sha256"].as_str().map(str::to_owned);
            }
            let mut message = "已同步到 OneDrive".to_owned();
            if let Some((name, delta)) = crate::sync_delta::outgoing(
                &observer,
                plan,
                &local_path,
                remote,
                value["database_sha256"].as_str().unwrap_or_default(),
            ) {
                message.push_str(
                    crate::sync_delta::publish(async {
                        drive.upload(&name, Bytes::from(delta), None).await.is_ok()
                    })
                    .await,
                );
            }
            Ok((message, Some(local)))
        }
        Some(SyncDecision::Merge) => {
            drive.check(DB, file.as_ref()).await?;
            drive.check(CLOCK, record.as_ref()).await?;
            crate::sync_merge::merge(dir, plan, &observer, version, database()?, &remote_path)
        }
        Some(SyncDecision::Download) => {
            progress("正在备份并还原本地数据库");
            let staged = image_store::prepare_restore(&remote_path, dir)?;
            drive.check(DB, file.as_ref()).await?;
            drive.check(CLOCK, record.as_ref()).await?;
            backup(None)?;
            crate::sync_restore::cloud(observer, version, &staged)?;
            let message = if incremental {
                "已从 OneDrive 增量还原，还原前数据已备份"
            } else {
                "已从 OneDrive 还原，还原前数据已备份"
            };
            Ok((message.into(), remote))
        }
    }
}

#[cfg(test)]
mod tests;
