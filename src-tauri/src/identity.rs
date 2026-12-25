//! The UUID is the only article/note key. Legacy names are deterministic so two
//! devices upgrading the same snapshot independently agree without a lookup table.
use rusqlite::{functions::FunctionFlags, Connection};
use uuid::Uuid;

fn legacy_id(kind: &str, number: i64, parent: &str) -> String {
    let name = format!("pagehub/{kind}/{number}/{parent}");
    let digest = ring::digest::digest(&ring::digest::SHA256, name.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest.as_ref()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).to_string()
}

#[tauri::command]
pub fn upgrade_position_keys(keys: Vec<String>) -> Vec<(String, String)> {
    keys.into_iter()
        .filter_map(|key| {
            let (number, url) = key.strip_prefix("reader-position:")?.split_once(':')?;
            let id = legacy_id("article", number.parse().ok()?, url);
            let updated = format!("reader-position:{id}:{url}");
            Some((key, updated))
        })
        .collect()
}

pub fn needs_upgrade(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('items')
        WHERE name='id' AND upper(type)='INTEGER')",
        [],
        |row| row.get(0),
    )
}

// The default also covers bulk inserts and clients writing via SQLite directly.
const ID: &str = "TEXT PRIMARY KEY NOT NULL DEFAULT (
    lower(hex(randomblob(4)) || '-' || hex(randomblob(2)) || '-4' ||
    substr(hex(randomblob(2)),2) || '-' || substr('89ab',1+(random() & 3),1) ||
    substr(hex(randomblob(2)),2) || '-' || hex(randomblob(6))))
    CHECK(length(id)=36 AND id GLOB '????????-????-????-????-????????????'
        AND length(replace(id,'-',''))=32 AND replace(id,'-','') NOT GLOB '*[^0-9a-f]*')";

pub fn initialize_tables(db: &Connection) -> rusqlite::Result<()> {
    create_tables(db, "IF NOT EXISTS items", "IF NOT EXISTS reader_notes")
}

fn create_tables(db: &Connection, items: &str, notes: &str) -> rusqlite::Result<()> {
    db.execute_batch(&format!(
        "
        CREATE TABLE {items} (
            id {ID}, url TEXT UNIQUE, title TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
            summary TEXT NOT NULL DEFAULT '', tags TEXT NOT NULL DEFAULT '[]',
            body TEXT NOT NULL DEFAULT '', source_note TEXT NOT NULL DEFAULT '',
            liked INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0,
            content_type TEXT NOT NULL DEFAULT ''
        ) WITHOUT ROWID;
        CREATE TABLE {notes} (
            id {ID}, item_id TEXT NOT NULL, body TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
            updated_at TEXT NOT NULL DEFAULT '', anchor_text TEXT NOT NULL DEFAULT '',
            start_offset INTEGER, end_offset INTEGER, element_index INTEGER,
            tags TEXT NOT NULL DEFAULT '[]'
        ) WITHOUT ROWID;
    "
    ))
}

pub fn migrate(db: &Connection) -> rusqlite::Result<()> {
    if !needs_upgrade(db)? {
        return Ok(());
    }
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    if !needs_upgrade(&tx)? {
        return Ok(());
    }
    tx.create_scalar_function(
        "legacy_uuid",
        3,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_DIRECTONLY,
        |ctx| {
            Ok(legacy_id(
                &ctx.get::<String>(0)?,
                ctx.get(1)?,
                &ctx.get::<String>(2)?,
            ))
        },
    )?;
    create_tables(&tx, "new_items", "new_notes")?;
    tx.execute_batch(&format!(
        "
        INSERT INTO new_items
            SELECT legacy_uuid('article',id,coalesce(url,'')),url,title,created_at,
                summary,tags,body,source_note,liked,archived,content_type FROM items;
        INSERT INTO new_notes
            SELECT legacy_uuid('note',n.id,cast(n.item_id AS TEXT)),
                legacy_uuid('article',n.item_id,coalesce(i.url,'')),n.body,n.created_at,
                n.updated_at,n.anchor_text,n.start_offset,n.end_offset,n.element_index,n.tags
            FROM reader_notes n LEFT JOIN items i ON i.id=n.item_id;
        ALTER TABLE image_refs RENAME TO old_refs;
        {};
        INSERT INTO image_refs
            SELECT legacy_uuid('article',r.item_id,coalesce(i.url,'')),r.source,r.mime,r.hash,r.size
            FROM old_refs r LEFT JOIN items i ON i.id=r.item_id;
        DROP TABLE old_refs;
    ",
        crate::image_store::SCHEMA
    ))?;
    if crate::image_store::legacy(&tx).map_err(|_| rusqlite::Error::InvalidQuery)? {
        tx.execute_batch(
            "UPDATE item_images SET item_id=legacy_uuid('article',item_id,
            coalesce((SELECT url FROM items WHERE id=item_images.item_id),''))",
        )?;
    }
    tx.execute_batch(
        "
        DROP TABLE reader_notes;
        DROP TABLE items;
        DROP TABLE IF EXISTS search_revisions;
        ALTER TABLE new_items RENAME TO items;
        ALTER TABLE new_notes RENAME TO reader_notes;
        CREATE INDEX reader_notes_item_id_idx ON reader_notes(item_id);",
    )?;
    tx.remove_function("legacy_uuid", 3)?;
    tx.commit()
}

#[cfg(test)]
pub const ID1: &str = "00000000-0000-4000-8000-000000000001";
#[cfg(test)]
pub const ID2: &str = "00000000-0000-4000-8000-000000000002";
#[cfg(test)]
pub const ID3: &str = "00000000-0000-4000-8000-000000000003";
#[cfg(test)]
pub const ID4: &str = "00000000-0000-4000-8000-000000000004";

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY,url TEXT UNIQUE,title TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,body TEXT NOT NULL);
            INSERT INTO items VALUES (42,'https://example.org/a','test','2026-01-01','body'),(43,NULL,'handwritten','2026-01-02','note');
            CREATE TABLE reader_notes(id INTEGER PRIMARY KEY,item_id INTEGER NOT NULL,body TEXT NOT NULL,created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
            INSERT INTO reader_notes(item_id,body) VALUES(42,'saved');
            CREATE TABLE image_refs(item_id INTEGER NOT NULL, source TEXT NOT NULL, mime TEXT NOT NULL,
                hash TEXT NOT NULL,size INTEGER NOT NULL,PRIMARY KEY(item_id,source));
            INSERT INTO image_refs VALUES(42,'one','image/png',lower(hex(zeroblob(32))),8);
            CREATE TABLE search_revisions(id INTEGER PRIMARY KEY,rev BLOB NOT NULL);
            INSERT INTO search_revisions VALUES(42,randomblob(16));
            CREATE TABLE custom_tags(name TEXT PRIMARY KEY);
            CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
            CREATE TABLE sync_clock(id INTEGER PRIMARY KEY,updated_ms INTEGER NOT NULL);
            INSERT INTO sync_clock VALUES(1,123);
            CREATE TRIGGER sync_items_UPDATE AFTER UPDATE ON items BEGIN UPDATE sync_clock SET updated_ms=999; END;").unwrap();
        db
    }

    #[test]
    fn repeated_and_independent_upgrades_preserve_links_positions_and_clock() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("old.db");
        let db = legacy();
        crate::local_backup::snapshot(&db, &file).unwrap();
        crate::initialize_database(&db).unwrap();
        crate::initialize_database(&db).unwrap();
        let other = crate::image_store::prepare_restore(&file, dir.path()).unwrap();
        let positions = upgrade_position_keys(vec![
            "reader-position:42:https://example.org/a".into(),
            "reader-position:43:".into(),
        ]);
        let mut ids = vec![];
        for conn in [&db, &other] {
            let notes = crate::list_notes_in_db(conn, None).unwrap();
            let item = crate::get_reader_item_in_db(conn, &notes[0].item_id).unwrap();
            assert_eq!(item.images.len(), 1);
            assert_eq!(item.body, "body");
            assert!(Uuid::parse_str(&item.id).is_ok());
            assert!(Uuid::parse_str(&notes[0].id).is_ok());
            assert_eq!(
                positions[0].1,
                format!("reader-position:{}:{}", item.id, item.url)
            );
            let note: String = conn
                .query_row("SELECT id FROM items WHERE url IS NULL", [], |r| r.get(0))
                .unwrap();
            assert_eq!(positions[1].1, format!("reader-position:{note}:"));
            assert_eq!(crate::collection_clock(conn).unwrap(), 123);
            assert!(conn.prepare("SELECT rowid FROM items").is_err());
            assert!(conn.prepare("SELECT rowid FROM reader_notes").is_err());
            assert_eq!(crate::search_items(conn, "body").unwrap()[0].id, item.id);
            ids.push((item.id, notes[0].id.clone(), note));
        }
        assert_eq!(ids[0], ids[1]);
    }

    #[test]
    fn failure_rolls_back_the_key_conversion() {
        let db = legacy();
        db.execute_batch("CREATE TABLE new_notes(blocked INTEGER)")
            .unwrap();
        assert!(crate::initialize_database(&db).is_err());
        assert!(needs_upgrade(&db).unwrap());
        assert_eq!(
            db.query_row("SELECT item_id FROM image_refs", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            42
        );
        db.execute_batch("DROP TABLE new_notes").unwrap();
        crate::initialize_database(&db).unwrap();
        assert!(!needs_upgrade(&db).unwrap());
    }
}
