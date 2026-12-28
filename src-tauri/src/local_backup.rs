use crate::{image_store, sync_decision::snapshot_clock};
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Write},
    path::Path,
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

const DB: &str = "pagehub.db";
const CLOCK: &str = "pagehub.sync.json";

pub(crate) const AI_KEYS: [&str; 4] = [
    "deepseek_model",
    "ai_api_url",
    "ai_key_url",
    "ai_system_prompt",
];

fn has_table(db: &Connection, table: &str) -> Result<bool, String> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 COLLATE NOCASE)",
        [table],
        |r| r.get(0),
    )
    .map_err(|_| "备份数据库结构无效".into())
}

fn check_schema(db: &Connection, images: &str) -> Result<(), String> {
    for table in ["items", "settings", "reader_notes", "custom_tags", images] {
        if !has_table(db, table)? {
            return Err(format!("备份缺少数据表：{table}"));
        }
    }
    // Check before migrations, which can otherwise create missing tables/columns.
    for query in [
        "SELECT id,url,title,created_at FROM items",
        "SELECT key,value FROM settings",
        "SELECT id,item_id,body,created_at FROM reader_notes",
        "SELECT name FROM custom_tags",
        if images == "item_images" {
            "SELECT item_id,source,mime,data FROM item_images"
        } else {
            "SELECT item_id,source,mime,hash,size FROM image_refs"
        },
    ] {
        db.prepare(query).map_err(|_| "备份数据库字段不完整")?;
    }
    Ok(())
}

fn snapshot_timestamp(db: &Connection) -> Result<i64, String> {
    let images = if image_store::legacy(db)? {
        "item_images"
    } else {
        "image_refs"
    };
    check_schema(db, images)?;
    if !has_table(db, "sync_clock")? {
        return Err("备份缺少同步时间表 sync_clock".into());
    }
    db.query_row(
        "SELECT updated_ms FROM sync_clock WHERE id=1 AND updated_ms>=0",
        [],
        |r| r.get(0),
    )
    .map_err(|_| "同步数据库缺少有效的更新时间".into())
}

pub fn snapshot_time(path: &Path) -> Result<i64, String> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "同步数据库无法打开")?;
    let ok: String = db
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(|_| "同步数据库校验失败")?;
    if ok != "ok" {
        return Err("同步数据库已损坏".into());
    }
    snapshot_timestamp(&db)
}

pub type StagedBackup = (Connection, Option<HashMap<String, String>>);

pub fn restore_database(path: &Path, dir: &Path, temp: &Path) -> Result<StagedBackup, String> {
    let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("无法打开备份：{e}"))?;
    let integrity: String = source
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|_| "备份文件无法校验")?;
    if integrity != "ok" {
        return Err("备份数据库损坏".into());
    }

    // Only legacy local backups embed WebView settings. Never reinterpret a
    // damaged or unsupported local backup as a standalone cloud snapshot.
    let (storage, packed) = if has_table(&source, "backup_metadata")? {
        let version: String = source
            .query_row(
                "SELECT value FROM backup_metadata WHERE key='format_version'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| "备份版本信息无效")?;
        let images = match version.as_str() {
            "1" => "item_images",
            "2" | "3" => "image_refs",
            _ => return Err("不支持此备份版本".into()),
        };
        check_schema(&source, images)?;
        let storage_json: String = source
            .query_row(
                "SELECT value FROM backup_metadata WHERE key='local_storage'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| "备份缺少界面设置")?;
        let storage = serde_json::from_str(&storage_json).map_err(|_| "备份中的界面设置无效")?;
        (Some(storage), version == "2")
    } else {
        if has_table(&source, "backup_assets")? {
            return Err("完整备份缺少版本信息".into());
        }
        snapshot_timestamp(&source)?;
        (None, false)
    };
    source
        .execute("VACUUM INTO ?1", [temp.to_string_lossy().as_ref()])
        .map_err(|e| format!("无法准备备份：{e}"))?;
    let staged = Connection::open(temp).map_err(|e| e.to_string())?;
    if storage.is_some() {
        staged
            .execute_batch("DROP TABLE backup_metadata")
            .map_err(|e| e.to_string())?;
    }
    crate::initialize_database(&staged).map_err(|e| format!("备份数据库结构无效：{e}"))?;
    image_store::migrate(&staged, dir)?;
    if packed {
        image_store::unpack(&staged, dir)?;
    }
    image_store::refs(&staged, None)?;
    Ok((staged, storage))
}

pub fn snapshot(source: &Connection, path: &Path) -> Result<(), String> {
    source
        .execute("VACUUM INTO ?1", [path.to_string_lossy().as_ref()])
        .map_err(|e| format!("备份数据库失败：{e}"))?;
    let copy = Connection::open(path).map_err(|e| e.to_string())?;
    remove_ai(&copy)
}

pub fn remove_ai(copy: &Connection) -> Result<(), String> {
    copy.execute_batch("PRAGMA secure_delete = ON")
        .map_err(|e| e.to_string())?;
    copy.execute("DELETE FROM settings WHERE key IN (?1,?2,?3,?4)", AI_KEYS)
        .map_err(|e| format!("清除备份中的 AI 配置失败：{e}"))?;
    Ok(())
}

// Replace even old snapshots' AI settings so credentials stay bound to this device.
pub fn preserve_ai(staged: &Connection, current: &Connection) -> Result<(), String> {
    use rusqlite::OptionalExtension;
    remove_ai(staged)?;
    for key in AI_KEYS {
        let value: Option<String> = current
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some(value) = value {
            staged
                .execute(
                    "INSERT INTO settings(key,value) VALUES (?1,?2)",
                    [key, &value],
                )
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub fn export(db: &Path, dir: &Path, target: &Path) -> Result<(), String> {
    let time = snapshot_time(db)?;
    let images = image_store::snapshot_refs(db)?;
    let mut file = tempfile::NamedTempFile::new_in(target.parent().ok_or("备份路径无效")?)
        .map_err(|e| e.to_string())?;
    let mut zip = ZipWriter::new(file.as_file_mut());
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    {
        let source = File::open(db).map_err(|e| e.to_string())?;
        let size = source.metadata().map_err(|e| e.to_string())?.len();
        zip.start_file(DB, options.large_file(size >= u32::MAX as u64))
            .map_err(|e| e.to_string())?;
        let digest = copy_database(source, &mut zip, size)?;
        zip.start_file(CLOCK, options).map_err(|e| e.to_string())?;
        zip.write_all(snapshot_clock(time, size, digest).to_string().as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let stored = options.compression_method(CompressionMethod::Stored);
    zip.add_directory("assets/", stored)
        .map_err(|e| e.to_string())?;
    for image in images {
        let bytes = tauri::async_runtime::block_on(image.bytes(dir))?;
        zip.start_file(format!("assets/{}", image.hash), stored)
            .map_err(|e| e.to_string())?;
        zip.write_all(&bytes).map_err(|e| e.to_string())?;
    }
    zip.finish()
        .map_err(|e| e.to_string())?
        .sync_all()
        .map_err(|e| e.to_string())?;
    file.persist_noclobber(target)
        .map_err(|e| format!("无法保存备份：{e}"))?;
    Ok(())
}

fn read_entry(zip: &mut ZipArchive<File>, name: &str, limit: u64) -> Result<Vec<u8>, String> {
    let entry = zip
        .by_name(name)
        .map_err(|e| format!("无法打开备份中的 {name}：{e}"))?;
    if entry.size() > limit {
        return Err(format!("{name} 大小异常"));
    }
    let mut bytes = Vec::new();
    entry
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取 {name} 失败：{e}"))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{name} 大小异常"));
    }
    Ok(bytes)
}

pub fn restore(path: &Path, dir: &Path, temp: &Path) -> Result<Connection, String> {
    let mut zip = ZipArchive::new(File::open(path).map_err(|e| e.to_string())?)
        .map_err(|e| format!("ZIP 备份无效：{e}"))?;
    let clock: serde_json::Value =
        serde_json::from_slice(&read_entry(&mut zip, CLOCK, 4096)?).map_err(|_| "同步记录无效")?;
    {
        let entry = zip.by_name(DB).map_err(|_| "备份缺少数据库")?;
        let size = entry.size();
        if clock["database_size"].as_u64() != Some(size) {
            return Err("备份数据库大小与同步记录不匹配".into());
        }
        let file = File::create_new(temp).map_err(|e| e.to_string())?;
        let digest = copy_database(entry, file, size)?;
        if snapshot_clock(snapshot_time(temp)?, size, digest) != clock {
            return Err("备份数据库与同步记录不匹配".into());
        }
    }
    for image in image_store::snapshot_refs(temp)? {
        let name = format!("assets/{}", image.hash);
        image.store(dir, &read_entry(&mut zip, &name, image.size as u64)?)?;
    }
    let staged = Connection::open(temp).map_err(|e| e.to_string())?;
    crate::initialize_database(&staged)?;
    Ok(staged)
}

fn copy_database(
    mut source: impl Read,
    mut target: impl Write,
    size: u64,
) -> Result<ring::digest::Digest, String> {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0; 65536];
    let mut remaining = size;
    loop {
        let n = source.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        remaining = remaining.checked_sub(n as u64).ok_or("数据库大小异常")?;
        hash.update(&buffer[..n]);
        target.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
    }
    if remaining != 0 {
        return Err("备份数据库不完整".into());
    }
    Ok(hash.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn standalone_cloud_db_restores_without_a_sidecar_and_keeps_a_rollback_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pagehub_20260102_030405.db");
        let source = Connection::open_in_memory().unwrap();
        crate::initialize_database(&source).unwrap();
        source
            .execute_batch(
                "INSERT INTO items(id,title,body) VALUES('00000000-0000-4000-8000-000000000001','saved','text');
            INSERT INTO reader_notes(item_id,body) VALUES('00000000-0000-4000-8000-000000000001','note');
            INSERT INTO custom_tags VALUES('tag')",
            )
            .unwrap();
        let image = image_store::save(
            dir.path(),
            "one".into(),
            "image/png".into(),
            b"\x89PNG\r\n\x1a\n",
        )
        .unwrap();
        image_store::insert(&source, crate::identity::ID1, &image).unwrap();
        source
            .execute("UPDATE sync_clock SET updated_ms=100", [])
            .unwrap();
        snapshot(&source, &path).unwrap();
        let original = fs::read(&path).unwrap();

        let dest = tempfile::tempdir().unwrap();
        let (staged, settings) =
            restore_database(&path, dest.path(), &dest.path().join("stage.db")).unwrap();
        assert!(settings.is_none());
        let mut current = Connection::open_in_memory().unwrap();
        crate::initialize_database(&current).unwrap();
        current
            .execute_batch(
                "INSERT INTO items(title) VALUES('before');
            INSERT INTO settings VALUES('ai_system_prompt','private'),('mcp_enabled','1');
            UPDATE sync_clock SET updated_ms=4000000000000",
            )
            .unwrap();
        let version = crate::database_version(&current).unwrap();
        let safety = dest.path().join("before.sqlite3");
        let storage = HashMap::from([("theme".to_owned(), "dark".to_owned())]);
        crate::apply_local_restore(&mut current, version, &staged, &safety, &storage).unwrap();
        let count =
            |db: &Connection, sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(
            count(
                &current,
                "SELECT count(*) FROM items WHERE title='saved' AND body='text'"
            ),
            1
        );
        assert_eq!(
            count(
                &current,
                "SELECT count(*) FROM reader_notes WHERE body='note'"
            ),
            1
        );
        assert_eq!(
            count(
                &current,
                "SELECT count(*) FROM custom_tags WHERE name='tag'"
            ),
            1
        );
        assert_eq!(
            count(
                &current,
                "SELECT count(*) FROM settings WHERE value IN ('private','1')"
            ),
            2
        );
        assert!(count(&current, "SELECT updated_ms FROM sync_clock") > 4000000000000);
        assert_eq!(
            image_store::refs(&current, None).unwrap()[0].hash,
            image.hash
        );
        assert_eq!(fs::read(&path).unwrap(), original);

        let (before, settings) =
            restore_database(&safety, dest.path(), &dest.path().join("rollback.db")).unwrap();
        assert_eq!(settings, Some(storage));
        assert_eq!(
            count(&before, "SELECT count(*) FROM items WHERE title='before'"),
            1
        );
        assert_eq!(
            count(
                &before,
                "SELECT count(*) FROM settings WHERE value='private'"
            ),
            0
        );
        assert!(!has_table(&before, "backup_metadata").unwrap());
    }

    #[test]
    fn refuses_incomplete_snapshots_and_never_bypasses_metadata_validation() {
        let dir = tempfile::tempdir().unwrap();
        for sql in [
            "DROP TABLE sync_clock",
            "UPDATE sync_clock SET updated_ms=-1",
            "DROP TABLE reader_notes",
            "ALTER TABLE items RENAME COLUMN title TO invalid",
            "INSERT INTO image_refs VALUES(1,'a','image/png','../invalid',8)",
            "CREATE TABLE backup_metadata(key TEXT PRIMARY KEY,value BLOB)",
            "CREATE TABLE backup_assets(hash TEXT,data BLOB)",
            "CREATE TABLE backup_metadata(key TEXT,value BLOB); INSERT INTO backup_metadata VALUES('format_version','4'),('local_storage','{}')",
            "CREATE TABLE backup_metadata(key TEXT,value BLOB); INSERT INTO backup_metadata VALUES('format_version','3'),('local_storage','bad')",
        ] {
            let source = Connection::open_in_memory().unwrap();
            crate::initialize_database(&source).unwrap();
            source.execute_batch(sql).unwrap();
            let temp = tempfile::tempdir_in(dir.path()).unwrap();
            let file = temp.path().join(DB);
            snapshot(&source, &file).unwrap();
            assert!(restore_database(&file, dir.path(), &temp.path().join("stage.db")).is_err(), "{sql}");
        }
        let invalid = dir.path().join(DB);
        fs::write(&invalid, b"not sqlite").unwrap();
        assert!(restore_database(&invalid, dir.path(), &dir.path().join("stage.db")).is_err());
    }

    #[test]
    fn manual_restore_stops_if_backup_fails_or_the_library_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DB);
        let mut current = Connection::open(&path).unwrap();
        let staged = Connection::open_in_memory().unwrap();
        crate::initialize_database(&current).unwrap();
        crate::initialize_database(&staged).unwrap();
        let version = crate::database_version(&current).unwrap();
        let safety = dir.path().join("before.sqlite3");
        let storage = HashMap::new();
        fs::write(&safety, b"existing backup").unwrap();
        assert!(
            crate::apply_local_restore(&mut current, version, &staged, &safety, &storage).is_err()
        );
        assert_eq!(fs::read(&safety).unwrap(), b"existing backup");
        Connection::open(&path)
            .unwrap()
            .execute("INSERT INTO items(title) VALUES('concurrent edit')", [])
            .unwrap();
        let other = dir.path().join("another.sqlite3");
        assert!(
            crate::apply_local_restore(&mut current, version, &staged, &other, &storage)
                .unwrap_err()
                .contains("已变化")
        );
        assert_eq!(
            current
                .query_row("SELECT title FROM items", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "concurrent edit"
        );
    }

    #[test]
    fn cloud_layout_round_trips_offline() {
        let source = tempfile::tempdir().unwrap();
        let dir = source.path();
        let db = dir.join(DB);
        let conn = Connection::open_in_memory().unwrap();
        crate::initialize_database(&conn).unwrap();
        let png = b"\x89PNG\r\n\x1a\n";
        let image = image_store::save(dir, "pic".into(), "image/png".into(), png).unwrap();
        image_store::insert(&conn, crate::identity::ID1, &image).unwrap();
        image_store::insert(&conn, crate::identity::ID2, &image).unwrap();
        for key in AI_KEYS {
            conn.execute(
                "INSERT OR REPLACE INTO settings VALUES (?1,'private-ai-value')",
                [key],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT OR REPLACE INTO settings VALUES ('mcp_enabled','1')",
            [],
        )
        .unwrap();
        snapshot(&conn, &db).unwrap();
        assert!(!fs::read(&db)
            .unwrap()
            .windows(16)
            .any(|w| w == b"private-ai-value"));
        fs::write(dir.join(".env.local"), "secret").unwrap();
        let path = dir.join("backup.zip");
        export(&db, dir, &path).unwrap();
        let mut zip = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        assert_eq!(zip.len(), 4);
        assert!(zip.by_name("assets/").unwrap().is_dir());
        assert_eq!(
            read_entry(&mut zip, DB, 1024 * 1024).unwrap(),
            fs::read(&db).unwrap()
        );
        assert_eq!(
            read_entry(&mut zip, &format!("assets/{}", image.hash), 100).unwrap(),
            png
        );
        let dest = tempfile::tempdir().unwrap();
        let restored = restore(&path, dest.path(), &dest.path().join(DB)).unwrap();
        for key in AI_KEYS {
            assert_eq!(
                restored
                    .query_row("SELECT COUNT(*) FROM settings WHERE key=?1", [key], |r| r
                        .get::<_, i64>(
                        0
                    ))
                    .unwrap(),
                0
            );
        }
        assert_eq!(
            restored
                .query_row(
                    "SELECT value FROM settings WHERE key='mcp_enabled'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "1"
        );
        preserve_ai(&restored, &conn).unwrap();
        assert_eq!(
            restored
                .query_row(
                    "SELECT COUNT(*) FROM settings WHERE value='private-ai-value'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            4
        );
        assert_eq!(
            tauri::async_runtime::block_on(image.bytes(dest.path())).unwrap(),
            png
        );
    }

    #[test]
    fn rejects_mismatched_clock() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join(DB);
        crate::initialize_database(&Connection::open(&db).unwrap()).unwrap();
        let path = dir.path().join("bad.zip");
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        let bytes = fs::read(&db).unwrap();
        zip.start_file(DB, SimpleFileOptions::default()).unwrap();
        zip.write_all(&bytes).unwrap();
        zip.start_file(CLOCK, SimpleFileOptions::default()).unwrap();
        zip.write_all(
            serde_json::json!({"database_size":bytes.len()})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        zip.finish().unwrap();
        assert!(restore(&path, dir.path(), &dir.path().join("temp.db"))
            .unwrap_err()
            .contains("不匹配"));
    }
}
