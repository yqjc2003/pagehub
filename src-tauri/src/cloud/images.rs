//! Image transfers run after publication and never hold CLOUD_SYNC_LOCK.
use super::{load, manage_location, Action, Location, SyncPlan};
use crate::image_store::{self, ImageRef};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
use tempfile::TempDir;

// One missing asset must not starve the rest of the library. Keep the first
// failure so that automatic retention is skipped for this run.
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
    item: Location,
    snapshot: Option<TempDir>,
    state: Option<String>,
    deep: bool,
    cleanup: Option<String>,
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

    fn target(&self, dir: &Path) -> Result<Location, String> {
        load(dir)?
            .into_iter()
            .enumerate()
            .find_map(|(index, current)| {
                if current.id != self.item.id || (index == 0 && current.mode == "pull") {
                    return None;
                }
                self.item.same_target(&current).then_some(current)
            })
            .ok_or_else(|| "备份位置已变化".into())
    }

    async fn run(mut self, dir: &Path) -> Result<(), String> {
        let images = self.references(dir)?;
        if !images.is_empty() {
            let item = self.target(dir)?;
            if let Some(config) = &item.dav {
                crate::webdav::upload_images(dir, config, images, self.deep).await?;
            } else if item.onedrive.is_some() {
                crate::onedrive::upload_images(dir, &item.id, images, self.deep).await?;
            } else {
                crate::baidu_auth::upload_images(dir, item.token()?, images, self.deep).await?;
            }
        }
        if let Some(hash) = &self.cleanup {
            let _guard = ARCHIVES.lock().await;
            let item = self.target(dir)?;
            // The provider verifies the head, retained snapshots and their
            // assets again before deleting anything.
            manage_location(dir, &item, Action::Automatic(hash)).await?;
        }
        Ok(())
    }
}

pub(super) static ARCHIVES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// One worker and at most one waiting snapshot per location. Each published
// snapshot includes the complete image index, even for incremental uploads.
type Key = (PathBuf, String);
static WORKERS: LazyLock<Mutex<HashMap<Key, Option<Task>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn enqueue(dir: PathBuf, mut task: Task) {
    let key = (dir, task.item.id.clone());
    let mut workers = WORKERS.lock().unwrap();
    if let Some(pending) = workers.get_mut(&key) {
        if let Some(previous) = pending {
            if task.item.same_target(&previous.item) {
                task.deep |= previous.deep;
                if task.snapshot.is_none() && previous.state == task.state {
                    previous.deep = task.deep;
                    return;
                }
            }
        }
        *pending = Some(task);
        return;
    }
    workers.insert(key.clone(), None);
    let worker_key = key.clone();
    let result = std::thread::Builder::new()
        .name("pagehub-images".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            if let Ok(runtime) = runtime {
                loop {
                    if let Err(error) = runtime.block_on(task.run(&worker_key.0)) {
                        eprintln!("后台图片同步或快照清理未完成：{error}");
                    }
                    let mut workers = WORKERS.lock().unwrap();
                    match workers.get_mut(&worker_key).and_then(Option::take) {
                        Some(next) => task = next,
                        None => {
                            workers.remove(&worker_key);
                            return;
                        }
                    }
                }
            }
            WORKERS.lock().unwrap().remove(&worker_key);
        });
    if result.is_err() {
        workers.remove(&key);
    }
}

pub(super) fn schedule(dir: PathBuf, item: &Location, plan: &mut SyncPlan) {
    // A startup check or download must not initiate uploads to the source.
    if plan.startup || (plan.image_snapshot.is_none() && !plan.same_content && !plan.archived) {
        return;
    }
    enqueue(
        dir,
        Task {
            item: item.clone(),
            snapshot: plan.image_snapshot.take(),
            state: plan.accepted.clone(),
            deep: !plan.automatic,
            cleanup: if plan.archived && !plan.replica_diverged {
                plan.checkpoint.clone()
            } else {
                None
            },
        },
    );
}

pub(crate) fn recovered(dir: &Path, item: &Location, path: &Path) {
    if let Some(snapshot) = handoff(dir, path) {
        enqueue(
            dir.to_owned(),
            Task {
                item: item.clone(),
                snapshot: Some(snapshot),
                state: None,
                deep: true,
                cleanup: None,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task() -> Task {
        let item = serde_json::from_value(serde_json::json!({
            "id": "a", "name": "a", "enabled": true, "mode": "push",
            "token": "original", "expires_at": 0
        }))
        .unwrap();
        Task {
            item,
            snapshot: None,
            state: None,
            deep: false,
            cleanup: None,
        }
    }

    #[test]
    fn queued_work_requires_the_original_writable_target() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let job = task();
        let mut items = [job.item.clone()];
        crate::cloud::save(dir, &items).unwrap();
        assert!(job.target(dir).is_ok());
        items[0].mode = "pull".into();
        crate::cloud::save(dir, &items).unwrap();
        assert!(job.target(dir).is_err());
        items[0].mode = "push".into();
        items[0].token = Some("different".into());
        crate::cloud::save(dir, &items).unwrap();
        assert!(job.target(dir).is_err());
        crate::cloud::save(dir, &[]).unwrap();
        assert!(job.target(dir).is_err());
    }

    #[test]
    fn worker_only_reads_the_published_version_and_continues_after_a_missing_image() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let mut job = task();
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
