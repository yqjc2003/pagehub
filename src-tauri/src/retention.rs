//! Retention only applies to dated archives created by PageHub. The current
//! checkpoint, inline updates and files used for recovery never enter a plan.
use chrono::{Datelike, Local, NaiveDate, NaiveDateTime};
use serde_json::Value;
use std::collections::HashSet;

pub const CHANGED: &str = "云端快照已变化，已停止清理";
pub const INVALID: &str = "无法确认云端数据库和同步记录完整，已停止清理";

#[derive(Clone, Copy)]
struct Policy {
    recent: u16,
    days: u16,
    weeks: u16,
    months: u16,
}

const POLICY: Policy = Policy {
    recent: 5,
    days: 7,
    weeks: 4,
    months: 6,
};

pub struct File {
    pub name: String,
    pub size: u64,
}

pub struct Plan {
    pub retained: Vec<String>,
    pub files: Vec<File>,
}

// Bind cleanup to the exact version accepted by sync. A version 3 record
// can advance without replacing the underlying database checkpoint.
pub struct Job {
    pub time: i64,
    pub state: String,
    pub checkpoint: Option<String>,
}

pub fn archive_name(name: &str) -> Option<(NaiveDateTime, u32)> {
    let stem = name.strip_prefix("pagehub_")?.strip_suffix(".db")?;
    let stamp = stem.get(..15)?;
    let date = NaiveDateTime::parse_from_str(stamp, "%Y%m%d_%H%M%S").ok()?;
    if date.format("%Y%m%d_%H%M%S").to_string() != stamp || date.year() < 1970 {
        return None;
    }
    let tail = &stem[15..];
    let n = if tail.is_empty() {
        1
    } else if let Some(id) = tail.strip_prefix("_完整_") {
        let uuid = uuid::Uuid::parse_str(id).ok()?;
        if uuid.get_version_num() != 4 || uuid.simple().to_string() != id {
            return None;
        }
        u32::MAX
    } else {
        let s = tail.strip_prefix('_')?;
        let n = s.parse::<u32>().ok()?;
        if n < 2 || n.to_string() != s {
            return None;
        }
        n
    };
    Some((date, n))
}

fn selected(
    policy: Policy,
    files: &[File],
    today: NaiveDate,
    checkpoint: NaiveDateTime,
) -> HashSet<String> {
    let mut sorted: Vec<_> = files
        .iter()
        .filter_map(|f| Some((archive_name(&f.name)?, &f.name)))
        .collect();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    let mut keep = HashSet::new();
    let (mut days, mut weeks, mut months) = (HashSet::new(), HashSet::new(), HashSet::new());
    let week =
        |date: NaiveDate| date.num_days_from_ce() - date.weekday().num_days_from_monday() as i32;
    let month = |date: NaiveDate| date.year() * 12 + date.month0() as i32;
    let mut rank = 0;
    for ((stamp, _), name) in sorted {
        let date = stamp.date();
        // A rollback or a wrong system clock must not discard newer history.
        if stamp > checkpoint || date > today {
            keep.insert(name.clone());
            continue;
        }
        let daily = (today - date).num_days() < i64::from(policy.days) && days.insert(date);
        let weekly =
            (week(today) - week(date)) / 7 < i32::from(policy.weeks) && weeks.insert(week(date));
        let monthly =
            month(today) - month(date) < i32::from(policy.months) && months.insert(month(date));
        if rank < policy.recent as usize || daily || weekly || monthly {
            keep.insert(name.clone());
        }
        rank += 1;
    }
    keep
}

impl Job {
    pub fn plan(&self, clock: &Value, mut files: Vec<File>) -> Result<Plan, String> {
        let batch = crate::sync_pair::parse(clock)?;
        if clock.get("checkpoint_pending").is_some() || clock.get("initializing").is_some() {
            return Err(INVALID.into());
        }
        if clock["updated_ms"] != self.time
            || crate::sync_pair::state(clock).is_some_and(|state| state != self.state)
            || self
                .checkpoint
                .as_ref()
                .is_some_and(|hash| clock["database_sha256"] != *hash)
        {
            return Err(CHANGED.into());
        }
        let ms = batch.map_or(self.time, |b| b.base);
        if !(0..=253_402_214_399_999).contains(&ms) {
            return Err(INVALID.into());
        }
        let checkpoint = chrono::DateTime::from_timestamp_millis(ms)
            .ok_or(INVALID)?
            .with_timezone(&Local)
            .naive_local();
        files.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        if files.windows(2).any(|w| w[0].name == w[1].name) {
            return Err(CHANGED.into());
        }
        files.retain(|f| archive_name(&f.name).is_some() && f.size >= 512 && f.size % 512 == 0);
        let keep = selected(POLICY, &files, Local::now().date_naive(), checkpoint);
        files.retain(|f| !keep.contains(&f.name));
        files.truncate(crate::sync_cleanup::LIMIT);
        if !files.is_empty() && keep.is_empty() {
            return Err(INVALID.into());
        }
        Ok(Plan {
            retained: keep.into_iter().collect(),
            files,
        })
    }
}

// Exercise the same offline restore path as a manual recovery. Nothing is
// opened in the user's library, including embedded legacy image extraction.
pub fn verify_snapshot(data: Vec<u8>, head: Option<(&Value, &Job)>) -> Result<(), String> {
    let work = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = work.path().join("source.db");
    if let Some((record, _)) = head {
        if record["database_size"] != data.len()
            || record["database_sha256"] != crate::sync_delta::hash(&data)
        {
            return Err(INVALID.into());
        }
    }
    std::fs::write(&path, data).map_err(|e| e.to_string())?;
    crate::local_backup::snapshot_time(&path)?;
    if let Some((record, job)) = head {
        if let Some(batch) = crate::sync_pair::parse(record)? {
            batch.from_checkpoint(&path)?;
        }
        if record["updated_ms"] != crate::local_backup::snapshot_time(&path)? {
            return Err(INVALID.into());
        }
        if crate::sync_pair::verified_state(record, &path)? != job.state {
            return Err(CHANGED.into());
        }
    }
    let (db, _) =
        crate::local_backup::restore_database(&path, work.path(), &work.path().join("trial.db"))?;
    let orphan:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM reader_notes n WHERE NOT EXISTS(SELECT 1 FROM items WHERE id=n.item_id))
        OR EXISTS(SELECT 1 FROM image_refs r WHERE NOT EXISTS(SELECT 1 FROM items WHERE id=r.item_id))",[],|r|r.get(0)).map_err(|e|e.to_string())?;
    if orphan {
        return Err("批注或图片引用缺少所属文章".into());
    }
    Ok(())
}

#[cfg(test)]
pub fn fixture_job(data: &[u8]) -> Job {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.db");
    std::fs::write(&path, data).unwrap();
    Job {
        time: crate::local_backup::snapshot_time(&path).unwrap(),
        state: crate::sync_pair::file_state(&path).unwrap(),
        checkpoint: Some(crate::sync_delta::hash(data)),
    }
}

#[cfg(test)]
pub fn fixture() -> Vec<u8> {
    fixture_with_image(None)
}

#[cfg(test)]
pub fn fixture_with_image(bytes: Option<&[u8]>) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snapshot.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    crate::initialize_database(&db).unwrap();
    db.execute_batch("INSERT INTO items(title) VALUES('retained'); UPDATE sync_clock SET updated_ms=1735689600000").unwrap();
    if let Some(bytes) = bytes {
        let image =
            crate::image_store::save(dir.path(), "source".into(), "image/png".into(), bytes)
                .unwrap();
        let id: String = db
            .query_row("SELECT id FROM items LIMIT 1", [], |r| r.get(0))
            .unwrap();
        crate::image_store::insert(&db, &id, &image).unwrap();
        db.execute_batch("UPDATE sync_clock SET updated_ms=1735689600000")
            .unwrap();
    }
    drop(db);
    std::fs::read(path).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> File {
        File {
            name: format!("pagehub_{name}.db"),
            size: 4096,
        }
    }

    #[test]
    fn recovery_trial_rejects_corrupt_content_and_mismatched_checkpoint() {
        let data = fixture();
        let job = fixture_job(&data);
        let mut record = serde_json::json!({"version":2,"updated_ms":1735689600000i64,"database_size":data.len(),"database_sha256":crate::sync_delta::hash(&data)});
        verify_snapshot(data.clone(), Some((&record, &job))).unwrap();
        record["updated_ms"] = 0.into();
        assert!(verify_snapshot(data.clone(), Some((&record, &job))).is_err());
        assert!(verify_snapshot(vec![0; data.len()], None).is_err());
    }

    #[test]
    fn recognizes_only_canonical_history_names() {
        assert!(archive_name(&file("20240229_121212").name).is_some());
        let full = format!(
            "pagehub_20240229_121212_完整_{}.db",
            uuid::Uuid::new_v4().simple()
        );
        assert!(archive_name(&full).is_some());
        for name in [
            "pagehub.db",
            "pagehub.sync.json",
            "../pagehub_20250228_123456.db",
            "pagehub_20240229_121212_未完成_2ace3def.db",
            "pagehub_20260229_000000.db",
            "pagehub_20250101_112233_01.db",
            "pagehub_20250101_112233_1.db",
            "pagehub_20250101_112233_副本.db",
            "pagehub_20250101_112233_完整_abc.db",
            "pagehub_20250101_112233.db.bak",
            "pagehub_20251231_235959.db/other",
        ] {
            assert!(archive_name(name).is_none(), "{name}");
        }
    }

    #[test]
    fn tiers_use_local_calendar_boundaries_numeric_suffixes_and_union() {
        let today = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(); // Monday
        let head = today.and_hms_opt(18, 0, 0).unwrap();
        let all = [
            "20260105_120000_10",
            "20260105_120000_2",
            "20260105_120000",
            "20260104_130000",
            "20260104_110000",
            "20260102_120000",
            "20251231_100000",
            "20251201_100000",
            "20251125_180000",
            "20260105_190000",
            "20270101_120000",
        ];
        let files = all.iter().rev().map(|s| file(s)).collect::<Vec<_>>();
        let policy = Policy {
            recent: 2,
            days: 2,
            weeks: 2,
            months: 2,
        };
        let kept = selected(policy, &files, today, head);
        let expected = [0, 1, 3, 6, 9, 10].map(|i| file(all[i]).name);
        assert_eq!(kept, HashSet::from(expected));
        let only_recent = Policy {
            recent: 1,
            days: 0,
            weeks: 0,
            months: 0,
        };
        let kept = selected(only_recent, &files, today, head);
        assert_eq!(kept, HashSet::from([0, 9, 10].map(|i| file(all[i]).name)));
    }

    #[test]
    fn cleanup_requires_the_accepted_version_and_skips_incomplete_publications() {
        let state = "a".repeat(64);
        let hash = "b".repeat(64);
        let job = Job {
            time: 1735689600000,
            state: state.clone(),
            checkpoint: None,
        };
        let mut clock = serde_json::json!({"version":2, "database_sha256":hash,
            "database_size":4096, "updated_ms":job.time, "state_sha256":state});
        let inventory = || {
            (1..=6)
                .map(|i| file(&format!("20221231_12000{i}")))
                .collect()
        };
        let plan = job.plan(&clock, inventory()).unwrap();
        assert_eq!(plan.files.len(), 1);
        assert_eq!(plan.retained.len(), 5);
        clock["updated_ms"] = (job.time + 1).into();
        assert!(job.plan(&clock, inventory()).is_err());
        clock["updated_ms"] = job.time.into();
        clock["state_sha256"] = "c".repeat(64).into();
        assert!(job.plan(&clock, inventory()).is_err());
        clock["state_sha256"] = state.into();
        clock["checkpoint_pending"] = hash.into();
        assert!(job.plan(&clock, inventory()).is_err());
    }
}
