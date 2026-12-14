use crate::{baidu_auth::snapshot_time, image_store, sync_decision::snapshot_clock};
use rusqlite::Connection;
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

const DB: &str = "pagehub.db";
const CLOCK: &str = "pagehub.sync.json";

const AI_KEYS: [&str; 4] = [
    "deepseek_model",
    "ai_api_url",
    "ai_key_url",
    "ai_system_prompt",
];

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
    fn cloud_layout_round_trips_offline() {
        let source = tempfile::tempdir().unwrap();
        let dir = source.path();
        let db = dir.join(DB);
        let conn = Connection::open_in_memory().unwrap();
        crate::initialize_database(&conn).unwrap();
        let png = b"\x89PNG\r\n\x1a\n";
        let image = image_store::save(dir, "pic".into(), "image/png".into(), png).unwrap();
        image_store::insert(&conn, 1, &image).unwrap();
        image_store::insert(&conn, 2, &image).unwrap();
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
