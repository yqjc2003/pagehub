mod cleanup;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tauri::Emitter;

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub url: String, pub username: String, pub password: String,
    #[serde(default)] pub allow_invalid_cert: bool,
    #[serde(default = "default_mode")] pub mode: String
}
fn default_mode() -> String { "push".into() }
fn network_error(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut message = error.to_string();
    let mut cause = std::error::Error::source(&error);
    while let Some(err) = cause { message.push_str(": "); message.push_str(&err.to_string()); cause = err.source(); }
    if message.len() > 400 { message.truncate(400); }
    format!("无法连接 WebDAV：{message}。请检查内网、端口和 HTTPS 证书")
}
fn endpoint(raw: &str) -> Result<url::Url, String> {
    let mut url = url::Url::parse(raw.trim()).map_err(|_| "WebDAV 地址无效")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() { return Err("请输入不含账号、查询参数或片段的 HTTP(S) 目录地址".into()); }
    if !url.path().ends_with('/') { let p = format!("{}/", url.path()); url.set_path(&p); }
    Ok(url)
}
fn client(config: &Config) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).connect_timeout(std::time::Duration::from_secs(8)).timeout(std::time::Duration::from_secs(300)).danger_accept_invalid_certs(config.allow_invalid_cert);
    if endpoint(&config.url)?.host_str().and_then(|h| h.parse::<std::net::IpAddr>().ok()).is_some_and(|ip| match ip { std::net::IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(), std::net::IpAddr::V6(v) => v.is_loopback() || v.is_unique_local() }) { builder = builder.no_proxy(); }
    builder.build().map_err(|_| "无法创建网络连接".into())
}
fn remote_directory(raw: &str) -> Result<url::Url, String> {
    endpoint(raw)?.join("app/pagehub/").map_err(|_| "WebDAV 备份目录无效".into())
}
const LEGACY_DIRECTORY: &str = "app/catchlinger/";

async fn ensure_directories(client: &reqwest::Client, config: &Config) -> Result<url::Url, String> {
    let base = endpoint(&config.url)?;
    for part in ["app/", "app/pagehub/"] {
        let url = base.join(part).map_err(|_| "WebDAV 备份目录无效")?;
        let check = client.request(reqwest::Method::from_bytes(b"PROPFIND").unwrap(), url.clone())
            .basic_auth(&config.username, Some(&config.password)).header("Depth", "0")
            .send().await.map_err(network_error)?;
        if check.status().is_success() { continue; }
        if check.status() != reqwest::StatusCode::NOT_FOUND {
            return Err(format!("检查 WebDAV 目录 {} 失败：HTTP {}", url.path(), check.status()));
        }
        if config.mode == "pull" { return Err(format!("WebDAV 目录 {} 不存在；只读模式不会创建目录", url.path())); }
        let response = client.request(reqwest::Method::from_bytes(b"MKCOL").unwrap(), url.clone())
            .basic_auth(&config.username, Some(&config.password)).send().await.map_err(network_error)?;
        if !response.status().is_success() {
            return Err(format!("创建 WebDAV 目录 {} 失败：HTTP {}，请检查目录权限", url.path(), response.status()));
        }
    }
    remote_directory(&config.url)
}
fn status_error(status: reqwest::StatusCode) -> String { format!("WebDAV 请求失败：HTTP {status}") }
async fn probe(client: &reqwest::Client, config: &Config) -> Result<(), String> {
    let response = client.request(reqwest::Method::from_bytes(b"PROPFIND").unwrap(), endpoint(&config.url)?)
        .basic_auth(&config.username, Some(&config.password)).header("Depth", "0").send().await.map_err(network_error)?;
    if !response.status().is_success() { return Err(status_error(response.status())); }
    Ok(())
}
pub(crate) async fn fetch_image(
    config: &Config,
    image: &crate::image_store::ImageRef,
) -> Result<Vec<u8>, String> {

    read_image(&client(config)?, config, image, true).await
}

async fn read_image(client: &reqwest::Client, config: &Config, image: &crate::image_store::ImageRef, legacy_fallback: bool) -> Result<Vec<u8>, String> {
    let url = remote_directory(&config.url)?
        .join(&format!("assets/{}", image.hash))
        .map_err(|_| "图片路径无效")?;
    let get = |url| client.get(url).basic_auth(&config.username, Some(&config.password)).send();
    let mut res = get(url).await.map_err(network_error)?;
    if legacy_fallback && res.status() == reqwest::StatusCode::NOT_FOUND {
        let legacy = endpoint(&config.url)?.join(&format!("{LEGACY_DIRECTORY}assets/{}", image.hash)).map_err(|_| "图片路径无效")?;
        res = get(legacy).await.map_err(network_error)?;
    }
    if !res.status().is_success() {
        return Err(status_error(res.status()));
    }
    let mut bytes = Vec::with_capacity(image.size);
    while let Some(chunk) = res.chunk().await.map_err(network_error)? {
        if bytes.len() + chunk.len() > image.size {
            return Err("图片大小不匹配".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn upload_images(
    dir: &std::path::Path,
    client: &reqwest::Client,
    config: &Config,
    snapshot: &std::path::Path,
    deep: bool,
) -> Result<(), String> {
    let images = crate::image_store::snapshot_refs(snapshot)?;
    if images.is_empty() {
        return Ok(());
    }
    let directory = remote_directory(&config.url)?
        .join("assets/")
        .map_err(|_| "图片目录无效")?;
    let auth =
        |req: reqwest::RequestBuilder| req.basic_auth(&config.username, Some(&config.password));
    let status = auth(client.request(
        reqwest::Method::from_bytes(b"MKCOL").unwrap(),
        directory.clone(),
    ))
    .send()
    .await
    .map_err(network_error)?
    .status();
    if !status.is_success() && status != reqwest::StatusCode::METHOD_NOT_ALLOWED {
        return Err(status_error(status));
    }
    use futures_util::{stream, TryStreamExt};
    stream::iter(images.into_iter().map(Ok::<_, String>))
        .try_for_each_concurrent(6, |image| {
            let directory = &directory;
            async move {
                let url = directory.join(&image.hash).map_err(|_| "图片路径无效")?;
                let check = auth(client.head(url.clone()))
                    .send()
                    .await
                    .map_err(network_error)?;
                let mut put = auth(client.put(url.clone()));
                if check.status().is_success() {
                    let mismatch = check.headers().get(reqwest::header::CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<usize>().ok())
                        .is_some_and(|size| size != image.size);
                    if !deep && !mismatch { return Ok(()); }
                    let tag = check.headers().get(reqwest::header::ETAG)
                        .and_then(|v| v.to_str().ok()).filter(|s| s.starts_with('"') && s.ends_with('"'));
                    if !mismatch {
                        let bytes = read_image(client, config, &image, false).await?;
                        if image.verify(&bytes).is_ok() { return Ok(()); }
                    }
                    put = put.header(reqwest::header::IF_MATCH, tag.ok_or("WebDAV 未提供强 ETag，无法安全替换损坏图片")?);
                } else if check.status() == reqwest::StatusCode::NOT_FOUND {
                    put = put.header(reqwest::header::IF_NONE_MATCH, "*");
                } else {
                    return Err(status_error(check.status()));
                }
                let res = put.body(image.bytes(dir).await?)
                    .send()
                    .await
                    .map_err(network_error)?;
                if !res.status().is_success() {
                    return Err(status_error(res.status()));
                }
                if deep || check.status().is_success() { image.verify(&read_image(client, config, &image, false).await?)?; }
                Ok(())
            }
        })
        .await
}

pub async fn validate(config:&mut Config, old:Option<&Config>)->Result<(),String>{
    config.url = endpoint(&config.url)?.to_string();
    config.username = config.username.trim().to_string();
    if config.username.is_empty(){return Err("请输入用户名".into());}
    if config.password.is_empty(){
        config.password = old.filter(|o|o.url==config.url && o.username==config.username)
            .ok_or("新增位置或修改地址、用户名时请输入密码")?.password.clone();
    }
    probe(&client(config)?,config).await
}

// Only finalize the exact reservation that preceded the database write.
async fn publish_clock(client:&reqwest::Client,config:&Config,db:&url::Url,time:i64,bytes:&[u8],etag:Option<&str>,expected:&serde_json::Value,state:&str)->Result<(),String>{
    let mut value=crate::sync_decision::snapshot_clock(time, bytes.len() as u64, ring::digest::digest(&ring::digest::SHA256, bytes));
    value["state_sha256"]=state.into();
    if let Some(tag)=etag.filter(|tag|!tag.starts_with("W/")) {value["etag"]=tag.into();}
    let (old,tag)=read_record(client,config,db).await?.ok_or(crate::sync_pair::MISSING)?;
    if old==value {return Ok(())}
    if &old!=expected {return Err("同步记录已变化，请重新同步".into())}
    replace_record(client,config,db,tag.as_deref().ok_or("同步记录缺少强 ETag")?,&value).await
}

async fn read_small(client: &reqwest::Client, config: &Config, url: url::Url, max: usize) -> Option<Vec<u8>> {
    let mut response = client.get(url).basic_auth(&config.username, Some(&config.password))
        .send().await.ok()?.error_for_status().ok()?;
    if response.content_length().is_some_and(|n| n > max as u64) {return None;}
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > max {return None;}
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

type Record=(serde_json::Value,Option<String>);
async fn read_record(client:&reqwest::Client,config:&Config,url:&url::Url)->Result<Option<Record>,String>{
    let mut response=client.get(url.join("pagehub.sync.json").map_err(|e|e.to_string())?)
        .basic_auth(&config.username,Some(&config.password)).send().await.map_err(network_error)?;
    if response.status()==reqwest::StatusCode::NOT_FOUND {return Ok(None)}
    if !response.status().is_success(){return Err(status_error(response.status()))}
    let etag=response.headers().get(reqwest::header::ETAG).and_then(|v|v.to_str().ok()).filter(|s|s.starts_with('"')).map(str::to_owned);
    let mut bytes=Vec::new();
    while let Some(part)=response.chunk().await.map_err(network_error)? {
        if bytes.len()+part.len()>65536{return Err(crate::sync_batch::INVALID.into())}
        bytes.extend_from_slice(&part);
    }
    let value=serde_json::from_slice(&bytes).map_err(|_|crate::sync_batch::INVALID)?;
    Ok(Some((value,etag)))
}

async fn replace_record(client:&reqwest::Client,config:&Config,url:&url::Url,tag:&str,next:&serde_json::Value)->Result<(),String>{
    let put=client.put(url.join("pagehub.sync.json").map_err(|e|e.to_string())?)
        .basic_auth(&config.username,Some(&config.password))
        .header(reqwest::header::IF_MATCH,tag).json(next).send().await.map_err(network_error)?;
    if !put.status().is_success(){return Err(status_error(put.status()))}
    if read_record(client,config,url).await?.as_ref().map(|r|&r.0)!=Some(next) {
        return Err(crate::sync_writer::BUSY.into())
    }
    Ok(())
}

async fn bound(client:&reqwest::Client,config:&Config,url:&url::Url,clock:&serde_json::Value)->bool {
    let Some(tag)=clock["etag"].as_str().filter(|t|t.starts_with('"')) else{return false};
    let Ok(head)=client.head(url.clone()).basic_auth(&config.username,Some(&config.password))
        .header(reqwest::header::IF_MATCH,tag).send().await else{return false};
    head.status().is_success() && head.headers().get(reqwest::header::ETAG).and_then(|v|v.to_str().ok())==Some(tag)
        && head.headers().get(reqwest::header::CONTENT_LENGTH).and_then(|v|v.to_str().ok()?.parse::<u64>().ok()).is_some_and(|n|n>0 && n<=512*1024*1024 && clock["database_size"]==n)
}

enum QuickCheck {
    Unchanged,
    Delta { time:i64, tag:String, hash:String, packet:Vec<u8> },
}

// Legacy clocks have no ETag. For them, and for any incomplete publication,
// continue to use the existing GET-and-validate path.
async fn try_delta(client: &reqwest::Client, config: &Config, url: &url::Url,
    plan: &crate::sync_decision::SyncPlan, local: i64, record:Option<&Record>, can_skip:bool,
) -> Option<QuickCheck> {
    let base=plan.delta_base(&config.mode,local)?;
    let clock=&record?.0;
    let tag=clock["etag"].as_str()?;
    let time=clock["updated_ms"].as_i64()?;
    let hash=clock["database_sha256"].as_str()?;
    let size=clock["database_size"].as_u64()?;
    let unchanged = plan.startup && time==local;
    if clock["version"]!=2 || clock.get("checkpoint_pending").is_some() || (!unchanged && time<=base) || !tag.starts_with('"') || !tag.ends_with('"') ||
        size==0 || size>512*1024*1024 {return None;}
    let remote=client.head(url.clone()).basic_auth(&config.username,Some(&config.password))
        .header(reqwest::header::IF_MATCH,tag).send().await.ok()?;
    if !remote.status().is_success() || remote.headers().get(reqwest::header::ETAG)?.to_str().ok()?!=tag ||
        remote.headers().get(reqwest::header::CONTENT_LENGTH)?.to_str().ok()?.parse::<u64>().ok()?!=size {return None;}
    let name=crate::sync_delta::name(hash)?;
    if unchanged {return can_skip.then_some(QuickCheck::Unchanged);}
    let packet=read_small(client,config,url.join(&name).ok()?,crate::sync_delta::MAX_BYTES).await?;
    Some(QuickCheck::Delta {time,tag:tag.to_owned(),hash:hash.to_owned(),packet})
}

pub async fn sync(app:tauri::AppHandle,local_storage:&HashMap<String,String>,config:Config,plan:&mut crate::sync_decision::SyncPlan)->crate::cloud::Outcome{
    let mut restored=false;
    let result=sync_location(&crate::data_dir(&app)?,config.clone(),plan,
        ||crate::database(&app), |path|{ restored=path.is_none(); crate::save_sync_backup(&app,local_storage,path) }).await;
    if result.is_ok() {
        if let Some(hash)=plan.checkpoint.as_deref() {
            crate::sync_cleanup::sweep(cleanup::sweep(&config,hash)).await;
        }
    }
    if restored && result.is_ok() {let _=app.emit("collection-changed", ());}
    result
}

pub(super) async fn sync_location(
    dir:&std::path::Path,config:Config,plan:&mut crate::sync_decision::SyncPlan,
    database:impl Fn()->Result<rusqlite::Connection,String>,
    mut backup_local:impl FnMut(Option<&std::path::Path>)->Result<(),String>
)->crate::cloud::Outcome {
    let client = client(&config)?;
    let url = remote_directory(&config.url)?.join("pagehub.db").map_err(|_| "WebDAV 地址无效")?;
    let get = |url| client.get(url).basic_auth(&config.username, Some(&config.password)).send();
    let remote_path = dir.join(format!(".webdav-{}.db", uuid::Uuid::new_v4()));
    let local_path = dir.join(format!(".webdav-local-{}.db", uuid::Uuid::new_v4()));
    let result = async {
        let observer = database()?;
        let version = crate::database_version(&observer).map_err(|e| e.to_string())?;
        let local_time: i64 = observer.query_row("SELECT updated_ms FROM sync_clock WHERE id=1", [], |r| r.get(0)).map_err(|_| "本地更新时间无效")?;
        let record=read_record(&client,&config,&url).await?;
        let mut batch=record.as_ref().map(|(v,_)|crate::sync_pair::parse(v)).transpose()?.flatten();
        let mut repaired=None;
        let mut staged=None;
        if let Some((value,tag))=&record {
            let candidate=crate::sync_batch::candidate(plan,&config.mode,local_time,value,batch.as_ref());
            if value.get("checkpoint_pending").is_none() && (batch.is_some() || (candidate && tag.is_some())) {
                if bound(&client,&config,&url,value).await {
                    if candidate && tag.is_some() {
                        let work=crate::sync_cleanup::workdir(dir).map_err(|e|e.to_string())?;
                        let fast=work.path().join("fast.db");
                        crate::local_backup::snapshot(&observer,&fast)?;
                        if let Some(next)=crate::sync_batch::prepare(&observer,plan,&fast,value) {
                            plan.accepted=crate::sync_pair::state(&next).map(str::to_owned);
                            backup_local(Some(&fast))?;
                            upload_images(dir,&client,&config,&fast,false).await?;
                            if !bound(&client,&config,&url,value).await {return Err("云端数据库已变化，请重试".into())}
                            replace_record(&client,&config,&url,tag.as_deref().unwrap(),&next).await?;
                            if !bound(&client,&config,&url,value).await {return Err("发布期间云端数据库发生变化，请重新同步".into())}
                            return Ok(("已增量上传到 WebDAV".into(),Some(local_time)));
                        }
                    }
                    if let Some(active)=batch.as_ref() {
                        if active.time==local_time && plan.can_skip(&observer,value) && !plan.both_changed(local_time,local_time,&config.mode) &&
                            (!plan.compact(batch.as_ref()) || config.mode=="pull") {
                            if plan.started.is_some_and(|t|t!=local_time) || crate::collection_clock(&observer)?!=local_time {return Err(crate::sync_decision::LOCAL_CHANGED.into())}
                            plan.accepted=record.as_ref().and_then(|r|crate::sync_pair::state(&r.0)).map(str::to_owned);
                            return Ok(("本地与 WebDAV 已是最新".into(),Some(local_time)));
                        }
                        if active.from_local(plan,&config.mode,&observer,&remote_path,local_time).is_ok() {
                            staged=Some((active.time,value["etag"].as_str().unwrap().to_owned()));
                        }
                    }
                }
                // HEAD is an optimization. On failure verify the actual GET
                // against the old checkpoint or the sealed replacement below.
            }
        }
        let delta = if staged.is_some(){staged} else {match crate::sync_delta::optional(try_delta(&client,&config,&url,plan,local_time,record.as_ref(),plan.startup && record.as_ref().is_some_and(|r|r.0["updated_ms"]==local_time && plan.can_skip(&observer,&r.0)))).await {
            Some(QuickCheck::Unchanged) => {
                if crate::database_version(&observer).map_err(|e|e.to_string())? != version || plan.started.is_some_and(|start|start!=local_time) {
                    return Err(crate::sync_decision::LOCAL_CHANGED.into());
                }
                plan.accepted=record.as_ref().and_then(|r|crate::sync_pair::state(&r.0)).map(str::to_owned);
                            return Ok(("本地与 WebDAV 已是最新".into(),Some(local_time)));
            }
            Some(QuickCheck::Delta{time,tag,hash,packet}) => {
                crate::sync_delta::stage_incoming(plan,&observer,&remote_path,&packet,local_time,time,&hash).ok().map(|_|(time,tag))
            }
            None => None,
        }};
        let incremental = delta.is_some();
        let (source,etag,remote_time) = if let Some((time,tag))=delta {
            (url.clone(),Some(tag),Some(time))
        } else {
            let mut source = url.clone();
            let mut response = get(source.clone()).await.map_err(network_error)?;
            if response.status().is_success() || response.status()==reqwest::StatusCode::NOT_FOUND {
                crate::sync_pair::check_presence(plan,response.status().is_success(),record.as_ref().map(|r|&r.0))?;
            }
            if response.status() == reqwest::StatusCode::NOT_FOUND && record.is_none() {
                let old = endpoint(&config.url)?.join(&format!("{LEGACY_DIRECTORY}catchlinger.db")).map_err(|_| "旧备份地址无效")?;
                response = get(old.clone()).await.map_err(network_error)?;
                if response.status().is_success() { source = old; }
            }
            let status = response.status();
            let etag = response.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_owned);
            if status != reqwest::StatusCode::NOT_FOUND && !status.is_success() { return Err(format!("读取 WebDAV 备份 GET {} 失败：HTTP {status}", url.path())); }
            if status.is_success() && etag.as_ref().is_none_or(|s| s.starts_with("W/")) { return Err("服务器未提供强 ETag，无法安全同步".into()); }
            let remote_time = if status.is_success() {
                if response.content_length().is_some_and(|n| n > 512 * 1024 * 1024) { return Err("云端数据库超过 512 MB".into()); }
                let bytes = response.bytes().await.map_err(|_| "下载 WebDAV 备份失败")?;
                if bytes.len() > 512 * 1024 * 1024 { return Err("云端数据库超过 512 MB".into()); }
                std::fs::write(&remote_path, &bytes).map_err(|_| "保存临时数据库失败")?;
                let mut time=crate::local_backup::snapshot_time(&remote_path)?;
                if let Some((value,_))=&record {
                    let hash=crate::sync_delta::hash(&bytes);
                    if crate::sync_pair::verify(value,&hash,bytes.len(),time)? || value["initializing"]==true {
                        let mut clock=crate::sync_decision::snapshot_clock(time,bytes.len() as u64,ring::digest::digest(&ring::digest::SHA256,&bytes));
                        clock["etag"]=serde_json::json!(etag);
                        repaired=Some(clock);
                        batch=None;
                    } else if let Some(active)=&batch {
                        active.from_checkpoint(&remote_path)?;
                        time=active.time;
                    }
                }
                Some(time)
            } else { None };
            (source,etag,remote_time)
        };
        if repaired.is_none() && record.as_ref().is_some_and(|(v,_)|
            v.get("checkpoint_pending").is_some() && v["checkpoint_writer"].as_str()
                .is_some_and(|t| !crate::sync_writer::expired(t.as_bytes()))) {
            return Err(crate::sync_writer::BUSY.into())
        }
        if let Some(active)=&batch {
            if remote_time!=Some(active.time){return Err(crate::sync_batch::INVALID.into())}
            plan.staged_hash=Some(active.head.clone());
        }
        if let Some(time)=remote_time {
            let metadata=repaired.as_ref().or_else(||record.as_ref().map(|r|&r.0)).unwrap_or(&serde_json::Value::Null);
            let state=crate::sync_pair::verified_state(metadata,&remote_path)?;
            plan.inspect(&observer,local_time,time,state)?;
        }
        let old_name = source != url;
        if crate::database_version(&observer).map_err(|e| e.to_string())? != version { return Err(crate::sync_decision::LOCAL_CHANGED.into()); }
        let legacy = if remote_time == Some(local_time) && config.mode != "pull" {
            let db = rusqlite::Connection::open_with_flags(&remote_path,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
            crate::image_store::legacy(&db)?
        } else { false };
        let decision=plan.decision(local_time, remote_time, &config.mode, legacy || old_name || (remote_time==Some(local_time) && !plan.both_changed(local_time,local_time,&config.mode) && plan.compact(batch.as_ref())))?;
        match decision {
            Some(crate::sync_decision::SyncDecision::Unchanged) if plan.startup => Ok(("本地与 WebDAV 已是最新".into(),Some(local_time))),
            Some(crate::sync_decision::SyncDecision::Unchanged) => {
                if config.mode != "pull" {
                    upload_images(&dir,&client,&config,&remote_path,!plan.automatic).await?;
                    if batch.is_none() {
                        let bytes=std::fs::read(&remote_path).map_err(|e|e.to_string())?;
                        let expected=&record.as_ref().ok_or(crate::sync_pair::MISSING)?.0;
                        publish_clock(&client,&config,&url,local_time,&bytes,etag.as_deref(),expected,plan.accepted.as_deref().ok_or(crate::sync_pair::INVALID)?).await?;
                        if !plan.automatic {plan.checkpoint=Some(crate::sync_delta::hash(&bytes));}
                    }
                }
                Ok(("本地与 WebDAV 已是最新".into(),Some(local_time)))
            },
            Some(crate::sync_decision::SyncDecision::Upload) => {
                if let Some(active)=&batch {active.verify(plan)?} else {plan.verify_publish(&remote_path)?;}
                crate::local_backup::snapshot(&observer, &local_path)?;
                if crate::local_backup::snapshot_time(&local_path)? != local_time || crate::database_version(&observer).map_err(|e| e.to_string())? != version { return Err(crate::sync_decision::LOCAL_CHANGED.into()); }
                if plan.replica.is_none() { backup_local(Some(&local_path))?; }
                ensure_directories(&client,&config).await?;
                upload_images(&dir,&client,&config,&local_path,!plan.automatic).await?;
                if (plan.resolution.is_some() || plan.replica_diverged) && remote_path.exists() {
                    let backups = dir.join("backups");
                    std::fs::create_dir_all(&backups).map_err(|e| e.to_string())?;
                    std::fs::copy(&remote_path, backups.join(format!("webdav-conflict-{}.db", uuid::Uuid::new_v4())))
                        .map_err(|e| format!("无法备份冲突的云端数据库：{e}"))?;
                }
                let bytes = axum::body::Bytes::from(std::fs::read(&local_path).map_err(|_| "读取快照失败")?);
                let mut request = client.put(url.clone()).basic_auth(&config.username, Some(&config.password)).header(reqwest::header::CONTENT_TYPE, "application/octet-stream");
                if old_name {
                    let check = client.head(source.clone()).basic_auth(&config.username, Some(&config.password)).header(reqwest::header::IF_MATCH, etag.as_deref().unwrap()).send().await.map_err(network_error)?;
                    if !check.status().is_success() || check.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()) != etag.as_deref() { return Err("旧版云端备份已变化，请重试".into()); }
                }
                let state=plan.upload_state(&local_path)?;
                let reserved=if let Some((value,tag))=&record {
                    if read_record(&client,&config,&url).await?!=record {return Err("同步记录已变化，请重新同步".into())}
                    if remote_time.is_none() {
                        if *value!=crate::sync_pair::initial(local_time,&bytes) {return Err(crate::sync_pair::MISSING.into())}
                        value.clone()
                    } else {
                        let seal=crate::sync_batch::Batch::seal(repaired.as_ref().unwrap_or(value),&crate::sync_delta::hash(&bytes));
                        replace_record(&client,&config,&url,tag.as_deref().ok_or("同步记录缺少强 ETag")?,&seal).await?;
                        seal
                    }
                } else {
                    let initial=crate::sync_pair::initial(local_time,&bytes);
                    let response=client.put(url.join("pagehub.sync.json").map_err(|e|e.to_string())?)
                        .basic_auth(&config.username,Some(&config.password))
                        .header(reqwest::header::IF_NONE_MATCH,"*").json(&initial).send().await.map_err(network_error)?;
                    if !response.status().is_success(){return Err(status_error(response.status()))}
                    initial
                };
                if read_record(&client,&config,&url).await?.as_ref().map(|r|&r.0)!=Some(&reserved) {
                    return Err(crate::sync_writer::BUSY.into())
                }
                request = match etag.filter(|_| !old_name) { Some(tag) => request.header(reqwest::header::IF_MATCH, tag), None => request.header(reqwest::header::IF_NONE_MATCH, "*") };
                let response = request.body(bytes.clone()).send().await.map_err(|_| "上传 WebDAV 备份失败")?;
                if !response.status().is_success() { return Err(format!("上传 WebDAV 备份 PUT {} 失败：HTTP {}", url.path(), response.status())); }
                let tag=response.headers().get(reqwest::header::ETAG).and_then(|v|v.to_str().ok());
                publish_clock(&client,&config,&url,local_time,&bytes,tag,&reserved,&state).await?;
                if remote_time.is_some(){plan.checkpoint=Some(crate::sync_delta::hash(&bytes));}
                let mut message = "已同步到 WebDAV".to_owned();
                if let Some((name,delta))=crate::sync_delta::outgoing(&observer,plan,&local_path,remote_time,&crate::sync_delta::hash(&bytes)) {
                    message.push_str(crate::sync_delta::publish(async {match url.join(&name) {
                        Ok(path) => client.put(path).basic_auth(&config.username,Some(&config.password))
                            .header(reqwest::header::IF_NONE_MATCH,"*").body(delta).send().await
                            .is_ok_and(|r|r.status().is_success()),
                        Err(_) => false,
                    }}).await);
                }
                Ok((message,Some(local_time)))
            },
            None => Ok(("当前同步方向不允许覆盖较旧的一端，已跳过".into(),None)),
            Some(crate::sync_decision::SyncDecision::Download | crate::sync_decision::SyncDecision::Merge) => {
                if old_name && client.head(url.clone()).basic_auth(&config.username, Some(&config.password)).send().await.map_err(network_error)?.status() != reqwest::StatusCode::NOT_FOUND { return Err("云端已出现 PageHub 备份，请重试".into()); }
                let check = if incremental { client.head(source) } else { client.get(source) }.basic_auth(&config.username, Some(&config.password)).header(reqwest::header::IF_MATCH, etag.as_ref().unwrap()).send().await.map_err(|_| "无法确认云端数据")?;

                if !check.status().is_success() || check.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()) != etag.as_deref() { return Err("云端数据已变化，请重试".into()); }
                if read_record(&client,&config,&url).await?!=record {return Err("同步记录已变化，请重新同步".into())}
                if decision==Some(crate::sync_decision::SyncDecision::Merge) {
                    return crate::sync_merge::merge(dir,plan,&observer,version,database()?,&remote_path);
                }
                backup_local(None)?;
                if crate::database_version(&observer).map_err(|e| e.to_string())? != version { return Err(crate::sync_decision::LOCAL_CHANGED.into()); }
                let staged = crate::image_store::prepare_restore(&remote_path,&dir)?;
                if crate::database_version(&observer).map_err(|e| e.to_string())? != version { return Err(crate::sync_decision::LOCAL_CHANGED.into()); }
                crate::sync_restore::cloud(observer, version, &staged)?;
                let message = if incremental { "已从 WebDAV 增量还原，还原前数据已备份" }
                    else { "已从 WebDAV 恢复，还原前数据已备份" };
                Ok((message.into(),remote_time))
            }
        }
    }.await;
    let _ = std::fs::remove_file(remote_path); let _ = std::fs::remove_file(local_path); result
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync_decision::SyncDecision;
    #[test]
    fn push_never_restores_a_newer_remote_snapshot() {
        let plan = || crate::sync_decision::SyncPlan { base: Some(1), ..Default::default() };
        assert_eq!(plan().decision(1, Some(2), "push", false).unwrap(), None);
        assert_eq!(plan().decision(2, Some(1), "push", false).unwrap(), Some(SyncDecision::Upload));
        assert_eq!(plan().decision(1, Some(2), "bidirectional", false).unwrap(), Some(SyncDecision::Download));
    }
    #[test]
    fn uploads_each_hash_once_and_recovers_verified_images_on_demand() {
        use axum::{body::Bytes, extract::State, http::{Method, StatusCode}, response::IntoResponse, routing::any, Router};
        use std::sync::{Arc,Mutex};
        #[derive(Default)]
        struct Remote { bytes: Vec<u8>, puts: usize, gets: usize }
        async fn serve(State(shared): State<Arc<Mutex<Remote>>>, method: Method, headers: axum::http::HeaderMap, bytes: Bytes) -> axum::response::Response {
            let mut remote = shared.lock().unwrap();
            match method {
                Method::HEAD if !remote.bytes.is_empty() => (StatusCode::OK,[("Content-Length",remote.bytes.len().to_string()),("ETag",String::from("\"img\""))]).into_response(),
                Method::PUT => {
                    if remote.bytes.is_empty() { assert_eq!(headers["if-none-match"],"*"); }
                    else { assert_eq!(headers["if-match"],"\"img\""); }
                    remote.bytes = bytes.to_vec(); remote.puts += 1; StatusCode::CREATED.into_response() }
                Method::GET => { remote.gets += 1; remote.bytes.clone().into_response() }
                m if m.as_str() == "MKCOL" => StatusCode::CREATED.into_response(),
                _ => StatusCode::NOT_FOUND.into_response()
            }
        }
        tauri::async_runtime::block_on(async {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let bytes = b"\x89PNG\r\n\x1a\n";
            let image = crate::image_store::save(&dir,"pic".into(),"image/png".into(),bytes).unwrap();
            let db_path = dir.join("snapshot.db");
            let db = rusqlite::Connection::open(&db_path).unwrap();
            crate::initialize_database(&db).unwrap();
            crate::image_store::insert(&db,crate::identity::ID1,&image).unwrap();
            crate::image_store::insert(&db,crate::identity::ID2,&image).unwrap();
            drop(db);
            let remote = Arc::new(Mutex::new(Remote::default()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = Config { url: format!("http://{}/",listener.local_addr().unwrap()), username: "test".into(), password: "test".into(), allow_invalid_cert: false, mode: "bidirectional".into() };
            let router = Router::new().fallback(any(serve)).with_state(remote.clone());
            let server = tokio::spawn(async move { axum::serve(listener,router).await.unwrap() });
            std::fs::write(dir.join("webdav.json"),serde_json::to_vec(&config).unwrap()).unwrap();
            for _ in 0..2 { upload_images(&dir,&client(&config).unwrap(),&config,&db_path,false).await.unwrap(); }
            assert_eq!(remote.lock().unwrap().puts,1);
            let file = dir.join("assets").join(&image.hash[..2]).join(&image.hash);
            std::fs::remove_file(&file).unwrap();
            let restored = crate::image_store::prepare_restore(&db_path,&dir).unwrap();
            assert_eq!(crate::image_store::refs(&restored,Some(crate::identity::ID2)).unwrap().len(),1);
            drop(restored);
            assert_eq!(remote.lock().unwrap().gets,0);
            assert_eq!(image.bytes(&dir).await.unwrap(),bytes);
            assert_eq!(image.bytes(&dir).await.unwrap(),bytes);
            assert_eq!(remote.lock().unwrap().gets,1);
            std::fs::remove_file(&file).unwrap();
            remote.lock().unwrap().bytes = vec![0;bytes.len()];
            assert!(image.bytes(&dir).await.is_err());
            assert!(!file.exists());
            image.store(&dir,bytes).unwrap();
            upload_images(&dir,&client(&config).unwrap(),&config,&db_path,true).await.unwrap();
            assert_eq!(remote.lock().unwrap().bytes,bytes);
            assert_eq!(remote.lock().unwrap().puts,2);
            server.abort();
            std::fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn validates_and_normalizes_directory_url() {
        assert_eq!(endpoint("https://192.168.31.168:5006").unwrap().as_str(), "https://192.168.31.168:5006/");
        assert!(endpoint("https://name:secret@example.com/").is_err());
        assert_eq!(remote_directory("https://192.168.31.168:5006/").unwrap().as_str(), "https://192.168.31.168:5006/app/pagehub/");
        assert_eq!(remote_directory("https://example.com/dav/").unwrap().as_str(), "https://example.com/dav/app/pagehub/");
    }
}

