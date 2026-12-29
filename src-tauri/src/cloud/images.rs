//! Image transfers run after publication and never hold CLOUD_SYNC_LOCK.
use super::{worker, Location, SyncPlan};
use crate::image_store::{self, ImageRef};
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};
use tempfile::TempDir;

// One missing asset must not starve the rest of the library. Keep the first
// failure for diagnostics after all transfers finish.
pub(crate) async fn transfer<F: std::future::Future<Output = Result<(), String>>>(
    images: Vec<ImageRef>,
    concurrency: usize,
    upload: impl FnMut(ImageRef) -> F,
) -> Result<(), String> {
    use futures_util::{stream, StreamExt};
    stream::iter(images)
        .map(upload)
        .buffer_unordered(concurrency)
        .fold(Ok(()), |prior, result| {
            std::future::ready(prior.and(result))
        })
        .await
}

// Move the already-published file on the same volume. Its original staging
// directory may be removed before the worker even starts.
pub(crate) fn handoff(dir: &Path, snapshot: &Path) -> Option<TempDir> {
    let work = crate::sync_cleanup::workdir(dir).ok()?;
    std::fs::rename(snapshot, work.path().join("local.db")).ok()?;
    Some(work)
}

struct Task {
    snapshot: Option<TempDir>,
    state: Option<String>,
    deep: bool,
}

impl Task {
    fn references(&mut self, dir: &Path) -> Result<Vec<ImageRef>, String> {
        if let Some(work) = self.snapshot.take() {
            return image_store::snapshot_refs(&work.path().join("local.db"));
        }
        // An unchanged sync can repair interrupted uploads. Only use the
        // live index if it still belongs to the version accepted by the cloud.
        let db = rusqlite::Connection::open_with_flags(
            dir.join("pagehub.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|e| e.to_string())?;
        let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
        let state = crate::sync_delta::fingerprint(&tx).map_err(|e| e.to_string())?;
        if self.state.as_ref() != Some(&state) {
            return Err(crate::sync_decision::LOCAL_CHANGED.into());
        }
        image_store::refs(&tx, None)
    }
}

impl worker::Task for Task {
    const NAME: &'static str = "pagehub-images";

    fn merge(&mut self, mut next: Self) {
        next.deep |= self.deep;
        if next.snapshot.is_none() && self.state == next.state {
            self.deep = next.deep;
        } else {
            *self = next;
        }
    }

    async fn run(mut self, dir: &Path, target: &Location) -> Result<(), String> {
        let images = self.references(dir)?;
        if images.is_empty() {
            return Ok(());
        }
        if let Some(config) = &target.dav {
            crate::webdav::upload_images(dir, config, images, self.deep).await
        } else if target.onedrive.is_some() {
            crate::onedrive::upload_images(dir, &target.id, images, self.deep).await
        } else {
            crate::baidu_auth::upload_images(dir, target.token()?, images, self.deep).await
        }
    }
}

static WORKERS: LazyLock<worker::Queue<Task>> = LazyLock::new(worker::Queue::new);

pub(super) fn schedule(dir: PathBuf, item: &Location, plan: &mut SyncPlan) {
    // A startup check or download must not initiate uploads to the source.
    if plan.startup || (plan.image_snapshot.is_none() && !plan.same_content && !plan.archived) {
        return;
    }
    WORKERS.enqueue(
        dir,
        item,
        Task {
            snapshot: plan.image_snapshot.take(),
            state: plan.accepted.clone(),
            deep: !plan.automatic,
        },
    );
}

pub(crate) fn recovered(dir: &Path, item: &Location, path: &Path) {
    if let Some(snapshot) = handoff(dir, path) {
        WORKERS.enqueue(
            dir.to_owned(),
            item,
            Task {
                snapshot: Some(snapshot),
                state: None,
                deep: true,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_work_requires_the_original_writable_target() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let item: Location = serde_json::from_value(serde_json::json!({
            "id": "a", "name": "a", "enabled": true, "mode": "push",
            "token": "original", "expires_at": 0
        }))
        .unwrap();
        let mut items = [item.clone()];
        crate::cloud::save(dir, &items).unwrap();
        assert!(item.writable_target(dir).is_ok());
        items[0].mode = "pull".into();
        crate::cloud::save(dir, &items).unwrap();
        assert!(item.writable_target(dir).is_err());
        items[0].mode = "push".into();
        items[0].token = Some("different".into());
        crate::cloud::save(dir, &items).unwrap();
        assert!(item.writable_target(dir).is_err());
        crate::cloud::save(dir, &[]).unwrap();
        assert!(item.writable_target(dir).is_err());
    }

    #[test]
    fn worker_only_reads_the_published_version_and_continues_after_a_missing_image() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let mut job = Task {
            snapshot: None,
            state: None,
            deep: false,
        };
        let path = dir.join("staged.db");
        std::fs::write(
            &path,
            crate::retention::fixture_with_image(Some(b"\x89PNG\r\n\x1a\nmissing")),
        )
        .unwrap();
        job.snapshot = handoff(dir, &path);
        assert!(!path.exists());
        let live = dir.join("pagehub.sqlite3");
        std::fs::write(&live, crate::retention::fixture()).unwrap();
        let mut refs = job.references(dir).unwrap();
        assert_eq!(refs.len(), 1);
        job.state = Some("stale".into());
        assert!(job.references(dir).is_err());
        let cached =
            image_store::save(dir, "ok".into(), "image/png".into(), b"\x89PNG\r\n\x1a\nok")
                .unwrap();
        refs.push(cached);
        let mut calls = 0;
        let result = tauri::async_runtime::block_on(transfer(refs, 1, |image| {
            calls += 1;
            async move { image.bytes(dir).await.map(|_| ()) }
        }));
        assert!(result.is_err());
        assert_eq!(calls, 2);
    }
}
