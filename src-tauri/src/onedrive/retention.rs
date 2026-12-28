use super::*;
use crate::retention::{archive_name, File, Job, Preview, INVALID};

pub(crate) async fn run(dir: &Path, job: &Job<'_>) -> Result<Preview, String> {
    Drive::connect(dir, job.location)
        .await?
        .retain_archives(job)
        .await
}

impl Drive {
    pub(super) async fn retain_archives(&self, job: &Job<'_>) -> Result<Preview, String> {
        let record = self.metadata(CLOCK).await?.ok_or(INVALID)?;
        let db = self.metadata(DB).await?.ok_or(INVALID)?;
        let clock: Value =
            serde_json::from_slice(&self.download(&record, 65536).await?).map_err(|_| INVALID)?;
        if db.size == 0
            || db.id == record.id
            || clock["etag"] != db.tag
            || clock["database_size"] != db.size
        {
            return Err(INVALID.into());
        }
        let root = format!("{}/children", self.item(&self.root));
        let parent = url::Url::parse(&root).map_err(|_| CHANGED)?;
        let mut url = format!("{root}?$select=id,name,size,eTag,file,folder&$top=200");
        let mut seen = std::collections::HashSet::new();
        let mut entries = Vec::new();
        let mut items = HashMap::new();
        loop {
            if !seen.insert(url.clone()) || seen.len() > 1000 {
                return Err(CHANGED.into());
            }
            let page: Value = checked(self.get(url).await?)?
                .json()
                .await
                .map_err(|_| CHANGED)?;
            for row in page["value"].as_array().ok_or(CHANGED)? {
                let Some(name) = row["name"].as_str() else {
                    continue;
                };
                if archive_name(name).is_none()
                    || !row["file"].is_object()
                    || !row["folder"].is_null()
                {
                    continue;
                }
                let item: Item = serde_json::from_value(row.clone()).map_err(|_| CHANGED)?;
                if item.tag.is_empty()
                    || item.id.is_empty()
                    || item.id == db.id
                    || item.id == record.id
                {
                    return Err(CHANGED.into());
                }
                entries.push((
                    File {
                        name: name.into(),
                        size: item.size as u64,
                    },
                    format!("{item:?}"),
                ));
                items.insert(name.to_owned(), item);
            }
            let Some(next) = page.get("@odata.nextLink") else {
                break;
            };
            // Graph can return a drive-specific path for a /me/drive request.
            // Do not forward authorization to a different origin or folder.
            let next = url::Url::parse(next.as_str().ok_or(CHANGED)?).map_err(|_| CHANGED)?;
            if next.origin() != parent.origin()
                || !next.username().is_empty()
                || next.password().is_some()
                || !next
                    .path()
                    .ends_with(&format!("/items/{}/children", self.root))
                || next.query().is_none()
            {
                return Err(CHANGED.into());
            }
            url = next.to_string();
        }
        self.check(DB, Some(&db)).await?;
        self.check(CLOCK, Some(&record)).await?;
        let mut preview = job.plan(&clock, &format!("{db:?}{record:?}"), entries)?;
        if !preview.files.is_empty() || matches!(job.action, crate::retention::Action::Preview) {
            if !preview.files.is_empty() && preview.retained.is_empty() {
                return Err(INVALID.into());
            }
            let mut images = crate::retention::Images::default();
            images.add(crate::retention::verify_snapshot(
                self.download(&db, MAX_DB).await?,
                Some(&clock),
            )?)?;
            for name in &preview.retained {
                let item = items.get(name).ok_or(CHANGED)?;
                images.add(
                    crate::retention::verify_snapshot(self.download(item, MAX_DB).await?, None)
                        .map_err(|e| format!("保留快照 {name} 无法还原，已停止清理：{e}"))?,
                )?;
            }
            for file in preview.files.iter().take(job.limit()) {
                let item = items.get(&file.name).ok_or(CHANGED)?;
                crate::retention::verify_snapshot(self.download(item, MAX_DB).await?, None)
                    .map_err(|e| format!("无法确认待删除文件 {} 是有效快照：{e}", file.name))?;
            }
            preview.verified_images = images
                .verify(|hash, size| async move {
                    let path = format!("assets/{hash}");
                    let file = self.metadata(&path).await?.ok_or("OneDrive 中没有此图片")?;
                    if file.size != size {
                        return Err("图片大小不匹配".into());
                    }
                    let data = self.download(&file, size).await?;
                    self.check(&path, Some(&file)).await?;
                    Ok(data)
                })
                .await?;
            self.check(DB, Some(&db)).await?;
            self.check(CLOCK, Some(&record)).await?;
            for name in &preview.retained {
                self.check(name, items.get(name)).await?;
            }
        }
        for file in preview.files.iter().take(job.limit()) {
            let item = items.get(&file.name).ok_or(CHANGED)?;
            let anchor = preview.retained.first().ok_or(INVALID)?;
            self.check(anchor, items.get(anchor)).await?;
            self.check(DB, Some(&db)).await?;
            self.check(CLOCK, Some(&record)).await?;
            self.check(&file.name, Some(item)).await?;
            checked(
                self.client
                    .delete(format!("{}:/{}", self.item(&self.root), file.name))
                    .bearer_auth(&self.token)
                    .header("If-Match", &item.tag)
                    .send()
                    .await
                    .map_err(network)?,
            )?;
            preview.deleted += 1;
        }
        Ok(preview)
    }
}
