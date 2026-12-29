//! Local journal for incremental sync. Each PageHub writer attaches the
//! same local file. TEMP triggers participate in the original transaction,
//! but neither the triggers nor the log are copied by VACUUM main INTO.
use rusqlite::{Connection, Result};
use std::path::Path;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS journal.sync_device (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    device_id TEXT NOT NULL UNIQUE,
    observed_ms INTEGER NOT NULL,
    base_sequence INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS journal.sync_changes (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id TEXT NOT NULL,
    change_id TEXT NOT NULL UNIQUE,
    entity_type TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    operation TEXT NOT NULL CHECK(operation IN ('create','update','delete')),
    base_revision TEXT,
    payload TEXT NOT NULL CHECK(json_valid(payload)),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX IF NOT EXISTS journal.entity_history
    ON sync_changes(entity_type,entity_id,sequence DESC);
CREATE TABLE IF NOT EXISTS journal.sync_tombstones (
    entity_type TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    revision TEXT NOT NULL REFERENCES sync_changes(change_id),
    PRIMARY KEY(entity_type,entity_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS journal.sync_cursors (
    location_id TEXT NOT NULL, source_device TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK(sequence >= 0),
    snapshot_ms INTEGER,
    PRIMARY KEY(location_id,source_device)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS journal.track_delete AFTER INSERT ON sync_changes
WHEN NEW.operation='delete' BEGIN
    INSERT INTO sync_tombstones VALUES(NEW.entity_type,NEW.entity_id,NEW.change_id)
    ON CONFLICT(entity_type,entity_id) DO UPDATE SET revision=excluded.revision;
END;
CREATE TRIGGER IF NOT EXISTS journal.track_live AFTER INSERT ON sync_changes
WHEN NEW.operation<>'delete' BEGIN
    DELETE FROM sync_tombstones WHERE entity_type=NEW.entity_type AND entity_id=NEW.entity_id;
END;
PRAGMA journal.user_version=2;";

pub fn attach(db: &Connection, dir: &Path) -> Result<()> {
    db.execute(
        "ATTACH DATABASE ?1 AS journal",
        [dir.join("sync-local.db").to_string_lossy().as_ref()],
    )?;
    let version =
        |db: &Connection| db.query_row("PRAGMA journal.user_version", [], |r| r.get::<_, i64>(0));
    if version(db)? < 2 {
        let tx =
            rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
        match version(&tx)? {
            0 => tx.execute_batch(SCHEMA)?,
            1 => tx.execute_batch(
                "ALTER TABLE journal.sync_cursors ADD COLUMN snapshot_ms INTEGER;
                                   PRAGMA journal.user_version=2;",
            )?,
            _ => (),
        }
        tx.execute(
            "INSERT OR IGNORE INTO journal.sync_device(singleton,device_id,observed_ms)
             SELECT 1,?1,updated_ms FROM main.sync_clock WHERE id=1",
            [uuid::Uuid::new_v4().to_string()],
        )?;
        tx.commit()?;
    }
    // Raw browser captures must stay local, outside snapshots and sync payloads.
    db.execute_batch("CREATE TABLE IF NOT EXISTS journal.capture_queue (
        item_id TEXT PRIMARY KEY NOT NULL, page TEXT NOT NULL
    );")?;
    // Trigger DML uses unqualified names in SQLite. Never allow a restored
    // snapshot to redirect these writes to the main database.
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_master WHERE lower(name)
        IN ('sync_changes','sync_device','sync_tombstones'))",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(rusqlite::Error::InvalidQuery);
    }
    // Whole-database restores bypass row triggers. A changed clock outside
    // a tracked transaction starts a fresh baseline, retaining local history
    // and the monotonically increasing sequence for this device.
    let replaced = |db: &Connection| {
        db.query_row(
        "SELECT observed_ms <> updated_ms FROM journal.sync_device,main.sync_clock WHERE singleton=1 AND id=1",
        [], |r| r.get::<_, bool>(0))
    };
    if replaced(db)? {
        let tx =
            rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
        if replaced(&tx)? {
            tx.execute_batch("DELETE FROM journal.sync_tombstones;
                DELETE FROM journal.sync_cursors;
                UPDATE journal.sync_device SET observed_ms=(SELECT updated_ms FROM main.sync_clock WHERE id=1),
                    base_sequence=max(base_sequence,coalesce((SELECT max(sequence) FROM journal.sync_changes),0));")?;
        }
        tx.commit()?;
    }
    static TRIGGERS: std::sync::LazyLock<String> = std::sync::LazyLock::new(triggers);
    db.execute_batch(&TRIGGERS)
}

// Replicas always receive independent full snapshots. Once the primary has
// acknowledged a prefix, lagging replica cursors can safely fall back to full
// publication. Keep a month of history and never cross the first fresh row.
pub fn prune(db: &Connection, location: &str, time: i64) -> Result<usize> {
    let tx = db.unchecked_transaction()?;
    let through: Option<i64> = tx.query_row(
        "WITH acknowledged AS (
            SELECT c.sequence AS seq FROM journal.sync_device d
            JOIN journal.sync_cursors c ON c.source_device=d.device_id
            WHERE c.location_id=?1 AND c.snapshot_ms=?2
        ), prefix AS (
            SELECT sequence,created_at FROM journal.sync_changes
            WHERE sequence<=(SELECT seq FROM acknowledged) ORDER BY sequence LIMIT 1024
        )
        SELECT max(sequence) FROM prefix WHERE sequence < coalesce((
          SELECT min(sequence) FROM prefix WHERE julianday(created_at) IS NULL
              OR julianday(created_at)>=julianday('now','-30 days')),9223372036854775807)",
        rusqlite::params![location, time],
        |r| r.get(0),
    )?;
    let Some(through) = through else { return Ok(0) };
    tx.execute(
        "DELETE FROM journal.sync_tombstones WHERE revision IN
        (SELECT change_id FROM journal.sync_changes WHERE sequence<=?1 AND operation='delete')",
        [through],
    )?;
    let count = tx.execute(
        "DELETE FROM journal.sync_changes WHERE sequence<=?1",
        [through],
    )?;
    tx.execute(
        "UPDATE journal.sync_device SET base_sequence=max(base_sequence,?1)",
        [through],
    )?;
    tx.commit()?;
    Ok(count)
}

// Shared whitelist for recording edits and reconstructing the published snapshot.
pub const TRACKED: &[(&str, &str, &str, &str)] = &[
    (
        "items",
        "article",
        "@.id",
        "url title created_at summary tags body source_note liked archived content_type",
    ),
    (
        "reader_notes",
        "note",
        "@.id",
        "item_id body created_at updated_at anchor_text start_offset end_offset element_index tags",
    ),
    ("custom_tags", "tag", "lower(@.name)", "name"),
    (
        "image_refs",
        "image",
        "json_array(@.item_id,@.source)",
        "item_id source mime hash size",
    ),
];

fn triggers() -> String {
    let mut sql = String::from(
        "CREATE TEMP TRIGGER track_clock AFTER UPDATE ON main.sync_clock
        BEGIN UPDATE sync_device SET observed_ms=NEW.updated_ms WHERE singleton=1; END;",
    );
    for &(table, kind, key, fields) in TRACKED {
        for (event, operation) in [
            ("INSERT", "create"),
            ("UPDATE", "update"),
            ("DELETE", "delete"),
        ] {
            let id = key.replace('@', if event == "DELETE" { "OLD" } else { "NEW" });
            let mut condition = String::new();
            let payload = match event {
                "DELETE" => "'{}'".to_string(),
                "INSERT" => format!(
                    "json_object({})",
                    fields
                        .split_whitespace()
                        .map(|f| format!("'{f}',NEW.{f}"))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                _ => {
                    let changed = |f: &str| format!("OLD.{f} IS NOT NEW.{f}");
                    condition = format!(
                        "WHEN {}",
                        fields
                            .split_whitespace()
                            .map(changed)
                            .collect::<Vec<_>>()
                            .join(" OR ")
                    );
                    // Preserve nulls and omit unchanged fields, particularly large article bodies.
                    let columns = fields
                        .split_whitespace()
                        .map(|f| format!("SELECT '{f}' AS k, NEW.{f} AS v WHERE {}", changed(f)))
                        .collect::<Vec<_>>()
                        .join(" UNION ALL ");
                    format!("(SELECT json_group_object(k,v) FROM ({columns}))")
                }
            };
            sql.push_str(&format!("CREATE TEMP TRIGGER track_{table}_{event}
                AFTER {event} ON main.{table} {condition} BEGIN
                    INSERT INTO sync_changes(device_id,change_id,entity_type,entity_id,operation,base_revision,payload)
                    SELECT device_id,lower(hex(randomblob(16))),'{kind}',{id},'{operation}',
                        (SELECT change_id FROM sync_changes WHERE entity_type='{kind}' AND entity_id={id}
                         AND sequence>sync_device.base_sequence ORDER BY sequence DESC LIMIT 1),{payload}
                    FROM sync_device WHERE singleton=1;
                END;"));
        }
    }
    sql
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(dir: &Path) -> Connection {
        let db = Connection::open(dir.join("pagehub.sqlite3")).unwrap();
        crate::initialize_database(&db).unwrap();
        attach(&db, dir).unwrap();
        db
    }

    fn count(db: &Connection, table: &str) -> i64 {
        db.query_row(&format!("SELECT count(*) FROM journal.{table}"), [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    fn device(db: &Connection) -> String {
        db.query_row("SELECT device_id FROM journal.sync_device", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    fn cleanup_only_removes_old_acknowledged_prefix_and_preserves_sequence() {
        use crate::sync_delta::Cut;
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path());
        db.execute_batch("INSERT INTO items(title) VALUES('old'); DELETE FROM items;")
            .unwrap();
        let base = crate::collection_clock(&db).unwrap();
        let cut = Cut::capture(&db, "main", None).unwrap();
        cut.acknowledge(&db, base).unwrap();
        assert_eq!(prune(&db, "main", base).unwrap(), 0);
        db.execute_batch(
            "UPDATE journal.sync_changes SET created_at='2000-01-01';
            INSERT INTO items(title) VALUES('pending'); DELETE FROM items;
            UPDATE journal.sync_changes SET created_at='2000-01-02'",
        )
        .unwrap();
        assert_eq!(prune(&db, "other", base).unwrap(), 0);
        assert_eq!(prune(&db, "main", base + 1).unwrap(), 0);
        assert_eq!(prune(&db, "main", base).unwrap(), 2);
        assert_eq!(count(&db, "sync_changes"), 2);
        assert_eq!(count(&db, "sync_tombstones"), 1);
        let clock = crate::collection_clock(&db).unwrap();
        Cut::capture(&db, "main", Some(base))
            .unwrap()
            .acknowledge(&db, clock)
            .unwrap();
        assert_eq!(prune(&db, "main", clock).unwrap(), 2);
        assert_eq!(count(&db, "sync_tombstones"), 0);
        assert_eq!(count(&db, "sync_changes"), 0);
        let after = Cut::capture(&db, "main", Some(clock)).unwrap();
        after.acknowledge(&db, clock).unwrap();
        assert_eq!(after.previous, Some((4, clock)));
        db.execute_batch("INSERT INTO items(title) VALUES('next')")
            .unwrap();
        assert_eq!(
            db.query_row("SELECT sequence FROM journal.sync_changes", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            5
        );
    }

    #[test]
    fn log_is_atomic_and_only_records_changed_fields() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path());
        db.execute_batch(
            "BEGIN;
            INSERT INTO items(title) VALUES('rollback');
            ROLLBACK;
            INSERT INTO settings VALUES('secret','not-for-sync')",
        )
        .unwrap();
        assert_eq!(count(&db, "sync_changes"), 0);
        let id: String = db
            .query_row(
                "INSERT INTO items(title,body) VALUES('old','long article') RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
        assert!(db
            .execute("INSERT INTO items(id,title) VALUES(1,'bad')", [])
            .is_err());
        db.execute("UPDATE items SET title=title", []).unwrap();
        assert_eq!(count(&db, "sync_changes"), 1);
        let other = open(dir.path());
        assert_eq!(device(&db), device(&other));
        other
            .execute("UPDATE items SET title='new', liked=1", [])
            .unwrap();
        let (data, chained): (String,bool) = db.query_row(
            "SELECT b.payload,b.base_revision=a.change_id FROM sync_changes a JOIN sync_changes b
             ON a.entity_id=b.entity_id WHERE a.operation='create' AND b.operation='update'",
            [], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert!(chained);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&data).unwrap(),
            serde_json::json!({"title":"new","liked":1})
        );
        assert_eq!(crate::search_items(&db, "long article").unwrap()[0].id, id);
        assert_eq!(count(&db, "sync_changes"), 2);
        db.execute_batch("BEGIN; DELETE FROM items; ROLLBACK;")
            .unwrap();
        assert_eq!(count(&db, "sync_tombstones"), 0);
        db.execute_batch("DELETE FROM items;").unwrap();
        assert_eq!(count(&db, "sync_tombstones"), 1);
        let deleted: String = db.query_row("SELECT entity_id FROM sync_tombstones JOIN sync_changes USING(entity_id,entity_type)
            WHERE operation='delete' AND revision=change_id", [], |r|r.get(0)).unwrap();
        assert_eq!(deleted, id);
    }

    #[test]
    fn snapshot_restore_starts_a_new_local_baseline_without_importing_the_other_device() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path());
        db.execute_batch("BEGIN;
            INSERT INTO items(title) VALUES('article');
            INSERT INTO reader_notes(item_id,body) SELECT id,'note' FROM items;
            INSERT INTO custom_tags VALUES('tag');
            INSERT INTO image_refs SELECT id,'image','image/png',lower(hex(zeroblob(32))),8 FROM items;
            COMMIT;").unwrap();
        let note = crate::list_notes_in_db(&db, None).unwrap().remove(0);
        assert!(uuid::Uuid::parse_str(&note.id).is_ok());
        assert_ne!(note.id, note.item_id);
        assert_eq!(count(&db, "sync_changes"), 4);
        let dest = tempfile::tempdir().unwrap();
        let mut target = open(dest.path());
        let original = device(&target);
        assert_ne!(original, device(&db));
        target
            .execute_batch(
                "INSERT INTO custom_tags VALUES('tag'); DELETE FROM custom_tags;
            INSERT INTO sync_cursors VALUES('cloud','another',100,123);",
            )
            .unwrap();
        assert_eq!(count(&target, "sync_tombstones"), 1);
        db.execute("UPDATE sync_clock SET updated_ms=123", [])
            .unwrap();
        let path = dest.path().join("cloud.db");
        crate::local_backup::snapshot(&db, &path).unwrap();
        let staged = crate::image_store::prepare_restore(&path, dest.path()).unwrap();
        let leaked: i64 = staged
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN
            ('sync_device','sync_changes','sync_tombstones','sync_cursors') OR name LIKE 'track_%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leaked, 0);
        crate::local_backup::preserve_ai(&staged, &target).unwrap();
        rusqlite::backup::Backup::new(&staged, &mut target)
            .unwrap()
            .run_to_completion(128, std::time::Duration::from_millis(1), None)
            .unwrap();
        drop(target);
        let target = open(dest.path());
        assert_eq!(device(&target), original);
        assert_eq!(count(&target, "sync_changes"), 2);
        assert_eq!(count(&target, "sync_cursors"), 0);
        assert_eq!(count(&target, "sync_tombstones"), 0);
        assert_eq!(
            crate::list_notes_in_db(&target, None).unwrap()[0].id,
            note.id
        );
        target.execute_batch("DELETE FROM image_refs; DELETE FROM reader_notes; DELETE FROM custom_tags; DELETE FROM items;").unwrap();
        assert_eq!(count(&target, "sync_tombstones"), 4);
        assert!(target
            .query_row(
                "SELECT base_revision IS NULL FROM sync_changes
            WHERE entity_type='tag' ORDER BY sequence DESC LIMIT 1",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        assert_eq!(count(&db, "sync_tombstones"), 0);
        target
            .execute("INSERT INTO custom_tags VALUES('Tag')", [])
            .unwrap();
        assert_eq!(count(&target, "sync_tombstones"), 3);
    }
}
