use super::*;
use crate::retention::{archive_name, File, Job, Preview, CHANGED, INVALID};
use serde_json::Value;
use std::collections::HashMap;

pub(crate) async fn run(token: &str, job: &Job<'_>) -> Result<Preview, String> {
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
        UPLOAD_API,
        &source,
        &bytes,
        job,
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
    upload_api: &str,
    source: &SourceSnapshot,
    bytes: &[u8],
    job: &Job<'_>,
    fetch: impl Fn(CloudFile) -> F + Send + Sync,
) -> Result<Preview, String> {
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
        entries.push((
            File {
                name: name.clone(),
                size: item.size,
            },
            format!("{item:?}"),
        ));
    }
    if &source_snapshot(client, token, api).await? != source {
        return Err(CHANGED.into());
    }
    let mut preview = job.plan(&clock, &format!("{source:?}"), entries)?;
    if !preview.files.is_empty() || matches!(job.action, crate::retention::Action::Preview) {
        if !preview.files.is_empty() && preview.retained.is_empty() {
            return Err(INVALID.into());
        }
        let mut images = crate::retention::Images::default();
        images.add(crate::retention::verify_snapshot(
            fetch(db.clone()).await?,
            Some(&clock),
        )?)?;
        for name in &preview.retained {
            let item = items.get(name).ok_or(CHANGED)?;
            images.add(
                crate::retention::verify_snapshot(fetch(item.clone()).await?, None)
                    .map_err(|e| format!("保留快照 {name} 无法还原，已停止清理：{e}"))?,
            )?;
        }
        for file in preview.files.iter().take(job.limit()) {
            let item = items.get(&file.name).ok_or(CHANGED)?;
            crate::retention::verify_snapshot(fetch(item.clone()).await?, None)
                .map_err(|e| format!("无法确认待删除文件 {} 是有效快照：{e}", file.name))?;
        }
        if !images.is_empty() {
            if job.repair_dir.is_some() {
                ensure_assets(client, token, api).await?;
            }
            let assets =
                inventory(client, token, api, IMAGE_DIR, |name| images.contains(name)).await?;
            let download = &fetch;
            let files = &assets;
            let verified = std::sync::Mutex::new(HashMap::new());
            let checked = &verified;
            preview.verified_images = images
                .verify(|image| async move {
                    let (file, bytes) = image_repair::verify(
                        client,
                        token,
                        api,
                        upload_api,
                        job.repair_dir,
                        &image,
                        files.get(&image.hash),
                        download,
                    )
                    .await?;
                    checked.lock().unwrap().insert(image.hash, file);
                    Ok(bytes)
                })
                .await?;
            let expected = verified.into_inner().unwrap();
            if inventory(client, token, api, IMAGE_DIR, |name| {
                expected.contains_key(name)
            })
            .await?
                != expected
            {
                return Err("校验期间网盘图片发生变化，已停止清理".into());
            }
        }
        if &source_snapshot(client, token, api).await? != source {
            return Err(CHANGED.into());
        }
        for name in &preview.retained {
            let path = format!("/apps/PageHub/{name}");
            if find_cloud_file_at(client, token, &path, api)
                .await?
                .as_ref()
                != items.get(name)
            {
                return Err(CHANGED.into());
            }
        }
    }
    for file in preview.files.iter().take(job.limit()) {
        if &source_snapshot(client, token, api).await? != source {
            return Err(CHANGED.into());
        }
        let expected = items.get(&file.name).ok_or(CHANGED)?;
        let anchor = preview.retained.first().ok_or(INVALID)?;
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
        let moved = rename_cloud_file_at(client, token, &path, &retired, expected, api)
            .await
            .map_err(|e| format!("隔离快照未能确认，未删除，请检查 {retired}：{e}"))?;
        if source_snapshot(client, token, api).await.as_ref() != Ok(source)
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
        preview.deleted += 1;
    }
    Ok(preview)
}
