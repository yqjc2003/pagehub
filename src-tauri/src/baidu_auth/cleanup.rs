use super::*;
use crate::sync_cleanup::{baidu_temp, obsolete, stale, LIMIT};

pub(super) async fn sweep(
    client: &reqwest::Client,
    token: &str,
    current: &str,
    source: &SourceSnapshot,
    api: &str,
) -> Result<(), String> {
    let (Some(db), Some(clock)) = (&source.db, &source.clock) else {
        return Ok(());
    };
    if source.old_name || !crate::image_store::valid_hash(current) {
        return Ok(());
    }
    let mut candidates = Vec::new();
    let mut start = 0usize;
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
        let files = page["list"].as_array().ok_or("无效目录")?;
        for row in files {
            let Some(path) = row["path"].as_str() else {
                continue;
            };
            let Some(name) = path.strip_prefix("/apps/PageHub/") else {
                continue;
            };
            let Some(time) = row["server_mtime"].as_i64() else {
                continue;
            };
            if row["isdir"] != 0
                || !(obsolete(name, current, time)
                    || (baidu_temp(name)
                        && stale(time, chrono::Utc::now().timestamp())
                        && time < db.server_mtime
                        && time < clock.server_mtime))
            {
                continue;
            }
            let Some(id) = row["fs_id"].as_u64() else {
                continue;
            };
            if id == db.fs_id || id == clock.fs_id {
                continue;
            }
            candidates.push((path.to_string(), id, time));
            if candidates.len() >= LIMIT {
                break;
            }
        }
        if candidates.len() >= LIMIT || files.len() < 1000 {
            break;
        }
        start += files.len();
    }
    for (path, id, time) in candidates {
        let Some(file) = find_cloud_file_at(client, token, &path, api).await? else {
            continue;
        };
        if file.fs_id != id || file.server_mtime != time {
            continue;
        }
        if &source_snapshot(client, token, api).await? != source {
            break;
        }
        delete_cloud_file_at(client, token, &path, &file, api).await?;
    }
    Ok(())
}
