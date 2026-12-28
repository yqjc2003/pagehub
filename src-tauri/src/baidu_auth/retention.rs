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
    retain_at(&client, token, FILE_API, &source, &bytes, job).await
}

pub(super) async fn retain_at(
    client: &reqwest::Client,
    token: &str,
    api: &str,
    source: &SourceSnapshot,
    bytes: &[u8],
    job: &Job<'_>,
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
    let mut entries = Vec::new();
    let mut items = HashMap::new();
    let mut start = 0usize;
    let mut seen = std::collections::HashSet::new();
    loop {
        let response = client
            .get(api)
            .query(&[
                ("method", "list"),
                ("access_token", token),
                ("dir", "/apps/PageHub"),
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
            let Some(name) = path.strip_prefix("/apps/PageHub/") else {
                continue;
            };
            if row["isdir"] != 0 || archive_name(name).is_none() {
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
            if item.fs_id == db.fs_id || item.fs_id == record.fs_id {
                return Err(CHANGED.into());
            }
            entries.push((
                File {
                    name: name.to_owned(),
                    size: item.size,
                },
                format!("{item:?}"),
            ));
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
    if &source_snapshot(client, token, api).await? != source {
        return Err(CHANGED.into());
    }
    let mut preview = job.plan(&clock, &format!("{source:?}"), entries)?;
    for file in preview.files.iter().take(job.limit()) {
        if &source_snapshot(client, token, api).await? != source {
            return Err(CHANGED.into());
        }
        let expected = items.get(&file.name).ok_or(CHANGED)?;
        let path = format!("/apps/PageHub/{}", file.name);
        delete_verified_at(client, token, &path, expected, api).await?;
        preview.deleted += 1;
    }
    Ok(preview)
}
