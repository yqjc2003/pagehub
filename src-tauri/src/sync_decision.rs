//! Decision rules for synchronizing one local database with one cloud database.

pub fn dated_archive_path(path: &str, updated_ms: i64, suffix: &str) -> Result<String, String> {
    let (stem, extension) = path.rsplit_once('.').ok_or("备份文件名无效")?;
    let modified = chrono::DateTime::from_timestamp_millis(updated_ms).ok_or("备份更新时间无效")?;
    let date = modified.with_timezone(&chrono::Local).format("%Y%m%d_%H%M%S").to_string();
    Ok(format!("{stem}_{date}{suffix}.{extension}"))
}

pub fn snapshot_clock(time: i64, size: u64, digest: ring::digest::Digest) -> serde_json::Value {
    let hash = digest
        .as_ref().iter().map(|v| format!("{v:02x}")).collect::<String>();
    serde_json::json!({"version":2,"updated_ms":time,"database_size":size,"database_sha256":hash})
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SyncDecision { Upload, Download, Unchanged }

/// Timestamps are UTC milliseconds. A missing cloud file is distinct from a
/// missing timestamp on an existing file: the latter must stop synchronization.
pub(crate) fn decide(local: i64, remote: Option<i64>, cloud_file_exists: bool) -> Result<SyncDecision, &'static str> {
    if local < 0 { return Err("本地更新时间无效"); }
    match (cloud_file_exists, remote) {
        (false, None) => Ok(SyncDecision::Upload),
        (false, Some(_)) => Err("云端时间记录与数据库文件不一致"),
        (true, None) => Err("云端数据库缺少更新时间"),
        (true, Some(value)) if value < 0 => Err("云端更新时间无效"),
        (true, Some(value)) if local > value => Ok(SyncDecision::Upload),
        (true, Some(value)) if local < value => Ok(SyncDecision::Download),
        (true, Some(_)) => Ok(SyncDecision::Unchanged),
    }
}

/// Republish equal legacy snapshots without advancing the collection clock.
pub fn upgrade_snapshot(decision: SyncDecision, legacy: bool, mode: &str) -> SyncDecision {
    if legacy && mode != "pull" && decision == SyncDecision::Unchanged {
        SyncDecision::Upload
    } else {
        decision
    }
}

/// Restrict synchronization to the configured direction. A blocked direction never overwrites either side.
pub(crate) fn allow_mode(decision: SyncDecision, mode: &str) -> Result<Option<SyncDecision>, &'static str> {
    if !matches!(mode, "pull" | "push" | "bidirectional") { return Err("同步方向无效"); }
    if (mode == "pull" && decision == SyncDecision::Upload) || (mode == "push" && decision == SyncDecision::Download) { Ok(None) } else { Ok(Some(decision)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chooses_newer_side() {
        assert_eq!(decide(2, Some(1), true), Ok(SyncDecision::Upload));
        assert_eq!(decide(1, Some(2), true), Ok(SyncDecision::Download));
        assert_eq!(decide(2, Some(2), true), Ok(SyncDecision::Unchanged));
        assert_eq!(decide(2, None, false), Ok(SyncDecision::Upload));
    }
    #[test]
    fn restricts_sync_direction() {
        assert_eq!(allow_mode(SyncDecision::Upload, "pull"), Ok(None));
        assert_eq!(allow_mode(SyncDecision::Download, "push"), Ok(None));
        assert_eq!(allow_mode(SyncDecision::Upload, "push"), Ok(Some(SyncDecision::Upload)));
        assert_eq!(allow_mode(SyncDecision::Download, "pull"), Ok(Some(SyncDecision::Download)));
        assert!(allow_mode(SyncDecision::Upload, "unknown").is_err());
    }
    #[test]
    fn rejects_inconsistent_metadata() {
        assert!(decide(1, None, true).is_err());
        assert!(decide(1, Some(2), false).is_err());
        assert!(decide(-1, Some(2), true).is_err());
        assert!(decide(1, Some(-2), true).is_err());
    }
}
