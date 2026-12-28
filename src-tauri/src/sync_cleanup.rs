//! Only disposable acceleration files and abandoned staging files are
//! eligible. Never enumerate assets, archives or user-selected directories.
use std::{path::Path, time::Duration};

pub const LIMIT: usize = 12;
const GRACE: i64 = 7 * 86400;

pub fn stale(modified: i64, now: i64) -> bool {
    modified > 0 && modified <= now.saturating_sub(GRACE)
}

pub fn delta(name: &str) -> Option<&str> {
    name.strip_prefix("pagehub.delta-")?
        .strip_suffix(".json")
        .filter(|s| crate::image_store::valid_hash(s))
}

pub fn obsolete(name: &str, current: &str, modified: i64) -> bool {
    crate::image_store::valid_hash(current)
        && delta(name).is_some_and(|hash| hash != current)
        && stale(modified, chrono::Utc::now().timestamp())
}

pub fn baidu_temp(name: &str) -> bool {
    [
        ("pagehub.sync-pending-", ".tmp"),
        ("pagehub-pending-", ".db"),
        ("pagehub.sync-previous-", ".tmp"),
    ]
    .iter()
    .any(|(prefix, suffix)| {
        name.strip_prefix(prefix)
            .and_then(|s| s.strip_suffix(suffix))
            .is_some_and(|id| {
                uuid::Uuid::parse_str(id)
                    .is_ok_and(|u| u.get_version_num() == 4 && u.simple().to_string() == id)
            })
    })
}

// Maintenance is optional and must not turn a published checkpoint into a
// failed sync, even on servers that do not support directory enumeration.
pub async fn sweep(work: impl std::future::Future<Output = Result<(), String>>) {
    let _ = tokio::time::timeout(Duration::from_secs(6), work).await;
}

fn temporary(name: &str) -> bool {
    [
        ".cloud-",
        ".sync-local-",
        ".webdav-",
        ".webdav-local-",
        ".recovery-",
    ]
    .iter()
    .any(|prefix| {
        name.strip_prefix(prefix)
            .and_then(|s| s.strip_suffix(".db"))
            .is_some_and(|id| {
                uuid::Uuid::parse_str(id)
                    .is_ok_and(|u| u.get_version_num() == 4 && u.to_string() == id)
            })
    })
}

pub fn workdir(dir: &Path) -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(".pagehub-sync-")
        .rand_bytes(16)
        .tempdir_in(dir)
}

pub fn local(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let work = name
            .strip_prefix(".pagehub-sync-")
            .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_alphanumeric()));
        if !temporary(name) && !work {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        #[cfg(windows)]
        if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
            continue;
        } // reparse point
        if meta.is_symlink()
            || !meta
                .modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|d| d.as_secs() >= GRACE as u64)
        {
            continue;
        }
        if meta.is_file() && temporary(name) {
            let _ = std::fs::remove_file(entry.path());
        }
        if meta.is_dir() && work {
            // Never recursively remove directories, including unknown contents.
            for file in ["remote.db", "local.db", "fast.db"] {
                let _ = std::fs::remove_file(entry.path().join(file));
            }
            let _ = std::fs::remove_dir(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_never_targets_a_checkpoint_archive_or_active_delta() {
        let old = "a".repeat(64);
        let head = "b".repeat(64);
        let file = format!("pagehub.delta-{old}.json");
        assert!(obsolete(&file, &head, 1));
        assert!(!obsolete(&file, &old, 1));
        assert!(!obsolete(&file, &head, chrono::Utc::now().timestamp()));
        for name in [
            "pagehub.db",
            "pagehub.sync.json",
            "pagehub_20261225_100000.db",
            "assets/pagehub.delta-a.json",
            &format!("../{file}"),
            &format!("{file}.bak"),
        ] {
            assert!(!obsolete(name, &head, 1) && !baidu_temp(name) && !temporary(name));
        }
        let uuid = uuid::Uuid::new_v4();
        assert!(baidu_temp(&format!("pagehub-pending-{}.db", uuid.simple())));
        assert!(!baidu_temp("pagehub.sync-pending-manual.tmp"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!(".webdav-local-{uuid}.db"));
        std::fs::write(&path, b"test").unwrap();
        local(dir.path());
        assert!(path.exists());
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(86400))
            .unwrap();
        local(dir.path());
        assert!(!path.exists());
    }
}
