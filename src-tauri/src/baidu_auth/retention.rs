use super::*;
use crate::retention::{archive_name, verify_snapshot, File, Job, CHANGED, INVALID};
use serde_json::Value;
use std::collections::HashMap;

pub(crate) async fn run(
    token: &str,
    job: &Job,
    still_writable: impl Fn() -> Result<(), String>,
) -> Result<usize, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let source = source_snapshot(&client, token, FILE_API).await?;
    let clock = source
        .clock
        .as_ref()
        .filter(|c| c.size <= 65536 && !source.old_name)
        .ok_or(INVALID)?;
    let bytes = download_cloud(&client, token, clock, None).await?;
    let client = &client;
    retain_at(
        client,
        token,
        FILE_API,
        &source,
        &bytes,
        job,
        still_writable,
        |file| async move { download_cloud(client, token, &file, None).await },
    )
    .await
}

pub(super) async fn inventory(
    client: &reqwest::Client,
    token: &str,
    api: &str,
    directory: &str,
    include: impl Fn(&str) -> bool,
) -> Result<HashMap<String, CloudFile>, String> {
    let prefix = format!("{directory}/");
    let mut items = HashMap::new();
    let mut start = 0usize;
    let mut seen = std::collections::HashSet::new();
    loop {
        let response = client
            .get(api)
            .query(&[
                ("method", "list"),
                ("access_token", token),
                ("dir", directory),
                ("start", &start.to_string()),
                ("limit", "1000"),
            ])
            .send()
            .await
            .map_err(|_| "无法读取网盘目录")?;
        let page = api_json(response).await?;
        let files = page["list"].as_array().ok_or(CHANGED)?;
        for row in files {
            let path = row["path"].as_str().ok_or(CHANGED)?;
            if !seen.insert(path.to_owned()) {
                return Err(CHANGED.into());
            }
            let Some(name) = path.strip_prefix(&prefix) else {
                continue;
            };
            if row["isdir"] != 0 || !include(name) {
                continue;
            }
            let item = CloudFile {
                fs_id: row["fs_id"].as_u64().ok_or(CHANGED)?,
                size: row["size"].as_u64().ok_or(CHANGED)?,
                server_mtime: row["server_mtime"].as_i64().ok_or(CHANGED)?,
                md5: row["md5"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            };
            items.insert(name.to_owned(), item);
        }
        if files.len() < 1000 {
            break;
        }
        start += files.len();
        if start > 200000 {
            return Err(CHANGED.into());
        }
    }
    Ok(items)
}

pub(super) async fn retain_at<F: std::future::Future<Output = Result<Vec<u8>, String>> + Send>(
    client: &reqwest::Client,
    token: &str,
    api: &str,
    source: &SourceSnapshot,
    bytes: &[u8],
    job: &Job,
    still_writable: impl Fn() -> Result<(), String>,
    fetch: impl Fn(CloudFile) -> F + Send + Sync,
) -> Result<usize, String> {
    let db = source.db.as_ref().ok_or(INVALID)?;
    let record = source.clock.as_ref().ok_or(INVALID)?;
    if source.old_name
        || db.size == 0
        || db.fs_id == record.fs_id
        || record.size != bytes.len() as u64
    {
        return Err(INVALID.into());
    }
    parse_remote_clock(bytes, db)?;
    let clock: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let items = inventory(client, token, api, "/apps/PageHub", |name| {
        archive_name(name).is_some()
    })
    .await?;
    let mut entries = Vec::new();
    for (name, item) in &items {
        if item.fs_id == db.fs_id || item.fs_id == record.fs_id {
            return Err(CHANGED.into());
        }
        entries.push(File {
            name: name.clone(),
            size: item.size,
        });
    }
    if &source_snapshot(client, token, api).await? != source {
        return Err(CHANGED.into());
    }
    let plan = job.plan(&clock, entries)?;
    if plan.files.is_empty() {
        return Ok(0);
    }
    verify_snapshot(fetch(db.clone()).await?, Some((&clock, job)))?;
    for name in &plan.retained {
        let item = items.get(name).ok_or(CHANGED)?;
        verify_snapshot(fetch(item.clone()).await?, None)
            .map_err(|e| format!("保留快照 {name} 无法还原，已停止清理：{e}"))?;
    }
    for file in &plan.files {
        let item = items.get(&file.name).ok_or(CHANGED)?;
        verify_snapshot(fetch(item.clone()).await?, None)
            .map_err(|e| format!("无法确认待删除文件 {} 是有效快照：{e}", file.name))?;
    }
    for name in &plan.retained {
        let path = format!("/apps/PageHub/{name}");
        if find_cloud_file_at(client, token, &path, api)
            .await?
            .as_ref()
            != items.get(name)
        {
            return Err(CHANGED.into());
        }
    }
    for file in &plan.files {
        if &source_snapshot(client, token, api).await? != source {
            return Err(CHANGED.into());
        }
        let expected = items.get(&file.name).ok_or(CHANGED)?;
        let anchor = plan.retained.first().ok_or(INVALID)?;
        if find_cloud_file_at(client, token, &format!("/apps/PageHub/{anchor}"), api)
            .await?
            .as_ref()
            != items.get(anchor)
        {
            return Err(CHANGED.into());
        }
        let path = format!("/apps/PageHub/{}", file.name);
        // Baidu deletes by path. Move to a fresh, non-reusable name and
        // check the moved identity before ever sending a delete request.
        let retired = format!(
            "/apps/PageHub/pagehub.retiring-{}.tmp",
            uuid::Uuid::new_v4().simple()
        );
        still_writable()?;
        let moved = rename_cloud_file_at(client, token, &path, &retired, expected, api)
            .await
            .map_err(|e| format!("隔离快照未能确认，未删除，请检查 {retired}：{e}"))?;
        if source_snapshot(client, token, api).await.as_ref() != Ok(source)
            || still_writable().is_err()
            || moved.md5 != expected.md5
        {
            rename_cloud_file_at(client, token, &retired, &path, &moved, api)
                .await
                .map_err(|_| format!("快照已保留，未能恢复原文件名，请检查 {retired}"))?;
            return Err(CHANGED.into());
        }
        if let Err(error) = delete_verified_at(client, token, &retired, &moved, api).await {
            let _ = rename_cloud_file_at(client, token, &retired, &path, &moved, api).await;
            return Err(format!("{error}，请检查 {path} 和 {retired}"));
        }
    }
    Ok(plan.files.len())
}
