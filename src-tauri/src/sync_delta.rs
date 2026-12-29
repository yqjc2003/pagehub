//! Optional, one-hop deltas. The existing snapshot and its clock are always
//! committed first. A delta is a disposable accelerator, never a new sync head.
use crate::{sync_decision::SyncPlan, sync_journal::TRACKED};
use ring::digest::{Context, SHA256};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_ROWS: usize = 2048;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

// Optional traffic must not hold up the authoritative snapshot on a slow provider.
pub async fn optional<T>(work: impl std::future::Future<Output = Option<T>>) -> Option<T> {
    tokio::time::timeout(std::time::Duration::from_secs(15), work)
        .await
        .ok()
        .flatten()
}

pub async fn publish(work: impl std::future::Future<Output = bool>) -> &'static str {
    if optional(async { work.await.then_some(()) }).await.is_some() {
        "，已附加增量包"
    } else {
        "，增量包未发布，完整快照可用"
    }
}

pub struct Cut {
    pub(super) location: String,
    pub(super) device: String,
    clock: i64,
    baseline: i64,
    sequence: i64,
    pub(super) previous: Option<(i64, i64)>,
}

impl Cut {
    pub fn capture(db: &Connection, location: &str, synced: Option<i64>) -> rusqlite::Result<Self> {
        db.query_row(
            "SELECT device_id,updated_ms,base_sequence,max(base_sequence,coalesce((SELECT max(sequence) FROM journal.sync_changes),0)),
                    c.sequence,c.snapshot_ms
             FROM journal.sync_device d CROSS JOIN main.sync_clock
             LEFT JOIN journal.sync_cursors c ON c.source_device=d.device_id AND c.location_id=?1
             WHERE d.singleton=1 AND id=1 AND observed_ms=updated_ms",
            [location], |r| {
                let previous = r.get::<_, Option<i64>>(4)?.zip(r.get(5)?)
                    .filter(|&(_, ms)| Some(ms)==synced);
                Ok(Self {location:location.into(),device:r.get(0)?,clock:r.get(1)?,baseline:r.get(2)?,
                    sequence:r.get(3)?,previous})
            })
    }

    pub fn acknowledge(&self, db: &Connection, time: i64) -> rusqlite::Result<()> {
        let restored;
        let cut = if time == self.clock {
            self
        } else {
            restored = Self::capture(db, &self.location, None)?;
            if restored.clock != time {
                return Ok(());
            }
            &restored
        };
        db.execute(
            "INSERT INTO journal.sync_cursors(location_id,source_device,sequence,snapshot_ms)
             SELECT ?1,device_id,?2,?3 FROM journal.sync_device WHERE device_id=?4 AND base_sequence=?5
             ON CONFLICT(location_id,source_device) DO UPDATE SET
                sequence=excluded.sequence,snapshot_ms=excluded.snapshot_ms
             WHERE excluded.sequence>sync_cursors.sequence OR
               (excluded.sequence=sync_cursors.sequence AND excluded.snapshot_ms IS NOT sync_cursors.snapshot_ms)",
            params![cut.location,cut.sequence,time,cut.device,cut.baseline])?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    version: u8,
    device: String,
    after: i64,
    through: i64,
    base_ms: i64,
    target_ms: i64,
    database_sha256: String,
    state_sha256: String,
    changes: Vec<Change>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Operation {
    Delete,
    Put,
    Patch,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    pub kind: String,
    pub key: String,
    pub op: Operation,
    pub data: Map<String, Value>,
}

// The path is derived solely from a validated snapshot fingerprint, never from a remote path.
pub fn name(hash: &str) -> Option<String> {
    crate::image_store::valid_hash(hash).then(|| format!("pagehub.delta-{hash}.json"))
}

pub(crate) use crate::image_store::content_hash as hash;

// Compare logical data, ignoring SQLite page layout and disposable search revisions.
// Live connections also contain device-local AI settings.
pub(super) fn fingerprint(db: &Connection) -> Result<String> {
    let mut digest = Context::new(&SHA256);
    for (table, order) in [
        ("items", "id"),
        ("reader_notes", "id"),
        ("image_refs", "item_id,source"),
        ("custom_tags", "name"),
        ("settings", "key"),
    ] {
        digest.update(table.as_bytes());
        let mut stmt = db.prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))?;
        let n = stmt.column_count();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if table == "settings"
                && crate::local_backup::AI_KEYS.contains(&row.get::<_, String>(0)?.as_str())
            {
                continue;
            }
            for i in 0..n {
                use rusqlite::types::ValueRef::*;
                match row.get_ref(i)? {
                    Null => digest.update(b"n"),
                    Integer(value) => {
                        digest.update(b"i");
                        digest.update(&value.to_le_bytes());
                    }
                    Text(text) => {
                        digest.update(b"t");
                        digest.update(&(text.len() as u64).to_le_bytes());
                        digest.update(text);
                    }
                    _ => return Err("unsupported column".into()),
                }
            }
        }
    }
    Ok(digest
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub(super) fn schema(kind: &str) -> Result<(&'static str, String, Vec<&'static str>)> {
    let &(table, _, _, fields) = TRACKED
        .iter()
        .find(|e| e.1 == kind)
        .ok_or("unknown entity")?;
    Ok((
        table,
        match kind {
            "image" => "item_id=json_extract(?1,'$[0]') AND source=json_extract(?1,'$[1]')",
            "tag" => "name=?1 COLLATE NOCASE",
            _ => "id=?1",
        }
        .to_owned(),
        fields.split_whitespace().collect(),
    ))
}

#[derive(Default)]
struct Touched {
    transient: bool,
    created: bool,
    removed: bool,
    fields: BTreeSet<String>,
}

fn build(
    db: &Connection,
    cut: &Cut,
    snapshot: &Path,
    base: i64,
    after: i64,
    hash: &str,
) -> Result<Vec<u8>> {
    // Read field names only. Intermediate drafts, deleted bodies and the
    // journal itself must never be sent to a cloud location.
    let mut touched = BTreeMap::<(String, String), Touched>::new();
    let mut stmt = db.prepare(
        "SELECT entity_type,entity_id,operation,j.key
         FROM journal.sync_changes c LEFT JOIN json_each(c.payload) j
         WHERE sequence>?1 AND sequence<=?2 AND device_id=?3 ORDER BY sequence",
    )?;
    let mut rows = stmt.query(params![after, cut.sequence, cut.device])?;
    while let Some(row) = rows.next()? {
        let first_create = row.get_ref(2)?.as_str()? == "create";
        let entry = touched
            .entry((row.get(0)?, row.get(1)?))
            .or_insert_with(|| Touched {
                transient: first_create,
                ..Default::default()
            });
        match row.get_ref(2)?.as_str()? {
            "create" => entry.created = true,
            "delete" => entry.removed = true,
            _ => (),
        }
        if let Some(field) = row.get(3)? {
            entry.fields.insert(field);
        }
    }
    drop(rows);
    drop(stmt);
    let copy = Connection::open_with_flags(snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if crate::collection_clock(&copy)? != cut.clock {
        return Err("snapshot changed".into());
    }
    let mut changes = Vec::new();
    let mut size = 0;
    for ((kind, key), entry) in touched {
        let (table, selector, fields) = schema(&kind)?;
        let columns = fields
            .iter()
            .filter(|f| entry.created || entry.fields.contains(**f))
            .map(|f| format!("'{f}',{f}"))
            .collect::<Vec<_>>()
            .join(",");
        let query = format!("SELECT json_object({columns}) FROM {table} WHERE {selector}");
        let json: Option<String> = copy.query_row(&query, [&key], |r| r.get(0)).optional()?;
        let (op, data) = if let Some(json) = json {
            size += json.len() + key.len();
            if size > MAX_BYTES {
                return Err("oversized delta".into());
            }
            (
                if entry.created {
                    Operation::Put
                } else {
                    Operation::Patch
                },
                serde_json::from_str(&json)?,
            )
        } else if entry.transient {
            // Created and deleted within this interval. Even its key stays local.
            continue;
        } else if entry.removed {
            (Operation::Delete, Map::new())
        } else {
            return Err("missing row".into());
        };
        changes.push(Change {
            kind,
            key,
            op,
            data,
        });
    }
    if changes.is_empty() {
        return Err("empty delta".into());
    }
    let bytes = serde_json::to_vec(&Packet {
        version: 1,
        device: cut.device.clone(),
        after,
        through: cut.sequence,
        base_ms: base,
        target_ms: cut.clock,
        database_sha256: hash.into(),
        state_sha256: fingerprint(&copy)?,
        changes,
    })?;
    if bytes.len() > MAX_BYTES || bytes.len() as u64 >= snapshot.metadata()?.len() {
        return Err("use snapshot".into());
    }
    Ok(bytes)
}

pub fn outgoing(
    db: &Connection,
    plan: &SyncPlan,
    snapshot: &Path,
    remote: Option<i64>,
    hash: &str,
) -> Option<(String, Vec<u8>)> {
    let cut = plan.cut.as_ref()?;
    let (after, base) = cut.previous?;
    if plan.resolution.is_some()
        || plan.retry.is_some()
        || Some(base) != remote
        || cut.clock <= base
        || after < cut.baseline
        || cut.sequence <= after
        || cut.sequence - after > MAX_ROWS as i64
    {
        return None;
    }
    Some((
        name(hash)?,
        build(db, cut, snapshot, base, after, hash).ok()?,
    ))
}

pub fn eligible(plan: &SyncPlan, mode: &str, local: i64, remote: i64) -> bool {
    plan.delta_base(mode, local)
        .is_some_and(|base| remote > base)
}

// Only local allowlisted identifiers enter SQL. Keys and values always use bound parameters.
pub(super) fn apply(db: &Connection, change: &Change) -> Result<()> {
    let (table, _, fields) = schema(&change.kind)?;
    if change.op == Operation::Delete {
        return Ok(());
    }
    let mut names = Vec::new();
    let mut values = Vec::new();
    use rusqlite::types::Value as Sql;
    for (field, value) in &change.data {
        if !fields.contains(&field.as_str()) {
            return Err("unknown field".into());
        }
        names.push(field.as_str());
        values.push(match value {
            Value::Null => Sql::Null,
            Value::String(s) => Sql::Text(s.clone()),
            Value::Number(n) => Sql::Integer(n.as_i64().ok_or("bad integer")?),
            _ => return Err("invalid value".into()),
        });
    }
    let sql = if change.op == Operation::Put {
        if names.len() != fields.len() {
            return Err("incomplete row".into());
        }
        if matches!(table, "items" | "reader_notes") {
            names.push("id");
            values.push(Sql::Text(change.key.clone()));
        }
        let params = vec!["?"; names.len()].join(",");
        format!("INSERT INTO {table}({}) VALUES ({params})", names.join(","))
    } else {
        if names.is_empty() || !matches!(table, "items" | "reader_notes") {
            return Err("invalid patch".into());
        }
        values.push(Sql::Text(change.key.clone()));
        let set = names
            .iter()
            .map(|f| format!("{f}=?"))
            .collect::<Vec<_>>()
            .join(",");
        format!("UPDATE {table} SET {set} WHERE id=?")
    };
    if db.execute(&sql, rusqlite::params_from_iter(values))? != 1 {
        return Err("missing base".into());
    }
    Ok(())
}

// Reconstruct the cloud side from the common snapshot, never by applying
// remote changes over uncommitted local edits. Only Merge may consume it.
pub fn stage_incoming(
    plan: &mut SyncPlan,
    live: &Connection,
    path: &Path,
    bytes: &[u8],
    local: i64,
    remote: i64,
    hash: &str,
) -> Result<()> {
    if plan.base == Some(local) {
        return stage(live, path, bytes, local, remote, hash);
    }
    let base = plan.base.ok_or("missing ancestor")?;
    let connection = Connection::open_with_flags(
        plan.ancestor.as_ref().ok_or("missing cache")?,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    if crate::collection_clock(&connection)? != base || local <= base || remote <= base {
        return Err("invalid base".into());
    }
    stage(&connection, path, bytes, base, remote, hash)?;
    plan.staged_hash = Some(hash.into());
    Ok(())
}

// Failure at any point discards the temporary DB. No statements are run on
// the live library, and the usual backup/editing/version guards still apply.
pub fn stage(
    db: &Connection,
    path: &Path,
    bytes: &[u8],
    local: i64,
    remote: i64,
    hash: &str,
) -> Result<()> {
    if bytes.len() > MAX_BYTES {
        return Err("oversized delta".into());
    }
    let work = tempfile::tempdir_in(path.parent().ok_or("missing parent")?)?;
    let tmp = work.path().join("staged.db");
    crate::local_backup::snapshot(db, &tmp)?;
    replay(&tmp, bytes, local, remote, hash)?;
    if crate::local_backup::snapshot_time(&tmp)? != remote {
        return Err("invalid clock".into());
    }
    std::fs::rename(tmp, path)?;
    Ok(())
}

pub(super) fn replay(path: &Path, bytes: &[u8], local: i64, remote: i64, hash: &str) -> Result<()> {
    if bytes.len() > MAX_BYTES {
        return Err("oversized delta".into());
    }
    let packet: Packet = serde_json::from_slice(bytes)?;
    if packet.version != 1
        || packet.database_sha256 != hash
        || packet.base_ms != local
        || packet.target_ms != remote
        || remote <= local
        || packet.after < 0
        || packet.through <= packet.after
        || packet.through - packet.after > MAX_ROWS as i64
        || packet.changes.is_empty()
        || packet.changes.len() as i64 > packet.through - packet.after
        || uuid::Uuid::parse_str(&packet.device).is_err()
    {
        return Err("invalid delta".into());
    }
    {
        let mut copy = Connection::open(path)?;
        let tx = copy.transaction()?;
        if crate::collection_clock(&tx)? != local {
            return Err("local changes".into());
        }
        // Free unique URLs before inserting replacements.
        for change in &packet.changes {
            if change.op != Operation::Patch {
                let (table, selector, _) = schema(&change.kind)?;
                tx.execute(
                    &format!("DELETE FROM {table} WHERE {selector}"),
                    [&change.key],
                )?;
            }
        }
        for change in &packet.changes {
            apply(&tx, change)?;
        }
        tx.execute("UPDATE sync_clock SET updated_ms=?1 WHERE id=1", [remote])?;
        if fingerprint(&tx)? != packet.state_sha256 {
            return Err("state mismatch".into());
        }
        crate::image_store::refs(&tx, None)?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn open(dir: &Path) -> Connection {
        let db = Connection::open(dir.join("pagehub.sqlite3")).unwrap();
        crate::initialize_database(&db).unwrap();
        crate::sync_journal::attach(&db, dir).unwrap();
        db
    }

    #[test]
    fn replay_is_bounded_and_never_exports_intermediate_values() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path());
        db.execute_batch(
            "INSERT INTO items(title,body) VALUES('before','unchanged text');
            INSERT INTO reader_notes(item_id,body) SELECT id,'removed body' FROM items;
            INSERT INTO custom_tags VALUES('old');
            INSERT INTO settings VALUES('ai_system_prompt','private');",
        )
        .unwrap();
        let file = dir.path().join("prior.db");
        crate::local_backup::snapshot(&db, &file).unwrap();
        let prior = Connection::open(file).unwrap();
        let base = crate::collection_clock(&db).unwrap();
        Cut::capture(&db, "primary", None)
            .unwrap()
            .acknowledge(&db, base)
            .unwrap();
        db.execute_batch("UPDATE items SET title='unsaved draft';
            UPDATE items SET title='final',liked=1;
            DELETE FROM reader_notes;
            INSERT INTO reader_notes(item_id,body) SELECT id,'new annotation' FROM items;
            DELETE FROM custom_tags;
            INSERT INTO custom_tags VALUES('temporary tag'); DELETE FROM custom_tags;
            INSERT INTO custom_tags VALUES('Tag');
            INSERT INTO image_refs SELECT id,'src','image/png',lower(hex(zeroblob(32))),8 FROM items;
            INSERT INTO items(title) VALUES('added');").unwrap();
        let target = crate::collection_clock(&db).unwrap();
        let plan = SyncPlan {
            base: Some(base),
            cut: Some(Cut::capture(&db, "primary", Some(base)).unwrap()),
            ..Default::default()
        };
        let snapshot = dir.path().join("target.db");
        crate::local_backup::snapshot(&db, &snapshot).unwrap();
        let digest = hash(&std::fs::read(&snapshot).unwrap());
        db.execute_batch("UPDATE items SET title='later edit'")
            .unwrap();
        assert!(outgoing(&db, &plan, &snapshot, Some(base + 1), &digest).is_none());
        let (_, bytes) = outgoing(&db, &plan, &snapshot, Some(base), &digest).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        for secret in [
            "unchanged text",
            "removed body",
            "unsaved draft",
            "temporary tag",
            "later edit",
            "private",
        ] {
            assert!(!text.contains(secret));
        }
        let path = dir.path().join("remote.db");
        let corrupted = text.replace("final", "wrong");
        assert!(stage(&prior, &path, corrupted.as_bytes(), base, target, &digest).is_err());
        assert!(stage(&prior, &path, &bytes, base + 1, target, &digest).is_err());
        assert!(stage(&prior, &path, &bytes, base, target, &"0".repeat(64)).is_err());
        assert!(stage(&prior, &path, &bytes, base, target + 1, &digest).is_err());
        assert!(!path.exists());
        stage(&prior, &path, &bytes, base, target, &digest).unwrap();
        let restored = Connection::open(path).unwrap();
        assert_eq!(
            fingerprint(&restored).unwrap(),
            fingerprint(&Connection::open(snapshot).unwrap()).unwrap()
        );
        assert_eq!(crate::collection_clock(&prior).unwrap(), base);
        assert_eq!(crate::collection_clock(&restored).unwrap(), target);
        assert_eq!(crate::search_items(&restored, "final").unwrap().len(), 1);
        let first = plan.cut.unwrap();
        first.acknowledge(&db, target).unwrap();
        let next = Cut::capture(&db, "primary", Some(target)).unwrap();
        assert_eq!(next.previous, Some((first.sequence, target)));
        assert!(next.sequence > first.sequence);
        assert_eq!(
            Cut::capture(&db, "other", Some(target)).unwrap().previous,
            None
        );
        assert_eq!(Cut::capture(&db, "primary", None).unwrap().previous, None);
    }

    #[test]
    fn no_delta_for_conflicts_push_replicas_or_missing_common_version() {
        let mut plan = SyncPlan {
            base: Some(10),
            ..Default::default()
        };
        assert!(eligible(&plan, "bidirectional", 10, 20));
        assert!(eligible(&plan, "pull", 10, 20));
        assert!(!eligible(&plan, "push", 10, 20));
        assert!(!eligible(&plan, "bidirectional", 11, 20));
        assert!(!eligible(&SyncPlan::replica(10), "bidirectional", 10, 20));
        plan.resolution = Some(crate::sync_decision::Resolution {
            id: "a".into(),
            keep_local: false,
            versions: crate::sync_decision::Conflict {
                local: 10,
                remote: 20,
                base: Some(5),
                proof: None,
            },
        });
        assert!(!eligible(&plan, "pull", 10, 20));
        assert!(name("../pagehub.db").is_none());
    }

    #[test]
    fn upgrades_phase_two_journal_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path());
        db.execute_batch(
            "INSERT INTO items(title) VALUES('preserve');
            ALTER TABLE journal.sync_cursors DROP COLUMN snapshot_ms;
            PRAGMA journal.user_version=1;",
        )
        .unwrap();
        let old = Cut::capture(&db, "test", None);
        assert!(old.is_err());
        drop(db);
        let db = open(dir.path());
        assert_eq!(Cut::capture(&db, "test", None).unwrap().sequence, 1);
    }
}
