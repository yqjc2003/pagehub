use super::*;
use crate::sync_cleanup::{obsolete, LIMIT};

impl Drive {
    pub(super) async fn sweep(&self, current: &str) -> Result<(), String> {
        let root = format!("{}/children", self.item(&self.root));
        let mut url =
            format!("{root}?$select=id,name,size,eTag,lastModifiedDateTime,file,folder&$top=200");
        let mut candidates = Vec::new();
        loop {
            let page: Value = checked(self.get(url).await?)?
                .json()
                .await
                .map_err(|_| CHANGED)?;
            for row in page["value"].as_array().ok_or(CHANGED)? {
                let Some(name) = row["name"].as_str() else {
                    continue;
                };
                let Some(time) = row["lastModifiedDateTime"]
                    .as_str()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                else {
                    continue;
                };
                if !row["file"].is_object()
                    || !row["folder"].is_null()
                    || !obsolete(name, current, time.timestamp())
                {
                    continue;
                }
                let item: Item = serde_json::from_value(row.clone()).map_err(|_| CHANGED)?;
                if item.size <= crate::sync_delta::MAX_BYTES
                    && !item.tag.is_empty()
                    && !item.id.is_empty()
                {
                    candidates.push((name.to_owned(), item));
                }
                if candidates.len() >= LIMIT {
                    break;
                }
            }
            let Some(next) = page["@odata.nextLink"].as_str() else {
                break;
            };
            if candidates.len() >= LIMIT || !next.starts_with(&format!("{root}?")) {
                break;
            }
            url = next.into();
        }
        if candidates.is_empty() {
            return Ok(());
        }
        let clock = self.metadata(CLOCK).await?.ok_or(CHANGED)?;
        let value: Value =
            serde_json::from_slice(&self.download(&clock, 65536).await?).map_err(|_| CHANGED)?;
        let db = self.metadata(DB).await?.ok_or(CHANGED)?;
        if value["version"] != 2
            || value["database_sha256"] != current
            || value["etag"] != db.tag
            || value["database_size"] != db.size
            || value.get("checkpoint_pending").is_some()
        {
            return Ok(());
        }
        for (name, item) in candidates {
            self.check(&name, Some(&item)).await?;
            self.check(CLOCK, Some(&clock)).await?;
            // Only the validated sibling filename enters the request path.
            checked(
                self.client
                    .delete(format!("{}:/{name}", self.item(&self.root)))
                    .bearer_auth(&self.token)
                    .header("If-Match", item.tag)
                    .send()
                    .await
                    .map_err(network)?,
            )?;
        }
        Ok(())
    }
}
