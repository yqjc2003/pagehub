//! The cloud clock is also a bounded write-ahead batch. A single conditional
//! clock replacement commits an edit; pagehub.db remains the last checkpoint.
//! No external optional delta files are dependencies of the active batch.
use crate::{
    sync_decision::{SyncPlan, LOCAL_CHANGED},
    sync_delta,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::path::Path;

const MAX_STEPS: usize = 8;
const MAX_RECORD: usize = 60 * 1024;
const DAY: i64 = 86_400_000;
pub const INVALID: &str = "云端增量记录与快照不匹配或已损坏，已停止同步并保留本机资料库";

pub struct Batch {
    pub base: i64,
    pub time: i64,
    pub snapshot: String,
    pub head: String,
    pub sealed: Option<String>,
    since: i64,
    steps: Vec<Value>,
}

fn checksum(record: &Value) -> String {
    let mut data = record.clone();
    data.as_object_mut().unwrap().remove("batch_sha256");
    sync_delta::hash(data.to_string().as_bytes())
}

impl Batch {
    pub fn parse(record: &Value) -> Result<Option<Self>, String> {
        if record["version"] != 3 {
            if record.get("updates").is_some() || record.get("batch_sha256").is_some() {
                return Err(INVALID.into());
            }
            return Ok(None);
        }
        let base = record["snapshot_ms"].as_i64().ok_or(INVALID)?;
        let time = record["updated_ms"].as_i64().ok_or(INVALID)?;
        let since = record["since_ms"].as_i64().ok_or(INVALID)?;
        let snapshot = record["database_sha256"]
            .as_str()
            .ok_or(INVALID)?
            .to_string();
        if record
            .get("checkpoint_pending")
            .is_some_and(|v| !v.as_str().is_some_and(crate::image_store::valid_hash))
        {
            return Err(INVALID.into());
        }
        let steps = record["updates"].as_array().ok_or(INVALID)?;
        if base < 0
            || since <= 0
            || steps.is_empty()
            || steps.len() > MAX_STEPS
            || !crate::image_store::valid_hash(&snapshot)
            || record["batch_sha256"] != checksum(record)
        {
            return Err(INVALID.into());
        }
        let mut previous = base;
        let mut head = String::new();
        for step in steps {
            let next = step["target_ms"].as_i64().ok_or(INVALID)?;
            head = step["database_sha256"].as_str().ok_or(INVALID)?.to_string();
            if step["version"] != 1
                || step["base_ms"] != previous
                || next <= previous
                || !crate::image_store::valid_hash(&head)
            {
                return Err(INVALID.into());
            }
            previous = next;
        }
        if previous != time {
            return Err(INVALID.into());
        }
        let sealed = record["checkpoint_pending"].as_str().map(str::to_owned);
        Ok(Some(Self {
            base,
            time,
            snapshot,
            head,
            sealed,
            since,
            steps: steps.clone(),
        }))
    }

    pub fn due(&self) -> bool {
        self.sealed.is_some()
            || self.steps.len() >= MAX_STEPS
            || chrono::Utc::now()
                .timestamp_millis()
                .saturating_sub(self.since)
                >= DAY
    }

    pub fn seal(record: &Value, next_hash: &str) -> Value {
        let mut copy = record.clone();
        copy["checkpoint_pending"] = json!(next_hash);
        copy["checkpoint_writer"] = json!(crate::sync_writer::ticket());
        if copy["version"] == 3 {
            copy["batch_sha256"] = json!(checksum(&copy));
        }
        copy
    }

    fn replay(&self, path: &Path, mut time: i64) -> Result<(), String> {
        if crate::local_backup::snapshot_time(path)? != time {
            return Err(INVALID.into());
        }
        for step in &self.steps {
            let target = step["target_ms"].as_i64().ok_or(INVALID)?;
            if target <= time {
                continue;
            }
            if step["base_ms"] != time {
                return Err(INVALID.into());
            }
            sync_delta::replay(
                path,
                step.to_string().as_bytes(),
                time,
                target,
                step["database_sha256"].as_str().ok_or(INVALID)?,
            )
            .map_err(|_| INVALID)?;
            time = target;
        }
        if time != self.time || crate::local_backup::snapshot_time(path)? != time {
            return Err(INVALID.into());
        }
        Ok(())
    }

    // Always apply on a disposable file. A failed local fast path can retry
    // from the downloaded checkpoint. A damaged checkpoint must fail closed.
    pub fn from_checkpoint(&self, path: &Path) -> Result<(), String> {
        if crate::sync_merge::file_hash(path)? != self.snapshot {
            return Err(INVALID.into());
        }
        self.replay(path, self.base)
    }

    pub fn from_local(
        &self,
        plan: &SyncPlan,
        mode: &str,
        db: &Connection,
        path: &Path,
        local: i64,
    ) -> Result<(), String> {
        let start = plan.delta_base(mode, local).ok_or(INVALID)?;
        if start >= self.time || start < self.base {
            return Err(INVALID.into());
        }
        let temp =
            tempfile::tempdir_in(path.parent().ok_or(INVALID)?).map_err(|e| e.to_string())?;
        let tmp = temp.path().join("batch.db");
        if start == local {
            crate::local_backup::snapshot(db, &tmp)?;
        } else {
            let cache = Connection::open_with_flags(
                plan.ancestor.as_ref().ok_or(INVALID)?,
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(|_| INVALID)?;
            crate::local_backup::snapshot(&cache, &tmp)?;
        }
        self.replay(&tmp, start)?;
        std::fs::rename(tmp, path).map_err(|e| e.to_string())
    }

    pub fn verify(&self, plan: &SyncPlan) -> Result<(), String> {
        if plan.publishing.as_ref().is_some_and(|h| h != &self.head) {
            return Err(LOCAL_CHANGED.into());
        }
        Ok(())
    }
}

pub fn candidate(
    plan: &SyncPlan,
    mode: &str,
    local: i64,
    record: &Value,
    batch: Option<&Batch>,
) -> bool {
    plan.automatic
        && plan.retry.is_none()
        && crate::sync_pair::state(record).is_some()
        && !plan.startup
        && plan.replica.is_none()
        && mode == "bidirectional"
        && plan.publishing.is_none()
        && plan.resolution.is_none()
        && plan.ancestor.is_some()
        && plan.started == Some(local)
        && plan
            .base
            .is_some_and(|base| base < local && record["updated_ms"] == base)
        && (record["version"] == 2 || batch.is_some())
        && record.get("checkpoint_pending").is_none()
        && !batch.is_some_and(Batch::due)
        && record["database_sha256"]
            .as_str()
            .is_some_and(crate::image_store::valid_hash)
}

// Validate the proposed edit by replaying it from the last successful local
// sync. Untracked settings changes, missing journal rows and oversized edits
// fall back to the existing whole-snapshot publisher.
pub fn prepare(db: &Connection, plan: &SyncPlan, path: &Path, record: &Value) -> Option<Value> {
    let base = plan.base?;
    let local = plan.started?;
    let anchor = plan.ancestor.as_ref()?;
    if crate::local_backup::snapshot_time(path).ok()? != local {
        return None;
    }
    let hash = crate::sync_merge::file_hash(path).ok()?;
    let (_, data) = sync_delta::outgoing(db, plan, path, Some(base), &hash)?;
    if data.len() > MAX_RECORD {
        return None;
    }
    let mut next = record.clone();
    if next["version"] == 2 {
        next["version"] = json!(3);
        next["snapshot_ms"] = json!(base);
        next["since_ms"] = json!(chrono::Utc::now().timestamp_millis());
        next["updates"] = json!([]);
    }
    next["updates"]
        .as_array_mut()?
        .push(serde_json::from_slice(&data).ok()?);
    next["updated_ms"] = json!(local);
    next["batch_sha256"] = json!(checksum(&next));
    let len = next.to_string().len();
    if len > MAX_RECORD || len as u64 >= path.metadata().ok()?.len() {
        return None;
    }
    let batch = Batch::parse(&next).ok()??;
    let work = tempfile::tempdir_in(path.parent()?).ok()?;
    let tmp = work.path().join("verify.db");
    let cache = Connection::open_with_flags(anchor, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let origin: String = cache
        .query_row("SELECT state FROM merge_origin", [], |row| row.get(0))
        .ok()?;
    if sync_delta::fingerprint(&cache).ok()? != origin
        || crate::sync_pair::state(record) != Some(origin.as_str())
        || plan
            .base_state
            .as_ref()
            .is_some_and(|state| *state != origin)
    {
        return None;
    }
    crate::local_backup::snapshot(&cache, &tmp).ok()?;
    batch.replay(&tmp, base).ok()?;
    Some(next)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::sync_delta::Cut;

    pub fn accept(db: &Connection, dir: &Path) -> i64 {
        let time = crate::collection_clock(db).unwrap();
        let cut = Cut::capture(db, "main", None).unwrap();
        cut.acknowledge(db, time).unwrap();
        crate::sync_merge::remember(dir, db, &cut, time).unwrap();
        time
    }

    pub fn automatic(db: &Connection, dir: &Path, base: i64) -> SyncPlan {
        let cut = Cut::capture(db, "main", Some(base)).unwrap();
        SyncPlan {
            base: Some(base),
            started: Some(crate::collection_clock(db).unwrap()),
            automatic: true,
            ancestor: crate::sync_merge::ancestor(dir, &cut),
            cut: Some(cut),
            ..Default::default()
        }
    }

    #[test]
    fn can_append_after_pruning_all_acknowledged_rows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = crate::sync_delta::tests::open(root);
        db.execute_batch("INSERT INTO items(title) VALUES('first')")
            .unwrap();
        let base = accept(&db, root);
        let original = root.join("first.db");
        crate::local_backup::snapshot(&db, &original).unwrap();
        let record = json!({"version":2,"database_sha256":crate::sync_merge::file_hash(&original).unwrap(),"updated_ms":base,"state_sha256":crate::sync_pair::file_state(&original).unwrap()});
        db.execute_batch("UPDATE journal.sync_changes SET created_at='2000-01-01'")
            .unwrap();
        assert_eq!(crate::sync_journal::prune(&db, "main", base).unwrap(), 1);
        db.execute_batch("UPDATE items SET title='second'").unwrap();
        let plan = automatic(&db, root, base);
        let file = root.join("next.db");
        crate::local_backup::snapshot(&db, &file).unwrap();
        let next = prepare(&db, &plan, &file, &record).unwrap();
        Batch::parse(&next)
            .unwrap()
            .unwrap()
            .from_checkpoint(&original)
            .unwrap();
        assert_eq!(
            Connection::open(original)
                .unwrap()
                .query_row("SELECT title FROM items", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "second"
        );
    }

    #[test]
    fn bounded_batch_has_no_untracked_edits_or_private_settings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = crate::sync_delta::tests::open(root);
        db.execute_batch(
            "INSERT INTO items(title,body) VALUES('before','unchanged body');
            INSERT INTO settings VALUES('ai_system_prompt','private')",
        )
        .unwrap();
        let base = accept(&db, root);
        let original = root.join("first.db");
        crate::local_backup::snapshot(&db, &original).unwrap();
        let record = json!({"version":2,"database_sha256":crate::sync_merge::file_hash(&original).unwrap(),"updated_ms":base,"state_sha256":crate::sync_pair::file_state(&original).unwrap()});
        db.execute_batch("UPDATE items SET title='new'").unwrap();
        let plan = automatic(&db, root, base);
        let file = root.join("next.db");
        crate::local_backup::snapshot(&db, &file).unwrap();
        assert!(candidate(
            &plan,
            "bidirectional",
            plan.started.unwrap(),
            &record,
            None
        ));
        assert!(!candidate(
            &plan,
            "push",
            plan.started.unwrap(),
            &record,
            None
        ));
        let next = prepare(&db, &plan, &file, &record).unwrap();
        assert!(
            !next.to_string().contains("private") && !next.to_string().contains("unchanged body")
        );
        let mut oversized = record.clone();
        oversized["padding"] = json!("x".repeat(MAX_RECORD));
        assert!(prepare(&db, &plan, &file, &oversized).is_none());
        let mut corrupt = next.clone();
        corrupt["updates"][0]["changes"][0]["data"]["title"] = json!("bad");
        assert!(Batch::parse(&corrupt).is_err());
        let mut expired = next.clone();
        expired["since_ms"] = json!(1);
        expired["batch_sha256"] = json!(checksum(&expired));
        assert!(Batch::parse(&expired).unwrap().unwrap().due());
        let seal = Batch::seal(&next, &"0".repeat(64));
        assert!(Batch::parse(&seal).unwrap().unwrap().due());
        let batch = Batch::parse(&next).unwrap().unwrap();
        assert!(batch.from_checkpoint(&file).is_err());
        batch.from_checkpoint(&original).unwrap();
        assert_eq!(
            crate::local_backup::snapshot_time(&original).unwrap(),
            plan.started.unwrap()
        );
        db.execute_batch("INSERT INTO settings VALUES('mcp_enabled','true')")
            .unwrap();
        let other = root.join("settings.db");
        crate::local_backup::snapshot(&db, &other).unwrap();
        assert!(prepare(&db, &plan, &other, &record).is_none());
    }
}
