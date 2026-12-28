//! Retention only applies to dated archives created by PageHub. The current
//! checkpoint, inline updates and files used for recovery never enter a plan.
use crate::image_store::ImageRef;
use chrono::{Datelike, Local, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const CHANGED: &str = "云端快照或保留规则已变化，请重新预览";
pub const INVALID: &str = "无法确认云端数据库和同步记录完整，已停止清理";

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
pub struct Policy {
    pub automatic: bool,
    recent: u16,
    days: u16,
    weeks: u16,
    months: u16,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            automatic: false,
            recent: 5,
            days: 7,
            weeks: 4,
            months: 6,
        }
    }
}

impl Policy {
    pub fn validate(self) -> Result<(), String> {
        if !(1..=1000).contains(&self.recent)
            || self.days > 366
            || self.weeks > 104
            || self.months > 120
        {
            return Err("请保留 1–1000 份近期快照，日、周、月的上限分别是 366、104、120".into());
        }
        Ok(())
    }
}

pub enum Action<'a> {
    Preview,
    Confirm(&'a str),
    Automatic(&'a str),
}

#[derive(Serialize)]
pub struct File {
    pub name: String,
    pub size: u64,
}

#[derive(Serialize)]
pub struct Preview {
    kept: usize,
    #[serde(skip)]
    pub retained: Vec<String>,
    pub files: Vec<File>,
    pub token: String,
    pub deleted: usize,
    pub verified_images: usize,
}

pub struct Job<'a> {
    pub repair_dir: Option<&'a std::path::Path>,
    pub location: &'a str,
    pub policy: Policy,
    pub action: Action<'a>,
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

impl Job<'_> {
    pub fn plan(
        &self,
        clock: &Value,
        head: &str,
        mut entries: Vec<(File, String)>,
    ) -> Result<Preview, String> {
        self.policy.validate()?;
        let hash = clock["database_sha256"]
            .as_str()
            .filter(|s| crate::image_store::valid_hash(s))
            .ok_or(INVALID)?;
        if !matches!(clock["version"].as_u64(), Some(2 | 3))
            || clock.get("checkpoint_pending").is_some()
            || clock.get("initializing").is_some()
        {
            return Err(INVALID.into());
        }
        let batch = crate::sync_batch::Batch::parse(clock)?;
        let ms = batch
            .map(|b| b.base)
            .or_else(|| clock["updated_ms"].as_i64())
            .ok_or(INVALID)?;
        if !(0..=253_402_214_399_999).contains(&ms) {
            return Err(INVALID.into());
        }
        let checkpoint = chrono::DateTime::from_timestamp_millis(ms)
            .ok_or(INVALID)?
            .with_timezone(&Local)
            .naive_local();
        if let Action::Automatic(expected) = self.action {
            if !self.policy.automatic || expected != hash || clock["version"] != 2 {
                return Err(CHANGED.into());
            }
        }
        entries.sort_unstable_by(|a, b| a.0.name.cmp(&b.0.name));
        if entries.windows(2).any(|w| w[0].0.name == w[1].0.name) {
            return Err(CHANGED.into());
        }
        let today = Local::now().date_naive();
        // The webview supplies no deletion paths. Recompute from fresh metadata,
        // including the retained set, before honoring a preview token.
        let token = crate::sync_delta::hash(
            &serde_json::to_vec(&(
                self.location,
                self.policy,
                head,
                clock,
                today.to_string(),
                checkpoint.to_string(),
                &entries,
            ))
            .map_err(|e| e.to_string())?,
        );
        if let Action::Confirm(expected) = self.action {
            if expected != token {
                return Err(CHANGED.into());
            }
        }
        let mut files: Vec<_> = entries
            .into_iter()
            .map(|(f, _)| f)
            .filter(|f| archive_name(&f.name).is_some() && f.size >= 512 && f.size % 512 == 0)
            .collect();
        let keep = selected(self.policy, &files, today, checkpoint);
        files.retain(|f| !keep.contains(&f.name));
        Ok(Preview {
            kept: keep.len(),
            retained: keep.into_iter().collect(),
            files,
            token,
            deleted: 0,
            verified_images: 0,
        })
    }

    pub fn limit(&self) -> usize {
        match self.action {
            Action::Preview => 0,
            Action::Confirm(_) => usize::MAX,
            Action::Automatic(_) => crate::sync_cleanup::LIMIT,
        }
    }
}

// Collect references from the restored head and retained archives. Only the
// selected provider may satisfy them. A cached copy can hide a missing asset.
#[derive(Default)]
pub struct Images(HashMap<String, ImageRef>);

impl Images {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains(&self, hash: &str) -> bool {
        self.0.contains_key(hash)
    }

    pub fn add(&mut self, refs: Vec<ImageRef>) -> Result<(), String> {
        for image in refs {
            if let Some(prev) = self.0.get(&image.hash) {
                if prev.mime != image.mime || prev.size != image.size {
                    return Err(format!("快照中的图片索引不一致：{}", image.hash));
                }
            } else {
                self.0.insert(image.hash.clone(), image);
            }
        }
        Ok(())
    }

    pub async fn verify<F, Fut>(self, fetch: F) -> Result<usize, String>
    where
        F: Fn(ImageRef) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<u8>, String>>,
    {
        use futures_util::{stream, TryStreamExt};
        let count = self.0.len();
        stream::iter(self.0.into_values().map(Ok::<_, String>))
            .try_for_each_concurrent(4, |image| {
                let download = fetch(image.clone());
                async move {
                    let data = download
                        .await
                        .map_err(|e| format!("无法读取云端图片 {}，已停止清理：{e}", image.hash))?;
                    image
                        .verify(&data)
                        .map_err(|e| format!("已停止清理，云端{e}"))
                }
            })
            .await?;
        Ok(count)
    }
}

// Exercise the same offline restore path as a manual recovery. Nothing is
// opened in the user's library, including embedded legacy image extraction.
pub fn verify_snapshot(data: Vec<u8>, clock: Option<&Value>) -> Result<Vec<ImageRef>, String> {
    let work = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = work.path().join("source.db");
    if let Some(record) = clock {
        if record["database_size"] != data.len()
            || record["database_sha256"] != crate::sync_delta::hash(&data)
        {
            return Err(INVALID.into());
        }
    }
    std::fs::write(&path, data).map_err(|e| e.to_string())?;
    crate::local_backup::snapshot_time(&path)?;
    if let Some(record) = clock {
        if let Some(batch) = crate::sync_pair::parse(record)? {
            batch.from_checkpoint(&path)?;
        }
        if record["updated_ms"] != crate::local_backup::snapshot_time(&path)? {
            return Err(INVALID.into());
        }
        crate::sync_pair::verified_state(record, &path)?;
    }
    let (db, _) =
        crate::local_backup::restore_database(&path, work.path(), &work.path().join("trial.db"))?;
    let orphan:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM reader_notes n WHERE NOT EXISTS(SELECT 1 FROM items WHERE id=n.item_id))
        OR EXISTS(SELECT 1 FROM image_refs r WHERE NOT EXISTS(SELECT 1 FROM items WHERE id=r.item_id))",[],|r|r.get(0)).map_err(|e|e.to_string())?;
    if orphan {
        return Err("批注或图片引用缺少所属文章".into());
    }
    let mut refs = crate::image_store::refs(&db, None)?;
    // Embedded legacy images were already extracted and verified in this
    // isolated directory and do not depend on any external copy.
    if work.path().join("assets").is_dir() {
        refs.retain(|image| image.cached(work.path()).is_err());
    }
    Ok(refs)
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
    fn images_reject_conflicting_metadata_for_a_shared_hash() {
        let mut images = Images::default();
        let mut image = ImageRef {
            source: String::new(),
            hash: "a".repeat(64),
            mime: "image/png".into(),
            size: 100,
        };
        images.add(vec![image.clone()]).unwrap();
        image.size += 1;
        assert!(images.add(vec![image.clone()]).is_err());
        image.size -= 1;
        image.mime = "image/jpeg".into();
        assert!(images.add(vec![image]).is_err());
    }

    #[test]
    fn recovery_trial_rejects_corrupt_content_and_mismatched_checkpoint() {
        let data = fixture();
        let mut record = serde_json::json!({"version":2,"updated_ms":1735689600000i64,"database_size":data.len(),"database_sha256":crate::sync_delta::hash(&data)});
        verify_snapshot(data.clone(), Some(&record)).unwrap();
        record["updated_ms"] = 0.into();
        assert!(verify_snapshot(data.clone(), Some(&record)).is_err());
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
            automatic: false,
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
            ..policy
        };
        let kept = selected(only_recent, &files, today, head);
        assert_eq!(kept, HashSet::from([0, 9, 10].map(|i| file(all[i]).name)));
    }

    #[test]
    fn confirmation_bound_to_inventory_policy_and_checkpoint() {
        let policy = Policy {
            automatic: false,
            recent: 1,
            days: 0,
            weeks: 0,
            months: 0,
        };
        assert!(Policy {
            recent: 0,
            ..policy
        }
        .validate()
        .is_err());
        let job = Job {
            repair_dir: None,
            location: "a",
            policy,
            action: Action::Preview,
        };
        let hash = "a".repeat(64);
        let mut clock =
            serde_json::json!({"version":2,"database_sha256":hash,"updated_ms":1735689600000i64});
        let inventory = || {
            vec![
                (file("20221231_120000"), "old".to_string()),
                (file("20231231_120000"), "new".to_string()),
            ]
        };
        let preview = job.plan(&clock, "head", inventory()).unwrap();
        assert_eq!(preview.files.len(), 1);
        assert_eq!(preview.kept, 1);
        assert_eq!(job.limit(), 0);
        let confirm = Job {
            action: Action::Confirm(&preview.token),
            ..job
        };
        assert!(confirm.plan(&clock, "head", inventory()).is_ok());
        let mut changed = inventory();
        changed[0].1.push('x');
        assert!(confirm.plan(&clock, "head", changed).is_err());
        assert!(confirm.plan(&clock, "other", inventory()).is_err());
        let auto = Job {
            action: Action::Automatic(&hash),
            ..job
        };
        assert!(auto.plan(&clock, "head", inventory()).is_err());
        let auto = Job {
            policy: Policy {
                automatic: true,
                ..policy
            },
            ..auto
        };
        assert!(auto.plan(&clock, "head", inventory()).is_ok());
        assert_eq!(auto.limit(), 12);
        let updated = Job {
            policy: Policy::default(),
            ..confirm
        };
        assert!(updated.plan(&clock, "head", inventory()).is_err());
        clock["checkpoint_pending"] = serde_json::json!(hash);
        assert!(auto.plan(&clock, "head", inventory()).is_err());
    }
}
