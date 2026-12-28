//! A checkpoint alone cannot establish the latest version: live edits can
//! reside entirely in pagehub.sync.json. Never synthesize a missing record.
use crate::{image_store::valid_hash, sync_batch::Batch, sync_decision::SyncPlan};
use serde_json::Value;

pub const INVALID: &str = "云端同步记录与数据库校验不一致，已停止同步。请找回同一版本的 pagehub.db 和 pagehub.sync.json。";
pub const MISSING: &str = "云端同步文件缺失，已停止同步。请从网盘版本历史或回收站找回配套的 pagehub.db 和 pagehub.sync.json。";
pub const BAIDU_INCOMPLETE: &str = "云端数据库和时间文件不完整，已停止同步";

pub fn state(record: &Value) -> Option<&str> {
    let entry = if record["version"] == 3 {
        record["updates"].as_array()?.last()?
    } else {
        record
    };
    entry["state_sha256"].as_str().filter(|s| valid_hash(s))
}

pub fn file_state(path: &std::path::Path) -> Result<String, String> {
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| e.to_string())?;
    crate::sync_delta::fingerprint(&db).map_err(|e| e.to_string())
}

pub fn verified_state(record: &Value, path: &std::path::Path) -> Result<String, String> {
    if !path.exists() {
        return state(record)
            .map(str::to_owned)
            .ok_or_else(|| INVALID.into());
    }
    let actual = file_state(path)?;
    if state(record).is_some_and(|s| s != actual) {
        return Err(INVALID.into());
    }
    Ok(actual)
}

pub fn blocks_replication(error: &str) -> bool {
    error.ends_with(MISSING)
        || matches!(
            error,
            INVALID | BAIDU_INCOMPLETE | crate::sync_batch::INVALID
        )
}

pub fn parse(record: &Value) -> Result<Option<Batch>, String> {
    if !matches!(record["version"].as_u64(), Some(2 | 3))
        || !record["updated_ms"].as_i64().is_some_and(|t| t >= 0)
        || !record["database_size"].as_u64().is_some_and(|n| n > 0)
        || !record["database_sha256"].as_str().is_some_and(valid_hash)
        || record
            .get("checkpoint_pending")
            .is_some_and(|v| !v.as_str().is_some_and(valid_hash))
        || (record.get("initializing").is_some() && !initializing(record))
    {
        return Err(INVALID.into());
    }
    Batch::parse(record)
}

// Publish the intended digest before creating the first DB. A failed first
// upload can only resume with the exact bytes, never with an older replica.
pub fn initial(time: i64, bytes: &[u8]) -> Value {
    let mut value = crate::sync_decision::snapshot_clock(
        time,
        bytes.len() as u64,
        ring::digest::digest(&ring::digest::SHA256, bytes),
    );
    value["initializing"] = true.into();
    value
}

fn initializing(record: &Value) -> bool {
    record["version"] == 2
        && record["initializing"] == true
        && record.get("etag").is_none()
        && record.get("checkpoint_pending").is_none()
}

pub fn check_presence(plan: &SyncPlan, db: bool, record: Option<&Value>) -> Result<(), String> {
    match (db, record) {
        (true, Some(_)) => Ok(()),
        (false, None) if plan.base.is_none() => Ok(()),
        (false, Some(v)) if plan.base.is_none() && initializing(v) => Ok(()),
        (false, Some(_)) => Err(format!("云端缺少数据库。{MISSING}")),
        _ => Err(MISSING.into()),
    }
}

// Return true only for the exact replacement sealed before the DB write.
// A changed ETag, a matching timestamp or a well-formed SQLite file alone
// never authorize rebuilding the clock.
pub fn verify(record: &Value, hash: &str, size: usize, time: i64) -> Result<bool, String> {
    if record["database_sha256"] == hash {
        let expected = if record["version"] == 3 {
            &record["snapshot_ms"]
        } else {
            &record["updated_ms"]
        };
        if record["database_size"] == size && *expected == time {
            return Ok(false);
        }
    } else if record["checkpoint_pending"] == hash {
        return Ok(true);
    }
    Err(INVALID.into())
}
