mod cleanup;
pub(crate) mod retention;
use crate::{local_backup::snapshot_time, sync_decision::dated_archive_path};
use serde::Serialize;
use std::{sync::Mutex, time::Duration};
use tauri::{Emitter, Manager};

// The session is deliberately ephemeral; an access token is a bearer credential.
static SESSION: Mutex<Option<Session>> = Mutex::new(None);
struct Session { state: String, edit: Option<crate::cloud::Edit> }

#[derive(Serialize)]
pub(crate) struct AuthorizationRequest { authorization_url: String }

#[tauri::command]
pub(crate) async fn baidu_begin_authorization(app: tauri::AppHandle, edit: crate::cloud::Edit) -> Result<AuthorizationRequest, String> {
    let config: serde_json::Value = serde_json::from_str(include_str!("../baidu-config.json"))
        .map_err(|_| "百度网盘配置文件无效")?;
    let app_key = config.get("app_key").and_then(|value| value.as_str()).filter(|value| !value.trim().is_empty()).ok_or("百度网盘配置缺少 AppKey")?;
    let state = uuid::Uuid::new_v4().to_string();
    let mut url = url::Url::parse("https://openapi.baidu.com/oauth/2.0/authorize").map_err(|_| "授权地址无效")?;
    url.query_pairs_mut().append_pair("response_type", "token").append_pair("client_id", app_key)
        .append_pair("redirect_uri", "oob").append_pair("scope", "basic,netdisk").append_pair("state", &state);
    *SESSION.lock().map_err(|_| "无法保存授权状态")? = Some(Session { state, edit: Some(edit) });
    if let Some(window) = app.get_webview_window("baidu-authorization") { let _ = window.destroy(); }
    let callback_app = app.clone();
    tauri::WebviewWindowBuilder::new(&app, "baidu-authorization", tauri::WebviewUrl::External(url.clone()))
        .title("百度网盘授权")
        .inner_size(900.0, 700.0)
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .on_download(|_, _| false)
        .on_navigation(move |url| {
            if url.host_str() == Some("openapi.baidu.com") && url.path().trim_end_matches('/') == "/oauth/2.0/login_success" {
                let result = baidu_finish_authorization(callback_app.clone(), url.as_str().to_string());
                let success = result.is_ok();
                let event = match result { Ok(()) => "ok".to_string(), Err(error) => error };
                let _ = callback_app.emit("baidu-authorization-result", event);
                // An authorization callback may fail (another transfer owns the
                // lock, for example). Do not dismiss the user's window on failure.
                if success { if let Some(window) = callback_app.get_webview_window("baidu-authorization") {
                    tauri::async_runtime::spawn(async move { let _ = window.close(); });
                } }
                return false;
            }
            matches!(url.scheme(), "http" | "https")
        })
        .build().map_err(|_| "无法打开百度授权窗口")?;
    Ok(AuthorizationRequest { authorization_url: url.into() })
}

#[tauri::command]
pub(crate) fn baidu_finish_authorization(app: tauri::AppHandle, callback_url: String) -> Result<(), String> {
    let url = url::Url::parse(callback_url.trim()).map_err(|_| "请粘贴完整的百度授权结果地址")?;
    if !matches!(url.scheme(), "https" | "http") || url.host_str() != Some("openapi.baidu.com") || url.path().trim_end_matches('/') != "/oauth/2.0/login_success" {
        return Err("授权结果地址不是百度的登录完成页面".into());
    }
    let fragment = url.fragment().ok_or("授权结果中没有令牌")?;
    let pairs: std::collections::HashMap<_, _> = url::form_urlencoded::parse(fragment.as_bytes()).into_owned().collect();
    let mut guard = SESSION.lock().map_err(|_| "无法保存授权状态")?;
    let session = guard.as_mut().ok_or("请先开始授权")?;
    if pairs.get("state") != Some(&session.state) { return Err("授权状态不匹配，请重新开始授权".into()); }
    let token = pairs.get("access_token").filter(|s| !s.is_empty()).ok_or("百度未返回访问令牌")?;
    let lifetime = pairs.get("expires_in").and_then(|v| v.parse::<i64>().ok()).filter(|v| *v > 0).ok_or("百度未返回有效的授权期限")?;
    let expires_at = chrono::Utc::now().timestamp().checked_add(lifetime).ok_or("授权期限无效")?;
    // Keep the state/edit available until the credential has actually been saved.
    let edit = session.edit.clone().ok_or("请重新开始授权")?;
    crate::cloud::authorized(&crate::data_dir(&app)?, edit, token.clone(), expires_at)?;
    *guard = None;
    Ok(())
}

#[tauri::command]
pub(crate) fn baidu_cancel_authorization(app: tauri::AppHandle) {
    if let Ok(mut guard) = SESSION.lock() { *guard = None; }
    if let Some(window) = app.get_webview_window("baidu-authorization") { let _ = window.close(); }
}

// 百度要求使用分片 MD5。采用本地系统提供的哈希实现，避免为上传引入服务端。
#[cfg(windows)]
fn md5_hex(bytes: &[u8]) -> Result<String, String> {
    use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_MD5_ALG_HANDLE};
    let mut digest = [0u8; 16];
    // The algorithm pseudo-handle is owned by Windows. The slices live through this call.
    unsafe { BCryptHash(BCRYPT_MD5_ALG_HANDLE, None, bytes, &mut digest) }.ok()
        .map_err(|e| format!("无法计算分片 MD5：{e}"))?;
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}
#[cfg(not(windows))]
fn md5_hex(_: &[u8]) -> Result<String, String> { Err("当前平台暂不支持上传".into()) }

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn computes_upload_chunk_md5() {
        assert_eq!(super::md5_hex(b"abc").unwrap(), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(super::md5_hex(b"").unwrap(), "d41d8cd98f00b204e9800998ecf8427e");
    }
    #[test]
    fn rejects_clock_for_different_cloud_file() {
        let file = super::CloudFile { fs_id: 7, size: 60, server_mtime: 12, md5: Some("abcd".into()) };
        let good = br#"{"version":1,"database_fs_id":7,"database_size":60,"database_server_mtime":12,"database_server_md5":"abcd","updated_ms":123}"#;
        assert_eq!(super::parse_remote_clock(good, &file).unwrap(), 123);
        let wrong = br#"{"version":1,"database_fs_id":8,"database_size":60,"database_server_mtime":12,"database_server_md5":"abcd","updated_ms":123}"#;
        assert!(super::parse_remote_clock(wrong, &file).is_err());
    }
}

async fn api_json(response: reqwest::Response) -> Result<serde_json::Value, String> {
    let status = response.status();
    let value: serde_json::Value = response.json().await.map_err(|_| "百度网盘返回了无效响应")?;
    if !status.is_success() { return Err(format!("百度网盘请求失败：HTTP {status}")); }
    if let Some(n) = value.get("errno").and_then(|v| v.as_i64()) { if n != 0 {
        if n == 20020 { return Err("百度网盘拒绝访问该路径（错误码 20020），请检查开放平台应用名称与授权目录是否一致".into()); }
        return Err(format!("百度网盘请求失败，错误码 {n}"));
    } }
    if value.get("error_code").is_some() { return Err("百度网盘授权或接口调用失败，请重新授权".into()); }
    Ok(value)
}

#[derive(Clone, Serialize)]
struct SyncProgress { message: String, percent: Option<u8> }

fn report_progress(app: &tauri::AppHandle, message: &str, percent: Option<u8>) {
    let _ = app.emit("cloud-sync-progress", SyncProgress { message: message.into(), percent });
}

fn report_optional(app: Option<&tauri::AppHandle>, message: &str, percent: Option<u8>) {
    if let Some(app) = app { report_progress(app, message, percent); }
}

async fn upload_bytes(app: Option<&tauri::AppHandle>, client: &reqwest::Client, token: &str, remote: &str, bytes: &[u8], expected: Option<&CloudFile>, file_api: &str, upload_api: &str) -> Result<u64, String> {
    let is_database = remote == CLOUD_PATH || (remote.starts_with("/apps/PageHub/pagehub-pending-") && remote.ends_with(".db"));
    let mut hashes = Vec::new();
    let count = bytes.chunks(4 * 1024 * 1024).len();
    if is_database { report_optional(app, "正在计算文件校验值", Some(0)); }
    for (index, chunk) in bytes.chunks(4 * 1024 * 1024).enumerate() {
        hashes.push(md5_hex(chunk)?);
        if is_database { report_optional(app, "正在计算文件校验值", Some((((index + 1) * 100) / count) as u8)); }
    }
    if hashes.is_empty() { return Err("数据库快照为空".into()); }
    let blocks = serde_json::to_string(&hashes).map_err(|_| "无法准备分片列表")?;
    let size = bytes.len().to_string();
    let pre = api_json(client.post(file_api)
        .query(&[("method", "precreate"), ("access_token", token)])
        .form(&[("path", remote), ("size", size.as_str()), ("isdir", "0"), ("autoinit", "1"), ("rtype", "0"), ("block_list", blocks.as_str())])
        .send().await.map_err(|_| "预上传请求失败")?).await.map_err(|e| format!("预上传 {remote} 失败：{e}"))?;
    let upload_id = pre.get("uploadid").and_then(|v| v.as_str()).ok_or("百度未返回上传标识")?;
    let needed = pre.get("block_list").and_then(|v| v.as_array()).ok_or("百度未返回分片列表")?;
    if is_database { report_optional(app, "正在上传数据库", Some(0)); }
    for (completed, part) in needed.iter().enumerate() {
        let index = part.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or("百度返回的分片编号无效")?;
        let start = index.checked_mul(4 * 1024 * 1024).ok_or("分片编号无效")?;
        if start >= bytes.len() { return Err("百度返回的分片编号超出范围".into()); }
        let chunk = &bytes[start..(start + 4 * 1024 * 1024).min(bytes.len())];
        let boundary = format!("pagehub{}", uuid::Uuid::new_v4().simple());
        let mut body = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"part\"\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
        body.extend_from_slice(chunk); body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let partseq = index.to_string();
        let response = api_json(client.post(upload_api)
            .query(&[("method", "upload"), ("access_token", token), ("type", "tmpfile"), ("path", remote), ("uploadid", upload_id), ("partseq", partseq.as_str())])
            .header(reqwest::header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}")).body(body)
            .send().await.map_err(|_| "上传分片失败")?).await.map_err(|e| format!("上传 {remote} 的分片失败：{e}"))?;
        if response.get("md5").and_then(|v| v.as_str()) != Some(hashes[index].as_str()) { return Err("上传分片校验失败".into()); }
        if is_database { report_optional(app, "正在上传数据库", Some((((completed + 1) * 100) / needed.len()) as u8)); }
    }
    if is_database { report_optional(app, "正在完成云端文件", None); }
    // An immutable image path has already been checked in the paginated inventory.
    // Creation uses rtype=0 and checks the returned path before the snapshot is published.
    if !remote.starts_with("/apps/PageHub/assets/") && find_cloud_file_at(client, token, remote, file_api).await?.as_ref() != expected { return Err("上传期间云端文件发生变化，请重试".into()); }
    let created = api_json(client.post(file_api)
        .query(&[("method", "create"), ("access_token", token)])
        .form(&[("path", remote), ("size", size.as_str()), ("isdir", "0"), ("rtype", "0"), ("uploadid", upload_id), ("block_list", blocks.as_str())])
        .send().await.map_err(|_| "创建云端文件失败")?).await.map_err(|e| format!("创建 {remote} 失败：{e}"))?;
    if created.get("path").and_then(|v| v.as_str()) != Some(remote) { return Err("百度未按固定名称保存文件，请检查网盘中的重复文件".into()); }
    created.get("fs_id").and_then(|v| v.as_u64()).ok_or("百度未返回已上传文件编号".into())
}

const CLOUD_PATH: &str = "/apps/PageHub/pagehub.db";
const CLOCK_PATH: &str = "/apps/PageHub/pagehub.sync.json";
const WRITER: &str = "/apps/PageHub/pagehub.writer.lock";
const LEGACY_DB: &str = "/apps/CatchLinger/catchlinger.db";
const LEGACY_CLOCK: &str = "/apps/CatchLinger/catchlinger.sync.json";
const FILE_API: &str = "https://pan.baidu.com/rest/2.0/xpan/file";
const UPLOAD_API: &str = "https://d.pcs.baidu.com/rest/2.0/pcs/superfile2";

#[derive(Clone, Debug, PartialEq, Eq)]
struct CloudFile { fs_id: u64, size: u64, server_mtime: i64, md5: Option<String> }

fn parse_remote_clock(bytes: &[u8], file: &CloudFile) -> Result<i64, String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| "云端时间文件无效")?;
    // Renaming a file may change its server timestamp without changing its
    // identity or contents; bind the clock to ID, size, and available MD5.
    if !matches!(value.get("version").and_then(|v| v.as_u64()),Some(1 | 2 | 3)) || value.get("database_fs_id").and_then(|v| v.as_u64()) != Some(file.fs_id) || value.get("database_size").and_then(|v| v.as_u64()) != Some(file.size) || value.get("database_server_md5").and_then(|v| v.as_str()) != file.md5.as_deref() { return Err(crate::sync_pair::INVALID.into()); }
    let time = value.get("updated_ms").and_then(|v| v.as_i64()).ok_or("云端时间文件缺少更新时间")?;
    if time < 0 { return Err("云端更新时间无效".into()); }
    Ok(time)
}

async fn find_cloud_file(client: &reqwest::Client, token: &str, path: &str) -> Result<Option<CloudFile>, String> {
    find_cloud_file_at(client, token, path, FILE_API).await
}

async fn find_cloud_file_at(client: &reqwest::Client, token: &str, path: &str, endpoint: &str) -> Result<Option<CloudFile>, String> {
    let mut start = 0usize;
    loop {
        let offset = start.to_string();
        let response = client.get(endpoint)
            .query(&[("method", "list"), ("access_token", token), ("dir", path.rsplit_once('/').ok_or("网盘路径无效")?.0), ("start", offset.as_str()), ("limit", "1000")])
            .send().await.map_err(|_| "无法读取网盘目录")?;
        let status = response.status();
        let value: serde_json::Value = response.json().await.map_err(|_| "网盘目录响应无效")?;
        let code = value.get("errno").and_then(|v| v.as_i64()).ok_or("网盘目录响应缺少状态")?;
        if status.is_success() && (code == -9 || (code == 20020 && path.starts_with("/apps/CatchLinger/"))) { return Ok(None); }
        if code == 20020 { return Err("百度网盘未授权 PageHub 目录，请核对开放平台应用的授权目录 /apps/PageHub".into()); }
        if !status.is_success() || code != 0 { return Err(format!("无法读取网盘目录，错误码 {code}")); }
        let list = value.get("list").and_then(|v| v.as_array()).ok_or("网盘目录响应缺少文件列表")?;
        for item in list {
            if item.get("path").and_then(|v| v.as_str()) == Some(path) {
                if item.get("isdir").and_then(|v| v.as_i64()) != Some(0) { return Err("云端同步路径不是文件".into()); }
                return Ok(Some(CloudFile { fs_id: item.get("fs_id").and_then(|v| v.as_u64()).ok_or("网盘文件编号无效")?, size: item.get("size").and_then(|v| v.as_u64()).ok_or("网盘文件大小无效")?, server_mtime: item.get("server_mtime").and_then(|v| v.as_i64()).ok_or("网盘文件时间无效")?, md5: item.get("md5").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string) }));
            }
        }
        if list.len() < 1000 { return Ok(None); }
        start = start.checked_add(list.len()).ok_or("网盘目录过大")?;
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SourceSnapshot {
    db: Option<CloudFile>,
    clock: Option<CloudFile>,
    old_name: bool,
}

async fn source_snapshot(client: &reqwest::Client, token: &str, api: &str) -> Result<SourceSnapshot, String> {
    for (db_path, clock_path, old_name) in [
        (CLOUD_PATH, CLOCK_PATH, false),
        ("/apps/PageHub/catchlinger.db", "/apps/PageHub/catchlinger.sync.json", true),
        (LEGACY_DB, LEGACY_CLOCK, true),
    ] {
        let db = find_cloud_file_at(client, token, db_path, api).await?;
        let clock = find_cloud_file_at(client, token, clock_path, api).await?;
        if db.is_some() != clock.is_some() {
            if old_name { return Err("旧版云端文件不完整，请先找回匹配的备份文件".into()); }
            return Err(crate::sync_pair::BAIDU_INCOMPLETE.into());
        }
        if db.is_some() { return Ok(SourceSnapshot { db, clock, old_name }); }
    }
    Ok(SourceSnapshot { db: None, clock: None, old_name: false })
}

async fn rename_cloud_file_at(client: &reqwest::Client, token: &str, source: &str, target: &str, expected: &CloudFile, endpoint: &str) -> Result<CloudFile, String> {
    const ROOT: &str = "/apps/PageHub/";
    let parent = if source.starts_with("/apps/PageHub/assets/") { "/apps/PageHub/assets/" } else { ROOT };
    let name = target.strip_prefix(parent).filter(|name| !name.is_empty() && !name.contains('/')).ok_or("网盘目标文件名无效")?;
    if source.strip_prefix(parent).is_none_or(|name| name.contains('/')) || source == target { return Err("网盘源文件名无效".into()); }
    if find_cloud_file_at(client, token, source, endpoint).await?.as_ref() != Some(expected) || find_cloud_file_at(client, token, target, endpoint).await?.is_some() {
        return Err("网盘文件已发生变化，已停止重命名".into());
    }
    let filelist = serde_json::json!([{ "path": source, "newname": name }]).to_string();
    let response = client.post(endpoint)
        .query(&[("method", "filemanager"), ("opera", "rename"), ("access_token", token)])
        .form(&[("async", "0"), ("filelist", filelist.as_str()), ("ondup", "fail")])
        .send().await;
    let request_result = match response {
        Ok(response) => api_json(response).await.and_then(|value| {
            if value.get("info").and_then(|v| v.as_array()).is_some_and(|items| items.iter().any(|item| item.get("errno").and_then(|v| v.as_i64()).is_some_and(|code| code != 0))) {
                Err("百度网盘重命名未成功".into())
            } else { Ok(()) }
        }),
        Err(_) => Err("百度网盘重命名请求失败".into()),
    };
    // A timeout can occur after the server has applied the rename. Check both
    // paths before deciding whether it succeeded or needs recovery.
    let old = find_cloud_file_at(client, token, source, endpoint).await?;
    let new = find_cloud_file_at(client, token, target, endpoint).await?;
    if old.is_none() && new.as_ref().is_some_and(|file| file.fs_id == expected.fs_id && file.size == expected.size) {
        return new.ok_or("网盘重命名结果无效".into());
    }
    request_result.map_err(|e| format!("重命名 {source} 为 {target} 失败：{e}"))?;
    Err("网盘重命名结果未能确认，请检查云端文件".into())
}

async fn delete_cloud_file_at(client: &reqwest::Client, token: &str, path: &str, expected: &CloudFile, endpoint: &str) -> Result<(), String> {
    if !path.strip_prefix("/apps/PageHub/").is_some_and(|name|
        crate::sync_cleanup::baidu_temp(name) || crate::sync_cleanup::delta(name).is_some()) {
        return Err("不允许删除此云端文件".into());
    }
    delete_verified_at(client,token,path,expected,endpoint).await
}

fn retiring(name:&str)->bool {
    name.strip_prefix("pagehub.retiring-").and_then(|s|s.strip_suffix(".tmp"))
        .is_some_and(|s|uuid::Uuid::parse_str(s).is_ok_and(|id|id.get_version_num()==4 && id.simple().to_string()==s))
}

// Never issue a path-based delete against a reusable archive name.
async fn delete_verified_at(client:&reqwest::Client,token:&str,path:&str,expected:&CloudFile,endpoint:&str)->Result<(),String>{
    if !path.strip_prefix("/apps/PageHub/").is_some_and(|name|crate::sync_cleanup::baidu_temp(name) ||
        crate::sync_cleanup::delta(name).is_some() || retiring(name)) {
        return Err("不允许删除此云端文件".into())
    }
    if find_cloud_file_at(client, token, path, endpoint).await?.as_ref() != Some(expected) {
        return Err("文件版本发生变化，未删除".into());
    }
    let filelist = serde_json::json!([path]).to_string();
    let result = match client.post(endpoint)
        .query(&[("method", "filemanager"), ("opera", "delete"), ("access_token", token)])
        .form(&[("async", "0"), ("filelist", filelist.as_str())])
        .send().await {
            Ok(response) => api_json(response).await.map(|_| ()),
            Err(_) => Err("删除网盘文件请求失败".into()),
        };
    if find_cloud_file_at(client, token, path, endpoint).await?.is_none() { return Ok(()); }
    result?;
    Err("网盘文件未能删除".into())
}

async fn restore_cloud_file_at(client: &reqwest::Client, token: &str, fixed: &str, archived: Option<(&str, &CloudFile)>, new_id: Option<u64>, suffix: &str, endpoint: &str) -> Result<(), String> {
    let current = find_cloud_file_at(client, token, fixed, endpoint).await?;
    if let Some(file) = current {
        if archived.is_some_and(|(_, old)| old.fs_id == file.fs_id) { return Ok(()); }
        if Some(file.fs_id) != new_id { return Err("固定文件已被其他设备更改".into()); }
        let saved_ms = file.server_mtime.checked_mul(1000).ok_or("网盘文件修改时间无效")?;
        let failed = if fixed == CLOCK_PATH {
            format!("/apps/PageHub/pagehub.sync-failed-{suffix}.tmp")
        } else { dated_archive_path(fixed, saved_ms, &format!("_未完成_{suffix}"))? };
        rename_cloud_file_at(client, token, fixed, &failed, &file, endpoint).await?;
    }
    if let Some((path, old)) = archived {
        let saved = find_cloud_file_at(client, token, path, endpoint).await?.ok_or("找不到原云端备份")?;
        if saved.fs_id != old.fs_id || saved.size != old.size { return Err("原云端备份已发生变化".into()); }
        rename_cloud_file_at(client, token, path, fixed, &saved, endpoint).await?;
    }
    Ok(())
}

// A stale release must never delete a new writer by its fixed path. Move
// the file out of the way and verify its identity before removing it.
async fn release_writer(client:&reqwest::Client,token:&str,api:&str,owner:&CloudFile)->Result<(),String>{
    let retired=format!("/apps/PageHub/pagehub.sync-pending-{}.tmp",uuid::Uuid::new_v4().simple());
    let moved=rename_cloud_file_at(client,token,WRITER,&retired,owner,api).await?;
    delete_cloud_file_at(client,token,&retired,&moved,api).await
}

async fn exclusive_publish<T>(client:&reqwest::Client,token:&str,api:&str,uploads:&str,
    work:impl std::future::Future<Output=Result<T,String>>)->Result<T,String>{
    use crate::sync_writer::{self,BUSY};
    if let Some(old)=find_cloud_file_at(client,token,WRITER,api).await? {
        if chrono::Utc::now().timestamp().saturating_sub(old.server_mtime)<1800 ||
            old.size>128 || !sync_writer::expired(&download_cloud(client,token,&old,None).await?) {
            return Err(BUSY.into())
        }
        release_writer(client,token,api,&old).await?;
    }
    let id=upload_bytes(None,client,token,WRITER,sync_writer::ticket().as_bytes(),None,api,uploads).await?;
    let owner=find_cloud_file_at(client,token,WRITER,api).await?.ok_or(BUSY)?;
    if owner.fs_id!=id {return Err(BUSY.into())}
    let result=tokio::time::timeout(sync_writer::WINDOW,work).await.map_err(|_|"百度网盘发布超时，请稍后重试")?;
    if find_cloud_file_at(client,token,WRITER,api).await?.as_ref()!=Some(&owner){return Err(BUSY.into())}
    let _=release_writer(client,token,api,&owner).await;
    result
}

// Only swap the bounded clock after all image uploads have finished.
// A failed rename must put the old clock back without touching pagehub.db.
async fn publish_batch_at(client:&reqwest::Client,token:&str,source:&SourceSnapshot,bytes:&[u8],api:&str,uploads:&str)->Result<(),String> {
    let suffix=uuid::Uuid::new_v4().simple().to_string();
    let pending=format!("/apps/PageHub/pagehub.sync-pending-{suffix}.tmp");
    let previous=format!("/apps/PageHub/pagehub.sync-previous-{suffix}.tmp");
    let old=source.clock.as_ref().ok_or("缺少同步记录")?;
    let id=upload_bytes(None,client,token,&pending,bytes,None,api,uploads).await?;
    exclusive_publish(client,token,api,uploads,async {
    let staged=find_cloud_file_at(client,token,&pending,api).await?.ok_or("增量暂存失败")?;
    if staged.fs_id!=id || staged.size!=bytes.len() as u64 || &source_snapshot(client,token,api).await?!=source {
        return Err("增量上传期间云端版本已变化".into())
    }
    let saved=rename_cloud_file_at(client,token,CLOCK_PATH,&previous,old,api).await?;
    let result=async {
        let published=rename_cloud_file_at(client,token,&pending,CLOCK_PATH,&staged,api).await?;
        let current=source_snapshot(client,token,api).await?;
        if current.db!=source.db || current.clock.as_ref()!=Some(&published) {
            return Err("发布增量时云端版本已变化".to_string())
        }
        Ok::<(),String>(())
    }.await;
    if let Err(error)=result {
        restore_cloud_file_at(client,token,CLOCK_PATH,Some((&previous,&saved)),Some(id),&suffix[..8],api).await
            .map_err(|_|format!("增量发布失败，原同步记录保存在 {previous}"))?;
        return Err(error)
    }
    crate::sync_cleanup::sweep(delete_cloud_file_at(client,token,&previous,&saved,api)).await;
    Ok(())
    }).await
}

/// Upload to unique temporary names first, then publish the database and its
/// timestamp together. Existing files are renamed, never overwritten.
async fn publish_cloud_snapshot(
    state: &str,
    app: &tauri::AppHandle,
    client: &reqwest::Client,
    token: &str,
    bytes: &[u8],
    updated_ms: i64,
    old_updated_ms: Option<i64>,
    old_db: Option<&CloudFile>,
    old_clock: Option<&CloudFile>,
) -> Result<(), String> {
    publish_cloud_snapshot_at(Some(state),Some(app), client, token, bytes, updated_ms, old_updated_ms, old_db, old_clock, FILE_API, UPLOAD_API).await
}

async fn publish_cloud_snapshot_at(
    state: Option<&str>,
    app: Option<&tauri::AppHandle>,
    client: &reqwest::Client,
    token: &str,
    bytes: &[u8],
    updated_ms: i64,
    old_updated_ms: Option<i64>,
    old_db: Option<&CloudFile>,
    old_clock: Option<&CloudFile>,
    file_api: &str,
    upload_api: &str,
) -> Result<(), String> {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let short = &suffix[..8];
    let pending_db = format!("/apps/PageHub/pagehub-pending-{suffix}.db");
    let pending_clock = format!("/apps/PageHub/pagehub.sync-pending-{suffix}.tmp");
    let old_clock_path = old_clock.map(|_| if old_db.is_some() {
        format!("/apps/PageHub/pagehub.sync-previous-{suffix}.tmp")
    } else {
        format!("/apps/PageHub/pagehub.sync-orphan-{suffix}.json")
    });
    let old_db_path = if old_db.is_some() {
        let timestamp = old_updated_ms.ok_or("原有备份缺少更新时间")?;
        let mut number = 1u32;
        loop {
            let ending = if number == 1 { String::new() } else { format!("_{number}") };
            let db = dated_archive_path(CLOUD_PATH, timestamp, &ending)?;
            if find_cloud_file_at(client, token, &db, file_api).await?.is_none() { break Some(db); }
            number = number.checked_add(1).ok_or("旧备份数量过多")?;
        }
    } else { None };

    let pending_db_id = upload_bytes(app, client, token, &pending_db, bytes, None, file_api, upload_api).await?;
    let staged = find_cloud_file_at(client, token, &pending_db, file_api).await?.ok_or("找不到刚上传的临时数据库")?;
    if staged.fs_id != pending_db_id || staged.size != bytes.len() as u64 { return Err("临时数据库校验失败，原有备份未更改".into()); }

    exclusive_publish(client,token,file_api,upload_api,async {
    let mut pending_clock_id: Option<u64> = None;
    let mut previous_clock: Option<CloudFile> = None;
    let result = async {
        if find_cloud_file_at(client, token, CLOUD_PATH, file_api).await?.as_ref() != old_db || find_cloud_file_at(client, token, CLOCK_PATH, file_api).await?.as_ref() != old_clock {
            return Err("上传期间云端备份发生变化，请重新同步".to_string());
        }
        report_optional(app, "正在归档旧版云端备份", None);
        if let (Some(file), Some(path)) = (old_db, old_db_path.as_deref()) {
            rename_cloud_file_at(client, token, CLOUD_PATH, path, file, file_api).await?;
        }
        let published = rename_cloud_file_at(client, token, &pending_db, CLOUD_PATH, &staged, file_api).await?;
        let clock = serde_json::json!({"version": 2, "state_sha256":state, "database_sha256":crate::sync_delta::hash(bytes), "database_fs_id": published.fs_id, "database_size": published.size, "database_server_mtime": published.server_mtime, "database_server_md5": published.md5, "updated_ms": updated_ms}).to_string();
        report_optional(app, "正在更新云端时间文件", None);
        let clock_id = upload_bytes(app, client, token, &pending_clock, clock.as_bytes(), None, file_api, upload_api).await?;
        pending_clock_id = Some(clock_id);
        let staged_clock = find_cloud_file_at(client, token, &pending_clock, file_api).await?.ok_or("找不到刚上传的临时时间文件")?;
        if staged_clock.fs_id != clock_id || staged_clock.size != clock.len() as u64 { return Err("临时时间文件校验失败".into()); }
        if find_cloud_file_at(client, token, CLOUD_PATH, file_api).await?.as_ref() != Some(&published) { return Err("更新时间文件时云端数据库发生变化".into()); }
        if let (Some(file), Some(path)) = (old_clock, old_clock_path.as_deref()) {
            previous_clock = Some(rename_cloud_file_at(client, token, CLOCK_PATH, path, file, file_api).await?);
        }
        let published_clock = rename_cloud_file_at(client, token, &pending_clock, CLOCK_PATH, &staged_clock, file_api).await?;
        if find_cloud_file_at(client, token, CLOUD_PATH, file_api).await?.as_ref() != Some(&published) || find_cloud_file_at(client, token, CLOCK_PATH, file_api).await?.as_ref() != Some(&published_clock) {
            return Err("发布后云端备份发生变化，请重新同步".into());
        }
        Ok::<_, String>(SourceSnapshot{db:Some(published),clock:Some(published_clock),old_name:false})
    }.await;

    if let Err(error) = result {
        report_optional(app, "正在恢复原有云端备份", None);
        let clock = restore_cloud_file_at(client, token, CLOCK_PATH, old_clock_path.as_deref().zip(old_clock), pending_clock_id, short, file_api).await;
        let database = restore_cloud_file_at(client, token, CLOUD_PATH, old_db_path.as_deref().zip(old_db), Some(pending_db_id), short, file_api).await;
        if clock.is_err() || database.is_err() {
            return Err(format!("同步失败：{error}；原备份已保留，但固定文件未能自动恢复，请检查网盘中的时间戳备份后重试"));
        }
        return Err(format!("同步失败：{error}；原有云端备份已恢复，请重试"));
    }
    // An orphaned record may be the only copy of a live batch. Preserve
    // it outside the temporary-file cleanup namespace after a manual rebuild.
    if old_db.is_some() {
        if let (Some(path), Some(file)) = (old_clock_path.as_deref(), previous_clock.as_ref()) {
            crate::sync_cleanup::sweep(delete_cloud_file_at(client,token,path,file,file_api)).await;
        }
    }
    if app.is_some() && old_db.is_some() {
        let confirmed=result?;
        crate::sync_cleanup::sweep(cleanup::sweep(client,token,&crate::sync_delta::hash(bytes),&confirmed,file_api)).await;
    }
    Ok(())
    }).await
}

async fn download_cloud(client: &reqwest::Client, token: &str, file: &CloudFile, progress: Option<(&tauri::AppHandle, &str)>) -> Result<Vec<u8>, String> {
    if file.size == 0 || file.size > 512 * 1024 * 1024 { return Err("云端数据库大小不受支持".into()); }
    let ids = format!("[{}]", file.fs_id);
    let meta = api_json(client.get("https://pan.baidu.com/rest/2.0/xpan/multimedia")
        .query(&[("method", "filemetas"), ("access_token", token), ("fsids", ids.as_str()), ("dlink", "1")])
        .send().await.map_err(|_| "无法获取云端下载地址")?).await?;
    let entry = meta.get("list").and_then(|v| v.as_array()).and_then(|v| v.first()).ok_or("云端文件元数据无效")?;
    if entry.get("fs_id").and_then(|v| v.as_u64()) != Some(file.fs_id) { return Err("云端文件编号不匹配".into()); }
    let link = entry.get("dlink").and_then(|v| v.as_str()).ok_or("百度未提供下载地址")?;
    let parsed = url::Url::parse(link).map_err(|_| "云端下载地址无效")?;
    let host = parsed.host_str().unwrap_or("");
    if parsed.scheme() != "https" || !(host == "baidu.com" || host.ends_with(".baidu.com") || host == "baidupcs.com" || host.ends_with(".baidupcs.com")) { return Err("云端下载地址无效".into()); }
    let mut response = client.get(parsed).query(&[("access_token", token)]).header(reqwest::header::USER_AGENT, "pan.baidu.com")
        .send().await.map_err(|_| "下载云端数据库失败")?;
    if !response.status().is_success() { return Err(format!("下载云端数据库失败：HTTP {}", response.status())); }
    if response.content_length().is_some_and(|n| n != file.size) { return Err("云端数据库长度不匹配".into()); }
    let mut bytes = Vec::with_capacity(file.size as usize);
    let mut last_percent = 0;
    if let Some((app,message)) = progress { report_progress(app, message, Some(0)); }
    while let Some(chunk) = response.chunk().await.map_err(|_| "读取云端数据库失败")? {
        if bytes.len().saturating_add(chunk.len()) > file.size as usize { return Err("云端数据库长度不匹配".into()); }
        bytes.extend_from_slice(&chunk);
        let percent = ((bytes.len() as u64 * 100) / file.size) as u8;
        if percent != last_percent { if let Some((app,message)) = progress { report_progress(app, message, Some(percent)); } last_percent = percent; }
    }
    if bytes.len() as u64 != file.size { return Err("云端数据库下载不完整".into()); }
    Ok(bytes)
}

mod image_repair;
const IMAGE_DIR: &str = "/apps/PageHub/assets";

pub(crate) async fn fetch_image(
    token: &str,
    image: &crate::image_store::ImageRef,
) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let remote = match find_cloud_file(&client, &token, &format!("{IMAGE_DIR}/{}", image.hash)).await? {
        Some(file) => file,
        None => find_cloud_file(&client, &token, &format!("/apps/CatchLinger/assets/{}", image.hash)).await?.ok_or("云端没有此图片")?,
    };
    if remote.size != image.size as u64 {
        return Err("图片大小不匹配".into());
    }
    download_cloud(&client, &token, &remote, None).await
}

async fn upload_images(
    app: Option<&tauri::AppHandle>,
    dir: &std::path::Path,
    client: &reqwest::Client,
    token: &str,
    snapshot: &std::path::Path,
    deep: bool,
    file_api: &str,
    upload_api: &str,
) -> Result<(), String> {
    let images = crate::image_store::snapshot_refs(snapshot)?;
    if images.is_empty() {
        return Ok(());
    }
    ensure_assets(client,token,file_api).await?;
    let count = images.len();
    let existing = retention::inventory(client,token,file_api,IMAGE_DIR,crate::image_store::valid_hash).await?;
    for (index,image) in images.into_iter().enumerate() {
        let file=existing.get(&image.hash);
        if file.is_some_and(|f| deep || f.size != image.size as u64) {
            image_repair::verify(client,token,file_api,upload_api,Some(dir),&image,file,&|f| async move {download_cloud(client,token,&f,None).await}).await?;
            continue;
        }
        if file.is_some() {continue;}
        report_optional(app, "正在上传缺少的图片", Some((100 * index / count) as u8));
        let bytes = image.bytes(dir).await?;
        let fs_id = upload_bytes(None,client,token,&format!("{IMAGE_DIR}/{}",image.hash),&bytes,None,file_api,upload_api).await?;
        if deep {
            // Read by the ID returned for the exact requested path. Avoid
            // scanning a large directory separately for each new image.
            let uploaded = CloudFile { fs_id, size: bytes.len() as u64, server_mtime: 0, md5: None };
            image.verify(&download_cloud(client,token,&uploaded,None).await?)?;
        }
    }
    Ok(())
}

async fn ensure_assets(client:&reqwest::Client,token:&str,file_api:&str)->Result<(),String>{
    let res = client
        .post(file_api)
        .query(&[("method", "create"), ("access_token", token)])
        .form(&[("path", IMAGE_DIR), ("isdir", "1"), ("rtype", "0")])
        .send()
        .await
        .map_err(|_| "创建网盘图片目录失败")?;
    let status = res.status();
    let value: serde_json::Value = res.json().await.map_err(|_| "网盘目录响应无效")?;
    if !status.is_success() || !matches!(value["errno"].as_i64(), Some(0 | -8)) {
        return Err(format!("无法创建网盘图片目录，错误码 {}", value["errno"]));
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn baidu_recover_incomplete_snapshot(app: tauri::AppHandle, local_storage: std::collections::HashMap<String, String>, choice: String) -> Result<String, String> {
    if choice != "local" {
        return Err("缺少配套的同步记录，无法确认云端增量是否完整。请先找回配套文件。".into());
    }
    let _sync = crate::CLOUD_SYNC_LOCK.lock().await;
    let dir = crate::data_dir(&app)?;
    let locations = crate::cloud::load(&dir)?;
    let primary = locations.first().ok_or("没有主库")?;
    if primary.mode == "pull" { return Err("当前同步方向不允许覆盖云端".into()); }
    let token = primary.token()?;
    let client = reqwest::Client::builder().timeout(Duration::from_secs(300)).build().map_err(|_| "无法启动网络连接")?;
    let old_db = find_cloud_file(&client, token, CLOUD_PATH).await?;
    let old_clock = find_cloud_file(&client, token, CLOCK_PATH).await?;
    if old_db.is_some() == old_clock.is_some() { return Err("云端文件状态已改变，请重新检查".into()); }
    let work = crate::sync_cleanup::workdir(&dir).map_err(|e|e.to_string())?;
    let temp = work.path().join("recovery.db");
    let observer = crate::database(&app)?;
    let version = crate::database_version(&observer).map_err(|e| e.to_string())?;
    report_progress(&app, "正在准备本地快照", None);
    crate::local_backup::snapshot(&observer, &temp)?;
    let timestamp = snapshot_time(&temp)?;
    crate::save_sync_backup(&app, &local_storage, Some(&temp))?;
    upload_images(Some(&app), &dir, &client, token, &temp, true, FILE_API, UPLOAD_API).await?;
    crate::sync_decision::check_restore(&observer, version)?;
    let bytes = std::fs::read(&temp).map_err(|_| "无法读取恢复快照")?;
    let old_time = old_db.as_ref().map(|f| f.server_mtime.saturating_mul(1000));
    publish_cloud_snapshot(&crate::sync_pair::file_state(&temp)?, &app, &client, token, &bytes, timestamp, old_time, old_db.as_ref(), old_clock.as_ref()).await?;
    Ok("已使用本地快照重建云端同步文件，原有文件已保留。".into())
}

pub(crate) async fn sync(app: tauri::AppHandle, local_storage: &std::collections::HashMap<String, String>, mode: String, token: String, plan: &mut crate::sync_decision::SyncPlan) -> crate::cloud::Outcome {
    report_progress(&app, "正在比较本地和云端备份", None);
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(300)).build().map_err(|_| "无法启动网络连接")?;
    // Cloud downloads can take arbitrarily long when the provider throttles transfer speeds.
    let download_client = reqwest::Client::new();
    let source = source_snapshot(&client, &token, FILE_API).await?;
    if plan.base.is_some() && (source.db.is_none() || source.old_name) {
        return Err(crate::sync_pair::MISSING.into());
    }
    let remote = &source.db;
    let remote_clock = &source.clock;
    let dir = crate::data_dir(&app)?;
    let temp = dir.join(format!(".cloud-{}.db", uuid::Uuid::new_v4()));
    let local = dir.join(format!(".sync-local-{}.db", uuid::Uuid::new_v4()));
    let result = async {
        let observer = crate::database(&app)?;
        let version = crate::database_version(&observer).map_err(|e| e.to_string())?;
        let mut legacy_remote = false;
        let mut remote_hash = None;
        let mut metadata=serde_json::Value::Null;
        let remote_time = match (remote, remote_clock) {
            (None, None) => None,
            (Some(file), Some(clock)) => {
                if clock.size > 65536 { return Err("云端时间文件过大".into()); }
                let bytes = download_cloud(&download_client, &token, clock, None).await?;
                let time = parse_remote_clock(&bytes, file)?;
                let record = serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|e| e.to_string())?;
                legacy_remote = record["version"].as_u64() == Some(1);
                if !legacy_remote {
                    crate::sync_pair::parse(&record)?;
                    if record.get("checkpoint_pending").is_some() || record.get("initializing").is_some() {
                        return Err(crate::sync_pair::INVALID.into());
                    }
                    remote_hash = record["database_sha256"].as_str().map(str::to_owned);
                }
                metadata=record;
                Some(time)
            },
            _ => return Err(crate::sync_pair::BAIDU_INCOMPLETE.into()),
        };
        let local_time: i64 = observer.query_row("SELECT updated_ms FROM sync_clock WHERE id=1", [], |r| r.get(0)).map_err(|_| "本地更新时间无效")?;
        if crate::database_version(&observer).map_err(|e| e.to_string())? != version { return Err(crate::sync_decision::LOCAL_CHANGED.into()); }
        if source_snapshot(&client, &token, FILE_API).await? != source { return Err("同步期间云端数据发生变化，请重试".into()); }
        let batch=crate::sync_batch::Batch::parse(&metadata)?;
        if let Some(time)=remote_time {
            let state=if let Some(state)=crate::sync_pair::state(&metadata) {
                state.to_owned()
            } else {
                let data=download_cloud(&download_client,&token,remote.as_ref().ok_or(crate::sync_pair::MISSING)?,Some((&app,"正在下载临时副本以校验百度备份（不会还原本机）"))).await?;
                if remote_hash.as_ref().is_some_and(|hash| *hash!=crate::sync_delta::hash(&data)) {return Err(crate::sync_pair::INVALID.into())}
                std::fs::write(&temp,data).map_err(|e|e.to_string())?;
                if let Some(active)=&batch {active.from_checkpoint(&temp)?;}
                if snapshot_time(&temp)?!=time {return Err(crate::sync_pair::INVALID.into())}
                crate::sync_pair::file_state(&temp)?
            };
            plan.inspect(&observer,local_time,time,state)?;
        }
        let compact=remote_time==Some(local_time) && !plan.both_changed(local_time,local_time,&mode) && plan.compact(batch.as_ref());
        let decision=plan.decision(local_time, remote_time, &mode, legacy_remote || source.old_name || compact)?;
        match decision {
            None => Ok(("当前同步方向不允许覆盖较旧的一端，已跳过".into(),None)),
            Some(crate::sync_decision::SyncDecision::Unchanged) => {
                if mode!="pull" && (plan.replica.is_some() || !plan.automatic) {
                    crate::local_backup::snapshot(&observer, &local)?;
                    if snapshot_time(&local)? != local_time {return Err(crate::sync_decision::LOCAL_CHANGED.into());}
                    upload_images(Some(&app),&dir,&client,&token,&local,!plan.automatic,FILE_API,UPLOAD_API).await?;
                }
                if !plan.automatic && mode!="pull" && metadata["version"]==2 {
                    if let Some(hash)=remote_hash.as_deref() {
                        crate::sync_cleanup::sweep(cleanup::sweep(&client,&token,hash,&source,FILE_API)).await;
                    }
                }
                Ok(("本地与云端已是最新".into(),Some(local_time)))
            },
            Some(crate::sync_decision::SyncDecision::Upload) => {
                // Verify an unexpected backup before archiving and replacing it.
                if plan.replica_diverged {
                    if !temp.exists() {
                        let prior = download_cloud(&download_client, &token, remote.as_ref().ok_or(crate::sync_pair::MISSING)?, Some((&app,"正在校验并保留百度从库旧快照"))).await?;
                        if remote_hash.as_ref().is_some_and(|hash| *hash != crate::sync_delta::hash(&prior)) { return Err(crate::sync_pair::INVALID.into()); }
                        std::fs::write(&temp, prior).map_err(|e| e.to_string())?;
                        if let Some(active)=&batch { active.from_checkpoint(&temp)?; }
                    }
                    if Some(snapshot_time(&temp)?) != remote_time || Some(crate::sync_pair::file_state(&temp)?) != plan.accepted { return Err(crate::sync_pair::INVALID.into()); }
                }
                if let Some(active)=&batch {active.verify(plan)?}
                else if let Some(hash)=&plan.publishing {
                    let matches=if let Some(expected)=remote_hash.as_ref() {
                        hash==expected
                    } else {
                        let file=remote.as_ref().ok_or("云端数据库不存在")?;
                        crate::sync_delta::hash(&download_cloud(&download_client,&token,file,None).await?)==*hash
                    };
                    if !matches {return Err(crate::sync_decision::LOCAL_CHANGED.into())}
                }
                report_progress(&app, "正在准备数据库快照", None);
                crate::local_backup::snapshot(&observer, &local)?;
                if snapshot_time(&local)? != local_time || crate::database_version(&observer).map_err(|e| e.to_string())? != version { return Err(crate::sync_decision::LOCAL_CHANGED.into()); }
                if source_snapshot(&client, &token, FILE_API).await? != source { return Err("同步期间云端数据发生变化，请重试".into()); }
                if plan.replica.is_none() { crate::save_sync_backup(&app, local_storage, Some(&local))?; }
                upload_images(Some(&app),&dir,&client,&token,&local,!plan.automatic,FILE_API,UPLOAD_API).await?;
                if !source.old_name && crate::sync_batch::candidate(plan,&mode,local_time,&metadata,batch.as_ref()) {
                    if let Some(next)=crate::sync_batch::prepare(&observer,plan,&local,&metadata) {
                        plan.accepted=crate::sync_pair::state(&next).map(str::to_owned);
                        publish_batch_at(&client,&token,&source,next.to_string().as_bytes(),FILE_API,UPLOAD_API).await?;
                        return Ok(("已增量上传到百度网盘".into(),Some(local_time)))
                    }
                }
                if let Some(active)=batch.as_ref().filter(|b|b.time!=local_time || !plan.same_content) {
                    if !temp.exists() {
                        let file=remote.as_ref().ok_or(crate::sync_batch::INVALID)?;
                        let original=download_cloud(&download_client,&token,file,None).await?;
                        std::fs::write(&temp,original).map_err(|e|e.to_string())?;
                        active.from_checkpoint(&temp)?;
                    }
                    if snapshot_time(&temp)? != active.time || Some(crate::sync_pair::file_state(&temp)?) != plan.accepted { return Err(crate::sync_pair::INVALID.into()); }
                    let name=dated_archive_path(CLOUD_PATH,active.time,&format!("_完整_{}",uuid::Uuid::new_v4().simple()))?;
                    let prior=std::fs::read(&temp).map_err(|e|e.to_string())?;
                    upload_bytes(None,&client,&token,&name,&prior,None,FILE_API,UPLOAD_API).await?;
                }
                let bytes = std::fs::read(&local).map_err(|_| "读取本地快照失败")?;
                if source_snapshot(&client, &token, FILE_API).await? != source { return Err("同步期间云端数据发生变化，请重试".into()); }
                let (old_db, old_clock) = if source.old_name { (None, None) } else { (remote.as_ref(), remote_clock.as_ref()) };
                publish_cloud_snapshot(&plan.upload_state(&local)?, &app, &client, &token, &bytes, local_time, batch.as_ref().map(|b|b.base).or(remote_time), old_db, old_clock).await?;
                let hash=crate::sync_delta::hash(&bytes);
                if old_db.is_some(){plan.archived=true;plan.checkpoint=Some(hash.clone());}
                let mut message = "已同步到百度网盘".to_owned();
                if let Some((name,delta)) = crate::sync_delta::outgoing(&observer,plan,&local,remote_time,&hash) {
                    let path = format!("/apps/PageHub/{name}");
                    message.push_str(crate::sync_delta::publish(async {
                        upload_bytes(None,&client,&token,&path,&delta,None,FILE_API,UPLOAD_API).await.is_ok()
                    }).await);
                }
                Ok((message,Some(local_time)))
            }
            Some(crate::sync_decision::SyncDecision::Download | crate::sync_decision::SyncDecision::Merge) => {
                let file = remote.as_ref().ok_or("云端数据库不存在")?;
                let packet = crate::sync_delta::optional(async {
                    if batch.is_some(){return None}
                    let time = remote_time?;
                    let hash = remote_hash.as_deref()?;
                    if !crate::sync_delta::eligible(plan,&mode,local_time,time) {return None;}
                    let name = crate::sync_delta::name(hash)?;
                    let path = format!("/apps/PageHub/{name}");
                    let packet = find_cloud_file(&client,&token,&path).await.ok()??;
                    if packet.size > crate::sync_delta::MAX_BYTES as u64 {return None;}
                    let data = download_cloud(&client,&token,&packet,None).await.ok()?;
                    Some((time,hash,data))
                }).await;
                let downloaded=temp.exists();
                let incremental = if downloaded { false } else if let Some(active)=&batch {
                    plan.staged_hash=Some(active.head.clone());
                    active.from_local(plan,&mode,&observer,&temp,local_time).is_ok()
                } else {packet.is_some_and(|(time,hash,data)| {
                    crate::sync_delta::stage_incoming(plan,&observer,&temp,&data,local_time,time,hash).is_ok()
                })};
                if !incremental && !downloaded {
                    let bytes = download_cloud(&download_client, &token, file, Some((&app,"正在下载云端数据库"))).await?;
                    report_progress(&app, "正在校验云端数据库", None);
                    if remote_hash.as_ref().is_some_and(|hash| *hash!=crate::sync_delta::hash(&bytes)) {
                        return Err(crate::sync_pair::INVALID.into());
                    }
                    std::fs::write(&temp, bytes).map_err(|_| "无法保存云端临时数据库")?;
                    if let Some(active)=&batch { active.from_checkpoint(&temp)?; }
                }
                if Some(crate::sync_pair::file_state(&temp)?)!=plan.accepted {return Err(crate::sync_pair::INVALID.into())}
                if Some(snapshot_time(&temp)?) != remote_time { return Err("云端数据库与更新时间不匹配，已停止同步".into()); }
                if source_snapshot(&client, &token, FILE_API).await? != source { return Err("同步期间云端数据发生变化，请重试".into()); }
                if decision==Some(crate::sync_decision::SyncDecision::Merge) {
                    return crate::sync_merge::merge(&dir,plan,&observer,version,crate::database(&app)?,&temp);
                }
                report_progress(&app, "正在备份并还原本地数据库", None);
                crate::save_sync_backup(&app, &local_storage, None)?;
                if crate::database_version(&observer).map_err(|e| e.to_string())? != version { return Err(crate::sync_decision::LOCAL_CHANGED.into()); }
                let staged = crate::image_store::prepare_restore(&temp,&dir)?;
                if crate::database_version(&observer).map_err(|e| e.to_string())? != version { return Err(crate::sync_decision::LOCAL_CHANGED.into()); }
                crate::sync_restore::cloud(observer, version, &staged)?;
                let _ = std::fs::write(dir.join("image-provider"), "baidu");
                let _ = app.emit("collection-changed", ());
                let message = if incremental { "已从百度网盘增量还原，还原前数据已备份" }
                    else { "已从百度网盘恢复，还原前数据已备份" };
                Ok((message.into(),remote_time))
            }
        }
    }.await;
    let _ = std::fs::remove_file(&temp); let _ = std::fs::remove_file(&local);
    result
}

#[cfg(test)]
mod cloud_publication_tests {
    use super::*;
    use axum::{extract::{Query, State}, routing::{get, post}, Form, Json, Router};
    use std::collections::{BTreeMap, HashMap};
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct Entry { file: CloudFile, bytes: Vec<u8> }
    #[derive(Default)]
    struct FakeCloud {
        files: BTreeMap<String, Entry>,
        uploads: HashMap<String, Vec<u8>>,
        next_id: u64,
        fail_clock_promotion: bool,
        deleted_old_clock: bool,
    }
    type Shared = Arc<Mutex<FakeCloud>>;

    async fn list(State(state): State<Shared>, Query(query): Query<HashMap<String, String>>) -> Json<serde_json::Value> {
        assert_eq!(query.get("method").map(String::as_str), Some("list"));
        let cloud = state.lock().unwrap();
        let list: Vec<_> = cloud.files.iter().map(|(path, e)| serde_json::json!({"path": path, "fs_id": e.file.fs_id, "size": e.file.size, "server_mtime": e.file.server_mtime, "md5": e.file.md5, "isdir": 0})).collect();
        Json(serde_json::json!({"errno": 0, "list": list}))
    }

    async fn file_action(State(state): State<Shared>, Query(query): Query<HashMap<String, String>>, Form(form): Form<HashMap<String, String>>) -> Json<serde_json::Value> {
        let mut cloud = state.lock().unwrap();
        match query.get("method").map(String::as_str) {
            Some("precreate") => {
                assert_eq!(form.get("rtype").map(String::as_str), Some("0"));
                cloud.next_id += 1;
                let upload_id = format!("upload-{}", cloud.next_id);
                cloud.uploads.insert(upload_id.clone(), Vec::new());
                Json(serde_json::json!({"errno": 0, "uploadid": upload_id, "block_list": [0]}))
            }
            Some("create") if form.get("isdir").map(String::as_str) == Some("1") => {
                assert_eq!(form["path"],IMAGE_DIR);
                Json(serde_json::json!({"errno":0,"path":IMAGE_DIR}))
            }
            Some("create") => {
                assert_eq!(form.get("rtype").map(String::as_str), Some("0"));
                let path = form.get("path").unwrap().clone();
                if cloud.files.contains_key(&path) { return Json(serde_json::json!({"errno": -8})); }
                let bytes = cloud.uploads.remove(form.get("uploadid").unwrap()).unwrap();
                cloud.next_id += 1;
                let id = cloud.next_id;
                let file = CloudFile { fs_id: id, size: bytes.len() as u64, server_mtime: 1_700_000_000 + id as i64, md5: None };
                cloud.files.insert(path.clone(), Entry { file, bytes });
                Json(serde_json::json!({"errno": 0, "path": path, "fs_id": id}))
            }
            Some("filemanager") => {
                assert_eq!(form.get("async").map(String::as_str), Some("0"));
                let list: serde_json::Value = serde_json::from_str(form.get("filelist").unwrap()).unwrap();
                match query.get("opera").map(String::as_str) {
                    Some("rename") => {
                        assert_eq!(form.get("ondup").map(String::as_str), Some("fail"));
                        let source = list[0]["path"].as_str().unwrap();
                        let name = list[0]["newname"].as_str().unwrap();
                        let target = format!("{}/{name}",source.rsplit_once('/').unwrap().0);
                        if cloud.fail_clock_promotion && target == CLOCK_PATH && source.contains("pending-") {
                            cloud.fail_clock_promotion = false;
                            return Json(serde_json::json!({"errno": -8}));
                        }
                        if cloud.files.contains_key(&target) { return Json(serde_json::json!({"errno": -8})); }
                        let Some(mut entry) = cloud.files.remove(source) else { return Json(serde_json::json!({"errno": -9})); };
                        entry.file.server_mtime += 1;
                        cloud.files.insert(target, entry);
                        Json(serde_json::json!({"errno": 0, "info": [{"errno": 0}]}))
                    }
                    Some("delete") => {
                        assert!(cloud.files.contains_key(CLOUD_PATH) && cloud.files.contains_key(CLOCK_PATH));
                        let path = list[0].as_str().unwrap();
                        let name=path.strip_prefix("/apps/PageHub/").unwrap();
                        assert!(crate::sync_cleanup::baidu_temp(name) || crate::sync_cleanup::delta(name).is_some() || retiring(name));
                        cloud.files.remove(path);
                        cloud.deleted_old_clock |= name.starts_with("pagehub.sync-previous-");
                        Json(serde_json::json!({"errno": 0}))
                    }
                    _ => panic!("unexpected file manager operation"),
                }
            }
            _ => panic!("unexpected file operation"),
        }
    }

    async fn slice(State(state): State<Shared>, Query(query): Query<HashMap<String, String>>, headers: axum::http::HeaderMap, body: axum::body::Bytes) -> Json<serde_json::Value> {
        let content_type = headers.get("content-type").unwrap().to_str().unwrap();
        let boundary = content_type.split("boundary=").nth(1).unwrap();
        let start = body.windows(4).position(|v| v == b"\r\n\r\n").unwrap() + 4;
        let end_marker = format!("\r\n--{boundary}--\r\n");
        let end = body.windows(end_marker.len()).rposition(|v| v == end_marker.as_bytes()).unwrap();
        let bytes = body[start..end].to_vec();
        let digest = md5_hex(&bytes).unwrap();
        *state.lock().unwrap().uploads.get_mut(query.get("uploadid").unwrap()).unwrap() = bytes;
        Json(serde_json::json!({"md5": digest}))
    }

    fn entry(id: u64, content: &[u8]) -> Entry {
        Entry { file: CloudFile { fs_id: id, size: content.len() as u64, server_mtime: 1_700_000_000, md5: None }, bytes: content.to_vec() }
    }

    async fn fake_server(cloud: Shared) -> (String, String, tokio::task::JoinHandle<()>) {
        let router = Router::new().route("/file", get(list).post(file_action)).route("/upload", post(slice)).with_state(cloud);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap(); });
        (format!("http://{addr}/file"), format!("http://{addr}/upload"), server)
    }

    #[test]
    fn uploads_missing_images_and_reuses_the_provider_inventory() {
        tauri::async_runtime::block_on(async {
            let state = Arc::new(Mutex::new(FakeCloud::default()));
            let (file_api,upload_api,server) = fake_server(state.clone()).await;
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let bytes = b"GIF89a";
            let image = crate::image_store::save(&dir,"first.gif".into(),"image/gif".into(),bytes).unwrap();
            let path = dir.join("articles.db");
            let db = rusqlite::Connection::open(&path).unwrap();
            crate::initialize_database(&db).unwrap();
            crate::image_store::insert(&db,crate::identity::ID1,&image).unwrap();
            crate::image_store::insert(&db,crate::identity::ID2,&image).unwrap();
            drop(db);
            let client = reqwest::Client::new();
            upload_images(None,&dir,&client,"test",&path,false,&file_api,&upload_api).await.unwrap();
            let id = state.lock().unwrap().next_id;
            upload_images(None,&dir,&client,"test",&path,false,&file_api,&upload_api).await.unwrap();
            let asset=format!("{IMAGE_DIR}/{}",image.hash);
            let old={
                let mut remote=state.lock().unwrap();
                assert_eq!(remote.next_id,id);
                assert_eq!(remote.files.len(),1);
                let entry=remote.files.get_mut(&asset).unwrap();
                entry.bytes[5]^=1;
                entry.file.clone()
            };
            let download=|file:CloudFile| std::future::ready(state.lock().unwrap().files.values().find(|e|e.file==file).map(|e|e.bytes.clone()).ok_or_else(||"missing".to_string()));
            image_repair::verify(&client,"test",&file_api,&upload_api,Some(&dir),&image,Some(&old),&download).await.unwrap();
            let remote=state.lock().unwrap();
            assert!(remote.files.keys().any(|path| path.contains("/damaged-")));
            assert_eq!(remote.files.len(),2);
            assert_eq!(remote.files[&format!("{IMAGE_DIR}/{}",image.hash)].bytes,bytes);
            server.abort();
            std::fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn reads_legacy_snapshot_until_a_complete_pagehub_snapshot_exists() {
        tauri::async_runtime::block_on(async {
            let state = Arc::new(Mutex::new(FakeCloud::default()));
            state.lock().unwrap().files.insert(LEGACY_DB.into(), entry(1, b"db"));
            state.lock().unwrap().files.insert(LEGACY_CLOCK.into(), entry(2, b"clock"));
            let (api, _, server) = fake_server(state.clone()).await;
            let client = reqwest::Client::new();
            assert!(source_snapshot(&client, "test", &api).await.unwrap().old_name);
            state.lock().unwrap().files.insert(CLOUD_PATH.into(), entry(3, b"db"));
            assert!(source_snapshot(&client, "test", &api).await.is_err());
            state.lock().unwrap().files.insert(CLOCK_PATH.into(), entry(4, b"clock"));
            assert!(!source_snapshot(&client, "test", &api).await.unwrap().old_name);
            server.abort();
        });
    }

    #[test]
    fn baidu_archive_retention_preserves_pair_and_requires_matching_preview(){
        use crate::retention::{Action,Job,Policy};
        tauri::async_runtime::block_on(async{
            let mut cloud=FakeCloud::default();
            let data=crate::retention::fixture();
            let bytes=b"\x89PNG\r\n\x1a\nimage";
            let asset=format!("{IMAGE_DIR}/{}",crate::image_store::content_hash(bytes));
            let history=crate::retention::fixture_with_image(Some(bytes));
            let clock=serde_json::json!({"version":2,"database_sha256":crate::sync_delta::hash(&data),"updated_ms":1735689600000i64,
                "database_fs_id":1,"database_size":data.len()}).to_string();
            cloud.files.insert(CLOUD_PATH.into(),entry(1,&data));
            cloud.files.insert(CLOCK_PATH.into(),entry(2,clock.as_bytes()));
            for i in 1..=6 {
                cloud.files.insert(format!("/apps/PageHub/pagehub_20190101_00000{i}.db"),entry(10+i,&history));
            }
            let failed="/apps/PageHub/pagehub_20190101_000000_未完成_505aea6e.db";
            cloud.files.insert(failed.into(),entry(20,&[1;4096]));
            let state=Arc::new(Mutex::new(cloud));
            let (api,upload,server)=fake_server(state.clone()).await;
            let client=reqwest::Client::new();
            let source=source_snapshot(&client,"test",&api).await.unwrap();
            let job=Job{repair_dir:None,location:"baidu",policy:Policy::default(),action:Action::Preview};
            let run=async |job:&Job<'_>|retention::retain_at(&client,"test",&api,&upload,&source,clock.as_bytes(),job,
                |file:CloudFile| std::future::ready(state.lock().unwrap().files.values().find(|e|e.file==file).map(|e|e.bytes.clone()).ok_or_else(||"missing".into()))).await;
            assert!(run(&job).await.err().unwrap().contains("图片"));
            let dir = tempfile::tempdir().unwrap();
            crate::image_store::save(dir.path(),"pic".into(),"image/png".into(),bytes).unwrap();
            let repaired = run(&Job{repair_dir:Some(dir.path()),action:Action::Preview,..job}).await.unwrap();
            assert_eq!(repaired.verified_images,1);
            assert_eq!(state.lock().unwrap().files[&asset].bytes,bytes);
            let first=run(&job).await.unwrap();
            assert_eq!(first.verified_images,1);
            state.lock().unwrap().files.get_mut(&asset).unwrap().bytes[9]^=1;
            assert!(run(&Job{action:Action::Confirm(&first.token),..job}).await.err().unwrap().contains("图片校验失败"));
            state.lock().unwrap().files.insert(asset,entry(30,bytes));
            assert_eq!(first.files.len(),1);
            let path=format!("/apps/PageHub/{}",first.files[0].name);
            state.lock().unwrap().files.insert(path.clone(),entry(22,&data));
            assert!(run(&Job{action:Action::Confirm(&first.token),..job}).await.is_err());
            assert_eq!(state.lock().unwrap().files.len(),10);
            let second=run(&job).await.unwrap();
            assert_eq!(run(&Job{action:Action::Confirm(&second.token),..job}).await.unwrap().deleted,1);
            let files=&state.lock().unwrap().files;
            assert_eq!(files.len(),9);
            assert!(files.contains_key(failed) && !files.contains_key(&path));
            server.abort();
        });
    }

    #[test]
    fn sweeps_only_old_disposable_files_after_confirmed_pair(){
        tauri::async_runtime::block_on(async{
            let mut cloud=FakeCloud::default();
            let current="1".repeat(64);
            let live=format!("/apps/PageHub/pagehub.delta-{current}.json");
            let old=format!("/apps/PageHub/pagehub.delta-{}.json","2".repeat(64));
            let temp=format!("/apps/PageHub/pagehub-pending-{}.db",uuid::Uuid::new_v4().simple());
            let archive="/apps/PageHub/pagehub_20241010_010203.db";
            for (n,path) in [CLOUD_PATH,CLOCK_PATH,&live,&old,&temp,archive].into_iter().enumerate(){
                let mut file=entry(n as u64+1,b"test");
                file.file.server_mtime=if n<2 {1000}else{100};
                cloud.files.insert(path.to_string(),file);
            }
            let state=Arc::new(Mutex::new(cloud));
            let (api,_,server)=fake_server(state.clone()).await;
            let client=reqwest::Client::new();
            let source=source_snapshot(&client,"test",&api).await.unwrap();
            let mut changed=source_snapshot(&client,"test",&api).await.unwrap();
            changed.clock.as_mut().unwrap().fs_id+=10;
            cleanup::sweep(&client,"test",&current,&changed,&api).await.unwrap();
            assert_eq!(state.lock().unwrap().files.len(),6);
            cleanup::sweep(&client,"test",&current,&source,&api).await.unwrap();
            let cloud=state.lock().unwrap();
            assert_eq!(cloud.files.len(),4);
            for path in [CLOUD_PATH,CLOCK_PATH,&live,archive]{assert!(cloud.files.contains_key(path));}
            server.abort();
        });
    }

    #[test]
    fn active_baidu_writer_prevents_another_publication() {
        tauri::async_runtime::block_on(async {
            let mut cloud=FakeCloud::default();
            let mut lock=entry(42,crate::sync_writer::ticket().as_bytes());
            lock.file.server_mtime=chrono::Utc::now().timestamp();
            cloud.files.insert(WRITER.into(),lock);
            let state=Arc::new(Mutex::new(cloud));
            let (api,uploads,server)=fake_server(state.clone()).await;
            let result=exclusive_publish(&reqwest::Client::new(),"test",&api,&uploads,async {
                panic!("must not enter an active writer's critical section")
            }).await;
            assert_eq!(result,Err::<(),_>(crate::sync_writer::BUSY.to_owned()));
            assert_eq!(state.lock().unwrap().files[WRITER].file.fs_id,42);
            server.abort();
        });
    }

    #[test]
    fn batch_only_replaces_clock_and_rolls_back_on_failure() {
        tauri::async_runtime::block_on(async {
            for fail in [false, true] {
                let mut initial = FakeCloud { next_id: 100, fail_clock_promotion: fail, ..Default::default() };
                initial.files.insert(CLOUD_PATH.into(), entry(1, b"base"));
                initial.files.insert(CLOCK_PATH.into(), entry(2, b"old"));
                let state = Arc::new(Mutex::new(initial));
                let (api, uploads, server) = fake_server(state.clone()).await;
                let client = reqwest::Client::new();
                let source = source_snapshot(&client, "test", &api).await.unwrap();
                let result = publish_batch_at(&client, "test", &source, b"batch", &api, &uploads).await;
                assert_eq!(result.is_ok(), !fail, "{result:?}");
                let cloud = state.lock().unwrap();
                assert_eq!(cloud.files[CLOUD_PATH].file.fs_id, 1);
                assert_eq!(cloud.files[CLOUD_PATH].bytes, b"base");
                assert_eq!(cloud.files[CLOCK_PATH].bytes, if fail { b"old".as_slice() } else { b"batch" });
                server.abort();
            }
        });
    }

    #[test]
    fn automatic_replica_archives_a_newer_baidu_snapshot_without_a_prior_fingerprint() {
        use crate::sync_decision::{SyncDecision, SyncPlan};
        tauri::async_runtime::block_on(async {
            let state = Arc::new(Mutex::new(FakeCloud::default()));
            let (api, uploads, server) = fake_server(state.clone()).await;
            let client = reqwest::Client::new();
            let dir = tempfile::tempdir().unwrap();
            let db = rusqlite::Connection::open_in_memory().unwrap();
            crate::initialize_database(&db).unwrap();
            let old = crate::retention::fixture();
            let prior = dir.path().join("prior.db");
            std::fs::write(&prior, &old).unwrap();
            let remote = snapshot_time(&prior).unwrap();
            let previous = crate::sync_pair::file_state(&prior).unwrap();
            publish_cloud_snapshot_at(Some(&previous), None, &client, "test", &old, remote,
                None, None, None, &api, &uploads).await.unwrap();
            let source = source_snapshot(&client, "test", &api).await.unwrap();

            let local = remote - 1000;
            db.execute("INSERT INTO items(title) VALUES('primary')", []).unwrap();
            db.execute("UPDATE sync_clock SET updated_ms=?1", [local]).unwrap();
            let mut plan = SyncPlan {
                automatic: true,
                replica_state: Some(crate::sync_delta::fingerprint(&db).unwrap()),
                ..SyncPlan::replica(local)
            };
            plan.inspect(&db, local, remote, previous).unwrap();
            assert_eq!(plan.decision(local, Some(remote), "push", false), Ok(Some(SyncDecision::Upload)));
            assert!(plan.replica_diverged);
            let path = dir.path().join("new.db");
            crate::local_backup::snapshot(&db, &path).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let digest = plan.upload_state(&path).unwrap();
            publish_cloud_snapshot_at(Some(&digest), None, &client, "test", &bytes, local,
                Some(remote), source.db.as_ref(), source.clock.as_ref(), &api, &uploads).await.unwrap();

            let cloud = state.lock().unwrap();
            let archive = dated_archive_path(CLOUD_PATH, remote, "").unwrap();
            assert_eq!(cloud.files[&archive].bytes, old);
            assert_eq!(cloud.files[CLOUD_PATH].bytes, bytes);
            assert_eq!(parse_remote_clock(&cloud.files[CLOCK_PATH].bytes, &cloud.files[CLOUD_PATH].file).unwrap(), local);
            server.abort();
        });
    }

    #[test]
    fn publishes_fixed_database_and_removes_only_old_clock() {
        tauri::async_runtime::block_on(async {
            let mut initial = FakeCloud { next_id: 100, ..Default::default() };
            initial.files.insert(CLOUD_PATH.into(), entry(1, b"old database"));
            initial.files.insert(CLOCK_PATH.into(), entry(2, b"old clock"));
            initial.files.insert("/apps/PageHub/pagehub(1).db".into(), entry(3, b"older extra"));
            let timestamp = 1_700_000_123_000i64;
            let occupied = dated_archive_path(CLOUD_PATH, timestamp, "").unwrap();
            initial.files.insert(occupied.clone(), entry(4, b"existing archive"));
            let old_db = initial.files[CLOUD_PATH].file.clone();
            let old_clock = initial.files[CLOCK_PATH].file.clone();
            let state = Arc::new(Mutex::new(initial));
            let (file_api, upload_api, server) = fake_server(state.clone()).await;
            publish_cloud_snapshot_at(None, None, &reqwest::Client::new(), "test", b"new database", timestamp + 1000, Some(timestamp), Some(&old_db), Some(&old_clock), &file_api, &upload_api).await.unwrap();
            let cloud = state.lock().unwrap();
            assert_eq!(cloud.files[CLOUD_PATH].bytes, b"new database");
            let clock:serde_json::Value=serde_json::from_slice(&cloud.files[CLOCK_PATH].bytes).unwrap();
            assert_eq!(clock["database_sha256"],crate::sync_delta::hash(b"new database"));
            let expected_archive = dated_archive_path(CLOUD_PATH, timestamp, "_2").unwrap();
            assert_eq!(cloud.files[&expected_archive].file.fs_id, old_db.fs_id);
            assert_eq!(cloud.files[&occupied].bytes, b"existing archive");
            assert_eq!(cloud.files["/apps/PageHub/pagehub(1).db"].bytes, b"older extra");
            assert!(cloud.deleted_old_clock);
            assert_eq!(cloud.files.keys().filter(|path| path.ends_with(".json")).count(), 1);
            assert!(!cloud.files.keys().any(|path| path.ends_with(".tmp") || path.contains("pending-")));
            assert_eq!(parse_remote_clock(&cloud.files[CLOCK_PATH].bytes, &cloud.files[CLOUD_PATH].file).unwrap(), timestamp + 1000);
            server.abort();
        });
    }

    #[test]
    fn repairs_incomplete_pairs_without_discarding_existing_database() {
        tauri::async_runtime::block_on(async {
            for database_exists in [true, false] {
                let mut initial = FakeCloud { next_id: 100, ..Default::default() };
                if database_exists { initial.files.insert(CLOUD_PATH.into(), entry(1, b"old database")); }
                else { initial.files.insert(CLOCK_PATH.into(), entry(2, b"old clock")); }
                let old_db = initial.files.get(CLOUD_PATH).map(|entry| entry.file.clone());
                let old_clock = initial.files.get(CLOCK_PATH).map(|entry| entry.file.clone());
                let state = Arc::new(Mutex::new(initial));
                let (file_api, upload_api, server) = fake_server(state.clone()).await;
                publish_cloud_snapshot_at(None, None, &reqwest::Client::new(), "test", b"recovered database", 1_700_000_124_000, old_db.as_ref().map(|file| file.server_mtime * 1000), old_db.as_ref(), old_clock.as_ref(), &file_api, &upload_api).await.unwrap();
                let cloud = state.lock().unwrap();
                assert_eq!(cloud.files[CLOUD_PATH].bytes, b"recovered database");
                assert_eq!(parse_remote_clock(&cloud.files[CLOCK_PATH].bytes, &cloud.files[CLOUD_PATH].file).unwrap(), 1_700_000_124_000);
                if database_exists {
                    assert!(cloud.files.values().any(|entry| entry.bytes == b"old database"));
                } else {
                    assert!(cloud.files.iter().any(|(path, entry)|
                        path.starts_with("/apps/PageHub/pagehub.sync-orphan-")
                            && path.ends_with(".json") && entry.bytes == b"old clock"));
                }
                server.abort();
            }
        });
    }

    #[test]
    fn failed_clock_promotion_restores_original_pair() {
        tauri::async_runtime::block_on(async {
            let mut initial = FakeCloud { next_id: 100, fail_clock_promotion: true, ..Default::default() };
            initial.files.insert(CLOUD_PATH.into(), entry(1, b"old database"));
            initial.files.insert(CLOCK_PATH.into(), entry(2, b"old clock"));
            let old_db = initial.files[CLOUD_PATH].file.clone();
            let old_clock = initial.files[CLOCK_PATH].file.clone();
            let state = Arc::new(Mutex::new(initial));
            let (file_api, upload_api, server) = fake_server(state.clone()).await;
            let result = publish_cloud_snapshot_at(None, None, &reqwest::Client::new(), "test", b"new database", 1_700_000_124_000, Some(1_700_000_123_000), Some(&old_db), Some(&old_clock), &file_api, &upload_api).await;
            assert!(result.is_err());
            let cloud = state.lock().unwrap();
            assert_eq!(cloud.files[CLOUD_PATH].file.fs_id, old_db.fs_id);
            assert_eq!(cloud.files[CLOCK_PATH].file.fs_id, old_clock.fs_id);
            assert_eq!(cloud.files[CLOUD_PATH].bytes, b"old database");
            assert_eq!(cloud.files[CLOCK_PATH].bytes, b"old clock");
            assert!(!cloud.deleted_old_clock);
            assert!(cloud.files.iter().any(|(path, value)| path.contains("_未完成_") && value.bytes == b"new database"));
            server.abort();
        });
    }
}
