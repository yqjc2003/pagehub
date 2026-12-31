#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod analysis;
mod ai_diagnostics;
mod ai_context;
mod assets;
mod badges;
mod identity;
mod sync_journal;
mod sync_cleanup;
mod retention;
mod sync_delta;
mod sync_batch;
mod sync_merge;
mod sync_restore;
mod sync_pair;
mod sync_writer;
mod image_archive;
mod image_store;
mod local_backup;
mod baidu_auth;
mod onedrive;
mod webdav;
mod cloud;
mod browser_capture;
mod capture_queue;
mod bulk_sources;
mod content_kind;
mod export;
mod local_mcp;
mod markdown;
mod html_body;
mod knowledge;
mod native_capture;
mod search;
mod stdio_mcp;
mod sync_decision;
mod window_layout;
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::OptionalExtension;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::{Emitter, Manager};
use url::Url;

const USER_AGENT: &str = concat!("PageHub/", env!("CARGO_PKG_VERSION"));
static DATABASE_INIT: Mutex<()> = Mutex::new(());
static SECRET_FILE: Mutex<()> = Mutex::new(());
#[cfg(target_os = "windows")]
static DATA_MIGRATION: Mutex<()> = Mutex::new(());

#[derive(Serialize)]
struct Item {
    #[serde(skip_serializing_if = "Option::is_none")]
    inspiration: Option<Inspiration>,
    id: String,
    url: String,
    title: String,
    summary: String,
    tags: Vec<String>,
    created_at: String,
    liked: bool,
    archived: bool,
    note_count: i64,
    content_type: content_kind::ContentKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snippet_offset: Option<usize>,
}

fn data_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let dir = match std::env::var_os("PAGEHUB_DATA_DIR").or_else(|| std::env::var_os("CATCHLINGER_DATA_DIR")) {
        Some(value) if !value.is_empty() => {
            let path = std::path::PathBuf::from(value);
            if !path.is_absolute() {
                return Err("PAGEHUB_DATA_DIR 必须是绝对路径".into());
            }
            path
        }
        _ => {
            let root = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
            #[cfg(target_os = "windows")]
            {
                let parent = root.parent().ok_or("无法确定本地数据目录")?;
                let new = root.join("library");
                migrate_windows_library(parent, &new)?;
                new
            }
            #[cfg(not(target_os = "windows"))]
            {
                root
            }
        }
    };
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

#[cfg(target_os = "windows")]
fn migrate_windows_library(parent: &std::path::Path, target: &std::path::Path) -> Result<(), String> {
    let _guard = DATA_MIGRATION.lock().map_err(|_| "无法迁移本地数据")?;
    if target.is_dir() { return Ok(()); }
    let root = target.parent().ok_or("无法确定资料库目录")?;
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    // Publish the whole library at once, including offline assets and provider settings.
    let staging = root.join(format!(".library-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&staging).map_err(|e| e.to_string())?;
    let result = (|| {
        let old = parent.join("catchlinger");
        let original = parent.join("tech.sxyicheng.catchlinger");
        for name in [".env.local", "cloud-locations.json", "webdav.json", "baidu-session.json", "image-provider",
                     "assets", "backups", "logs", "capture-browser"] {
            let source = old.join(name);
            if source.try_exists().map_err(|e| e.to_string())? {
                copy_library_entry(&source, &staging.join(name)).map_err(|e| format!("无法迁移 {name}：{e}"))?;
            }
        }
        migrate_windows_data(&original, &staging, &old)?;
        match std::fs::rename(&staging, target) {
            Ok(()) => Ok(()),
            Err(_) if target.is_dir() => Ok(()),
            Err(e) => Err(format!("无法启用 PageHub 资料库：{e}")),
        }
    })();
    let _ = std::fs::remove_dir_all(staging);
    result
}

#[cfg(target_os = "windows")]
fn copy_library_entry(source: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(source)?;
    if meta.file_attributes() & 0x400 != 0 {
        return Err(std::io::Error::other("请先将重解析点还原为本地文件或目录"));
    }
    if meta.is_dir() {
        std::fs::create_dir(dest)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            let name = entry.file_name();
            let renamed = match name.to_str() {
                Some("cloud-sync-latest.sqlite3") => "pagehub-cloud-sync-latest.sqlite3".into(),
                Some("cl-mcp.log") => "pagehub-mcp.log".into(),
                _ => name,
            };
            copy_library_entry(&entry.path(), &dest.join(renamed))?;
        }
    } else {
        std::fs::copy(source, dest)?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn migrate_windows_data(old: &std::path::Path, new: &std::path::Path, recent: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(new).map_err(|e| format!("无法创建数据目录：{e}"))?;
    let old_secret = old.join(".env.local");
    let new_secret = new.join(".env.local");
    if old_secret.is_file() && !new_secret.exists() {
        use std::io::Write;
        let contents = std::fs::read(old_secret).map_err(|e| format!("无法读取旧密钥：{e}"))?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(new_secret)
            .map_err(|e| format!("无法迁移密钥：{e}"))?;
        output
            .write_all(&contents)
            .map_err(|e| format!("无法迁移密钥：{e}"))?;
    }
    migrate_database(&[new, recent, old], new)?;
    Ok(())
}

fn migrate_database(sources: &[&std::path::Path], new: &std::path::Path) -> Result<(), String> {
    let new_db = new.join("pagehub.sqlite3");
    if new_db.exists() {
        return Ok(());
    }
    let mut candidates = Vec::new();
    for dir in sources {
        if !dir.is_dir() {
            continue;
        }
        let legacy_db = dir.join("catchlinger.sqlite3");
        if legacy_db.is_file() {
            candidates.push(legacy_db);
            break;
        }
        for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().is_some_and(|ext| ext == "sqlite3") && path != new_db {
                if let Ok(db) =
                    Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                {
                    let is_library = db.query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'items'", [], |row| row.get::<_, i64>(0)).unwrap_or(0) == 1;
                    if is_library {
                        candidates.push(path);
                    }
                }
            }
        }
        if !candidates.is_empty() {
            break;
        }
    }
    if candidates.len() > 1 {
        return Err("发现多个旧数据库，请保留需要迁移的数据库后重试".into());
    }
    if let Some(old_db) = candidates.pop() {
        let temporary = new.join(format!("migration-{}.sqlite3", uuid::Uuid::new_v4()));
        let result: Result<(), String> = (|| {
            let db =
                Connection::open_with_flags(old_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|e| format!("无法读取旧数据库：{e}"))?;
            db.execute("VACUUM INTO ?1", [temporary.to_string_lossy().as_ref()])
                .map_err(|e| format!("无法迁移数据库：{e}"))?;
            std::fs::hard_link(&temporary, &new_db)
                .map_err(|e| format!("无法保存迁移后的数据库：{e}"))?;
            Ok(())
        })();
        let _ = std::fs::remove_file(&temporary);
        result?;
    }
    Ok(())
}

fn database(app: &tauri::AppHandle) -> Result<Connection, String> {
    let _guard = DATABASE_INIT
        .lock()
        .map_err(|_| "无法初始化本地数据库".to_string())?;
    let dir = data_dir(app)?;
    migrate_database(&[&dir], &dir)?;
    let db_path = dir.join("pagehub.sqlite3");
    let prior_modified = std::fs::metadata(&db_path).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis().min(i64::MAX as u128) as i64).unwrap_or(0);
    let conn = Connection::open(&db_path).map_err(|e| e.to_string())?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    let had_sync_clock: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sync_clock')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if identity::needs_upgrade(&conn).map_err(|e| e.to_string())? {
        let backups = dir.join("backups");
        std::fs::create_dir_all(&backups).map_err(|e| e.to_string())?;
        let backup = backups.join(format!("pre-uuid-{}.sqlite3", uuid::Uuid::new_v4()));
        conn.execute("VACUUM INTO ?1", [backup.to_string_lossy().as_ref()])
            .map_err(|e| format!("无法备份旧版资料库，已取消升级：{e}"))?;
    }
    initialize_database(&conn)?;
    image_store::migrate(&conn, &dir)?;
    if !had_sync_clock && prior_modified > 0 {
        conn.execute("UPDATE sync_clock SET updated_ms=?1 WHERE id=1 AND EXISTS(SELECT 1 FROM items)", [prior_modified]).map_err(|e| e.to_string())?;
    }
    sync_journal::attach(&conn, &dir).map_err(|e| format!("本地变更记录初始化失败：{e}"))?;
    Ok(conn)
}

fn database_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA data_version", [], |row| row.get(0))
}

// A persistent connection can detect commits from independent stdio MCP processes.
fn watch_database_changes(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let mut connection: Option<Connection> = None;
        let mut previous = None;
        let mut clock = None;
        loop {
            if connection.is_none() {
                connection = database(&app).ok();
                if let Some(conn) = connection.as_ref() {
                    clock = collection_clock(conn).ok();
                    let _ = write_local_sync_clock(&app, conn);
                }
                previous = None;
            }
            if let Some(conn) = connection.as_ref() {
                // Recover unfinished extension work even if the browser closed mid-capture.
                if capture_queue::pending(conn, None) {
                    capture_queue::start(app.clone());
                }
                match database_version(conn) {
                    Ok(version) => {
                        if previous != Some(version) {
                            if let Ok(updated) = collection_clock(conn) {
                                if clock != Some(updated) {
                                    clock = Some(updated);
                                    let _ = write_local_sync_clock(&app, conn);
                                    let _ = app.emit("sync-clock-changed", updated);
                                }
                            }
                            let _ = app.emit("collection-changed", ());
                        }
                        previous = Some(version);
                    }
                    Err(_) => {
                        connection = None;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
}

fn initialize_database(conn: &Connection) -> Result<(), String> {
    identity::initialize_tables(conn).map_err(|e| e.to_string())?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS custom_tags (
            name TEXT PRIMARY KEY COLLATE NOCASE
        );
        CREATE INDEX IF NOT EXISTS reader_notes_item_id_idx ON reader_notes(item_id);",
    )
    .map_err(|e| e.to_string())?;
    conn.execute_batch(image_store::SCHEMA).map_err(|e| e.to_string())?;
    let note_columns = conn
        .prepare("PRAGMA table_info(reader_notes)")
        .map_err(|e| e.to_string())?
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    for (name, definition) in [
        ("anchor_text", "TEXT NOT NULL DEFAULT ''"),
        ("start_offset", "INTEGER"),
        ("end_offset", "INTEGER"),
        ("element_index", "INTEGER"),
        ("updated_at", "TEXT NOT NULL DEFAULT ''"),
        ("tags", "TEXT NOT NULL DEFAULT '[]'"),
    ] {
        if !note_columns.iter().any(|column| column == name) {
            conn.execute(
                &format!("ALTER TABLE reader_notes ADD COLUMN {name} {definition}"),
                [],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    let columns = conn
        .prepare("PRAGMA table_info(items)")
        .map_err(|e| e.to_string())?
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    if !columns.iter().any(|c| c == "summary") {
        conn.execute(
            "ALTER TABLE items ADD COLUMN summary TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    if !columns.iter().any(|c| c == "tags") {
        conn.execute(
            "ALTER TABLE items ADD COLUMN tags TEXT NOT NULL DEFAULT '[]'",
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    if !columns.iter().any(|c| c == "body") {
        conn.execute(
            "ALTER TABLE items ADD COLUMN body TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    if !columns.iter().any(|c| c == "source_note") {
        conn.execute(
            "ALTER TABLE items ADD COLUMN source_note TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    if !columns.iter().any(|c| c == "liked") {
        conn.execute(
            "ALTER TABLE items ADD COLUMN liked INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    if !columns.iter().any(|c| c == "archived") {
        conn.execute(
            "ALTER TABLE items ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    if !columns.iter().any(|c| c == "content_type") {
        conn.execute(
            "ALTER TABLE items ADD COLUMN content_type TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    identity::migrate(conn).map_err(|e| format!("升级资料库 UUID 失败：{e}"))?;
    let missing = {
        let mut stmt = conn
            .prepare("SELECT id, url FROM items WHERE content_type = '' AND url IS NOT NULL")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    for (id, url) in missing {
        conn.execute(
            "UPDATE items SET content_type = ?1 WHERE id = ?2",
            params![content_kind::detect(&url).as_str(), id],
        )
        .map_err(|e| e.to_string())?;
    }
    if !note_columns.iter().any(|column| column == "tags") {
        conn.execute("UPDATE reader_notes SET tags = COALESCE((SELECT tags FROM items WHERE items.id = reader_notes.item_id), '[]')", []).map_err(|e| e.to_string())?;
    }
    conn.execute_batch("CREATE INDEX IF NOT EXISTS items_created_at_idx ON items(created_at DESC,id DESC);").map_err(|e| e.to_string())?;
    initialize_sync_clock(conn)?;
    search::initialize_revisions(conn).map_err(|e| e.to_string())?;
    Ok(())
}

fn initialize_sync_clock(conn: &Connection) -> Result<(), String> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS sync_clock (id INTEGER PRIMARY KEY CHECK(id=1), updated_ms INTEGER NOT NULL); INSERT OR IGNORE INTO sync_clock VALUES (1, 0);").map_err(|e| e.to_string())?;
    for table in ["items", "reader_notes", "image_refs", "custom_tags"] {
        for operation in ["INSERT", "UPDATE", "DELETE"] {
            let sql = format!("CREATE TRIGGER IF NOT EXISTS sync_{table}_{operation} AFTER {operation} ON {table} BEGIN UPDATE sync_clock SET updated_ms = max(updated_ms + 1, CAST((julianday('now')-2440587.5)*86400000 AS INTEGER)) WHERE id=1; END;");
            conn.execute_batch(&sql).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn collection_clock(conn: &Connection) -> Result<i64, String> {
    conn.query_row("SELECT updated_ms FROM sync_clock WHERE id=1", [], |r| r.get(0))
        .map_err(|e| e.to_string())
}

fn write_local_sync_clock(app: &tauri::AppHandle, conn: &Connection) -> Result<(), String> {
    let updated_ms = collection_clock(conn)?;
    let text = serde_json::json!({"updated_ms": updated_ms}).to_string();
    std::fs::write(data_dir(app)?.join("collection-updated.json"), text).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct AiSettings {
    api_url: String,
    model: String,
    model_configured: bool,
    has_key: bool,
    system_prompt: String,
    default_system_prompt: String,
}

fn read_key(app: &tauri::AppHandle) -> Result<String, String> {
    read_secret(app, "DEEPSEEK_API_KEY")
}

fn read_secret(app: &tauri::AppHandle, key: &str) -> Result<String, String> {
    let _guard = SECRET_FILE.lock().map_err(|_| "无法读取密钥".to_string())?;
    let path = data_dir(app)?.join(".env.local");
    let contents = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(format!("无法读取本地密钥：{e}")),
    };
    Ok(contents
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")))
        .unwrap_or("")
        .to_string())
}

fn write_secret(app: &tauri::AppHandle, key: &str, value: &str) -> Result<(), String> {
    let _guard = SECRET_FILE.lock().map_err(|_| "无法保存密钥".to_string())?;
    let path = data_dir(app)?.join(".env.local");
    let contents = match std::fs::read_to_string(&path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return Err("无法读取密钥文件".into()),
    };
    let prefix = format!("{key}=");
    let mut lines: Vec<String> = contents
        .lines()
        .filter(|line| !line.starts_with(&prefix))
        .map(str::to_string)
        .collect();
    lines.push(format!("{prefix}{value}"));
    std::fs::write(path, format!("{}\n", lines.join("\n"))).map_err(|_| "无法保存密钥".to_string())
}

#[tauri::command]
fn get_ai_settings(app: tauri::AppHandle) -> Result<AiSettings, String> {
    let conn = database(&app)?;
    let saved_model: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'deepseek_model'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let api_url: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'ai_api_url'",
                [],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| "https://api.deepseek.com".into());
    let bound_url = saved_ai_key_url(&conn, &api_url)?;
    Ok(AiSettings {
        has_key: bound_url == api_url && !read_key(&app)?.is_empty(),
        system_prompt: read_ai_system_prompt(&conn)?,
        default_system_prompt: analysis::DEFAULT_AI_SYSTEM_PROMPT.to_string(),
        api_url,
        model_configured: saved_model.is_some(),
        model: saved_model.unwrap_or_else(|| "deepseek-chat".to_string()),
    })
}

fn read_ai_system_prompt(conn: &Connection) -> Result<String, String> {
    Ok(conn.query_row("SELECT value FROM settings WHERE key = 'ai_system_prompt'", [], |r| r.get::<_, String>(0))
        .optional().map_err(|e| e.to_string())?.filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| analysis::DEFAULT_AI_SYSTEM_PROMPT.to_string()))
}

fn saved_ai_key_url(conn: &Connection, current_url: &str) -> Result<String, String> {
    Ok(conn.query_row("SELECT value FROM settings WHERE key = 'ai_key_url'", [], |r| r.get(0))
        .optional().map_err(|e| e.to_string())?.unwrap_or_else(|| current_url.to_string()))
}

fn is_local_ai_url(value: &str) -> bool {
    let Ok(url) = Url::parse(value) else { return false; };
    match url.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

fn resolve_ai_key(base: &str, entered: &str, saved: &str, bound_url: &str) -> Result<String, String> {
    let entered = entered.trim();
    if entered.contains(['\n', '\r']) || entered.len() > 1024 {
        return Err("API Key 格式无效".into());
    }
    if !entered.is_empty() { return Ok(entered.to_string()); }
    if base == bound_url && !saved.is_empty() { return Ok(saved.to_string()); }
    if is_local_ai_url(base) { return Ok(String::new()); }
    Err("更换接口地址时请输入该服务的 API Key".into())
}

fn ai_is_configured(settings: &AiSettings) -> bool {
    settings.has_key || (settings.model_configured && is_local_ai_url(&settings.api_url))
}

#[tauri::command]
fn save_ai_settings(
    app: tauri::AppHandle,
    api_url: String,
    model: String,
    api_key: String,
    system_prompt: String,
) -> Result<(), String> {
    let api_url = normalize_ai_url(&api_url)?;
    let model = model.trim();
    if model.is_empty()
        || model.len() > 100
        || !model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:".contains(c))
    {
        return Err("模型名称无效".into());
    }
    let key = api_key.trim();
    let prompt = system_prompt.trim();
    if prompt.chars().count() > 2000 { return Err("系统提示词不能超过 2000 个字符".into()); }
    let settings = get_ai_settings(app.clone())?;
    let conn = database(&app)?;
    let bound_url = saved_ai_key_url(&conn, &settings.api_url)?;
    resolve_ai_key(&api_url, &api_key, &read_key(&app)?, &bound_url)?;
    if !key.is_empty() {
        write_secret(&app, "DEEPSEEK_API_KEY", key)?;
    }
    conn.execute("INSERT INTO settings(key, value) VALUES ('ai_key_url', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [if key.is_empty() { &bound_url } else { &api_url }]).map_err(|e| e.to_string())?;
    conn.execute("INSERT INTO settings(key, value) VALUES ('deepseek_model', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [model]).map_err(|e| e.to_string())?;
    conn.execute("INSERT INTO settings(key, value) VALUES ('ai_api_url', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [&api_url]).map_err(|e| e.to_string())?;
    conn.execute("INSERT INTO settings(key, value) VALUES ('ai_system_prompt', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [prompt]).map_err(|e| e.to_string())?;
    Ok(())
}

fn normalize_ai_url(value: &str) -> Result<String, String> {
    let url = Url::parse(value.trim()).map_err(|_| "请输入有效的 API 地址".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("API 地址必须是 HTTP(S) 前缀，不能包含账号、参数或片段".into());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

#[tauri::command]
async fn list_ai_models(
    app: tauri::AppHandle,
    api_url: String,
    api_key: String,
) -> Result<Vec<String>, String> {
    let base = normalize_ai_url(&api_url)?;
    let settings = get_ai_settings(app.clone())?;
    let bound_url = saved_ai_key_url(&database(&app)?, &settings.api_url)?;
    let key = resolve_ai_key(&base, &api_key, &read_key(&app)?, &bound_url)?;
    fetch_ai_models(&base, &key).await
}

async fn fetch_ai_models(base: &str, key: &str) -> Result<Vec<String>, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "无法创建网络连接")?;
    let request = client.get(format!("{base}/models"));
    let request = if key.is_empty() { request } else { request.bearer_auth(key) };
    let response = request
        .send()
        .await
        .map_err(|_| "无法连接模型接口，请检查地址和网络")?;
    if !response.status().is_success() {
        return Err(format!(
            "获取模型失败（HTTP {}），请检查地址、密钥及服务商是否支持模型列表",
            response.status().as_u16()
        ));
    }
    let data: serde_json::Value = response
        .json()
        .await
        .map_err(|_| "模型接口返回了无效数据")?;
    let list = data
        .get("data")
        .and_then(|v| v.as_array())
        .ok_or("模型接口未返回兼容的模型列表")?;
    let mut models: Vec<String> = list
        .iter()
        .filter_map(|item| item.get("id").and_then(|id| id.as_str()))
        .filter(|id| !id.is_empty() && id.len() <= 100)
        .map(str::to_string)
        .collect();
    models.sort();
    models.dedup();
    Ok(models)
}

#[tauri::command]
async fn analyze_url(app: tauri::AppHandle, url: String) -> Result<analysis::Analysis, String> {
    analyze_link(app, url, analysis::Access::Interactive).await
}

async fn analyze_link(app: tauri::AppHandle, url: String, access: analysis::Access) -> Result<analysis::Analysis, String> {
    let settings = get_ai_settings(app.clone())?;
    let key = if settings.has_key { read_key(&app)? } else { String::new() };
    if !ai_is_configured(&settings) {
        let source = analysis::fetch_source(&app, &url, access).await?;
        return analyze_without_ai(source);
    }
    let available_tags = list_desktop_tags_in_db(&database(&app)?)?;
    let mut result = analysis::analyze(
        &app,
        &url,
        &settings.api_url,
        &settings.model,
        &key,
        &available_tags,
        &settings.system_prompt,
        access,
    )
    .await?;
    let current_tags = list_desktop_tags_in_db(&database(&app)?)?;
    result.tags = analysis::select_existing_tags(&result.tags, &current_tags);
    Ok(result)
}

async fn analyze_captured_source(app: &tauri::AppHandle, url: &str, source: analysis::Source) -> Result<analysis::Analysis, String> {
    let settings = get_ai_settings(app.clone())?;
    if !ai_is_configured(&settings) {
        return analyze_without_ai(source);
    }
    let key = if settings.has_key { read_key(app)? } else { String::new() };
    let tags = list_desktop_tags_in_db(&database(app)?)?;
    let mut result = analysis::analyze_source(
        source, url, &settings.api_url, &settings.model, &key, &tags, &settings.system_prompt, Some(app),
    ).await?;
    let current = list_desktop_tags_in_db(&database(app)?)?;
    result.tags = analysis::select_existing_tags(&result.tags, &current);
    Ok(result)
}

fn analyze_without_ai(mut source: analysis::Source) -> Result<analysis::Analysis, String> {
    if source.deleted {
        return Ok(analysis::Analysis::deleted());
    }
    let summary = source.page_intro();
    let warning = if source.content_type.is_link_only() {
        source.body.clear();
        "未配置 AI，可手工补充简介和标签。"
    } else {
        "未配置 AI，已使用本地转换；可手工填写摘要和标签。"
    };
    return Ok(analysis::Analysis {
        deleted: false,
        title: source.title,
        summary,
        tags: vec![],
        body: source.body,
        content_type: source.content_type,
        warning: Some(format!("{}{warning}", source.warning.unwrap_or_default())),
        images: source.images,
        source_incomplete: source.incomplete,
    });
}

#[tauri::command]
fn classify_url(url: String) -> Result<content_kind::ContentKind, String> {
    let parsed = Url::parse(url.trim()).map_err(|_| "请输入有效的网址".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("仅支持 HTTP 或 HTTPS 网址".into());
    }
    Ok(content_kind::detect(parsed.as_str()))
}

#[tauri::command]
async fn list_items(app: tauri::AppHandle, query: Option<String>) -> Result<search::Results, String> {
    tauri::async_runtime::spawn_blocking(move || {
        search::search(&database(&app)?, query.as_deref().unwrap_or(""), -1, 0, true)
    }).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
fn search_items(conn: &Connection, query_text: &str) -> Result<Vec<Item>, String> {
    Ok(search::search(conn, query_text, -1, 0, true)?.items)
}

#[tauri::command]
fn set_item_state(
    app: tauri::AppHandle,
    id: String,
    field: String,
    value: bool,
) -> Result<(), String> {
    let sql = match field.as_str() {
        "liked" => "UPDATE items SET liked = ?1 WHERE id = ?2",
        "archived" => "UPDATE items SET archived = ?1 WHERE id = ?2",
        _ => return Err("不支持的操作".into()),
    };
    let updated = database(&app)?
        .execute(sql, params![value, id])
        .map_err(|e| e.to_string())?;
    if updated == 0 {
        return Err("找不到这条收藏".into());
    }
    Ok(())
}

#[derive(Serialize)]
struct ReaderNote {
    id: String,
    item_id: String,
    body: String,
    created_at: String,
    updated_at: String,
    anchor_text: String,
    start_offset: Option<i64>,
    end_offset: Option<i64>,
    element_index: Option<i64>,
    tags: Vec<String>,
}

fn list_notes_in_db(conn: &Connection, item_id: Option<&str>) -> Result<Vec<ReaderNote>, String> {
    let mut stmt = conn.prepare("SELECT id, item_id, body, created_at, updated_at, anchor_text, start_offset, end_offset, element_index, tags FROM reader_notes WHERE (?1 IS NULL OR item_id = ?1) ORDER BY item_id DESC, start_offset IS NULL, start_offset, created_at, id").map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([item_id], |row| {
            Ok(ReaderNote {
                id: row.get(0)?,
                item_id: row.get(1)?,
                body: row.get(2)?,
                created_at: row.get(3)?,
                updated_at: row.get(4)?,
                anchor_text: row.get(5)?,
                start_offset: row.get(6)?,
                end_offset: row.get(7)?,
                element_index: row.get(8)?,
                tags: serde_json::from_str(&row.get::<_, String>(9)?).unwrap_or_default(),
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn list_reader_notes(app: tauri::AppHandle, item_id: String) -> Result<Vec<ReaderNote>, String> {
    list_notes_in_db(&database(&app)?, Some(&item_id))
}

#[tauri::command]
fn list_all_reader_notes(app: tauri::AppHandle) -> Result<Vec<ReaderNote>, String> {
    list_notes_in_db(&database(&app)?, None)
}

#[derive(Deserialize)]
struct AnnotationAnchor {
    text: String,
    start: i64,
    end: i64,
    element_index: Option<i64>,
}

fn add_annotation_in_db(
    conn: &Connection,
    item_id: &str,
    body: &str,
    anchor: AnnotationAnchor,
) -> Result<String, String> {
    let body = body.trim();
    if body.chars().count() > 10000 {
        return Err("批注不能超过 10000 字".into());
    }
    if anchor.start < 0
        || anchor.end < anchor.start
        || anchor.end > 4 * 1024 * 1024
        || anchor.text.chars().count() > 10000
        || anchor
            .element_index
            .is_some_and(|i| !(0..=100000).contains(&i))
        || (anchor.element_index.is_none()
            && (anchor.start == anchor.end || anchor.text.is_empty()))
    {
        return Err("选中的内容无效或过长".into());
    }
    conn.query_row("INSERT INTO reader_notes (item_id, body, anchor_text, start_offset, end_offset, element_index) SELECT id, ?1, ?2, ?3, ?4, ?5 FROM items WHERE id = ?6 RETURNING id", params![body, anchor.text, anchor.start, anchor.end, anchor.element_index, item_id], |r| r.get(0))
        .optional().map_err(|e| e.to_string())?.ok_or_else(|| "找不到这条收藏".into())
}

#[tauri::command]
fn add_annotation(
    app: tauri::AppHandle,
    item_id: String,
    body: String,
    anchor: AnnotationAnchor,
    tags: Option<Vec<String>>,
) -> Result<String, String> {
    let conn = database(&app)?;
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let id = add_annotation_in_db(&tx, &item_id, &body, anchor)?;
    if let Some(tags) = tags {
        set_note_tags_in_db(&tx, &id, &item_id, tags)?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(id)
}

fn set_note_tags_in_db(conn: &Connection, id: &str, item_id: &str, tags: Vec<String>) -> Result<(), String> {
    let tags = serde_json::to_string(&analysis::normalize_manual_tags(tags)?).map_err(|e| e.to_string())?;
    let count = conn.execute("UPDATE reader_notes SET tags = ?1 WHERE id = ?2 AND item_id = ?3", params![tags, id, item_id]).map_err(|e| e.to_string())?;
    if count == 0 { return Err("找不到这条笔记".into()); }
    Ok(())
}

#[tauri::command]
fn set_reader_note_tags(app: tauri::AppHandle, id: String, item_id: String, tags: Vec<String>) -> Result<(), String> {
    set_note_tags_in_db(&database(&app)?, &id, &item_id, tags)
}

fn edit_note_in_db(conn: &Connection, id: &str, item_id: &str, body: &str) -> Result<(), String> {
    let body = body.trim();
    if body.chars().count() > 10000 {
        return Err("批注不能超过 10000 字".into());
    }
    if body.is_empty() {
        let anchored: Option<bool> = conn
            .query_row(
                "SELECT start_offset IS NOT NULL FROM reader_notes WHERE id = ?1 AND item_id = ?2",
                params![id, item_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        match anchored {
            Some(true) => {}
            Some(false) => return Err("普通阅读笔记不能为空".into()),
            None => return Err("找不到这条笔记".into()),
        }
    }
    let changed = conn.execute("UPDATE reader_notes SET body = ?1, updated_at = CURRENT_TIMESTAMP WHERE id = ?2 AND item_id = ?3", params![body, id, item_id]).map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err("找不到这条笔记".into());
    }
    Ok(())
}

#[tauri::command]
fn edit_reader_note(
    app: tauri::AppHandle,
    id: String,
    item_id: String,
    body: String,
    tags: Option<Vec<String>>,
) -> Result<(), String> {
    let conn = database(&app)?;
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    edit_note_in_db(&tx, &id, &item_id, &body)?;
    if let Some(tags) = tags { set_note_tags_in_db(&tx, &id, &item_id, tags)?; }
    tx.commit().map_err(|e| e.to_string())
}

#[tauri::command]
fn add_reader_note(app: tauri::AppHandle, item_id: String, body: String, tags: Option<Vec<String>>) -> Result<String, String> {
    let body = body.trim();
    if body.is_empty() || body.chars().count() > 10000 {
        return Err("笔记不能为空，且不能超过 10000 字".into());
    }
    let conn = database(&app)?;
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let id: String = tx.query_row(
        "INSERT INTO reader_notes (item_id, body) SELECT id, ?1 FROM items WHERE id = ?2 RETURNING id",
        params![body, item_id], |r| r.get(0),
    ).optional().map_err(|e| e.to_string())?.ok_or("找不到这条收藏")?;
    if let Some(tags) = tags { set_note_tags_in_db(&tx, &id, &item_id, tags)?; }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(id)
}

#[tauri::command]
fn delete_reader_note(app: tauri::AppHandle, id: String, item_id: String) -> Result<(), String> {
    database(&app)?
        .execute(
            "DELETE FROM reader_notes WHERE id = ?1 AND item_id = ?2",
            params![id, item_id],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Deserialize)]
struct SaveItem {
    url: String,
    title: String,
    summary: String,
    tags: Vec<String>,
    body: Option<String>,
    #[serde(default)]
    source_note: Option<String>,
    #[serde(default)]
    images: Option<Vec<assets::LocalImage>>,
    #[serde(default)]
    source_incomplete: Option<bool>,
    #[serde(default)]
    content_type: Option<content_kind::ContentKind>,
}

fn validate_item_metadata(title: &str, summary: &str) -> Result<(), String> {
    if title.trim().is_empty() || title.trim().chars().count() > 500 {
        return Err("标题不能为空，且不能超过 500 个字符".into());
    }
    if summary.chars().count() > 2000 {
        return Err("摘要不能超过 2000 个字符".into());
    }
    Ok(())
}

#[tauri::command]
fn save_item(app: tauri::AppHandle, item: SaveItem, note: Option<String>) -> Result<(), String> {
    if save_item_in_db_with_note(&database(&app)?, item, true, note.as_deref().unwrap_or(""))? {
        Ok(())
    } else {
        Err("该链接已收录，请在收藏列表中打开已有内容。".into())
    }
}

#[derive(Deserialize)]
struct BookmarkImportEntry {
    url: String,
    title: String,
    tags: Vec<String>,
}

#[derive(Serialize)]
struct BookmarkImportResult {
    imported: usize,
    duplicates: usize,
    invalid: usize,
}

fn import_bookmarks_in_db(conn: &Connection, entries: Vec<BookmarkImportEntry>) -> Result<BookmarkImportResult, String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let mut result = BookmarkImportResult { imported: 0, duplicates: 0, invalid: 0 };
    for entry in entries {
        let parsed = match Url::parse(entry.url.trim()) {
            Ok(url) if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() => url,
            _ => { result.invalid += 1; continue; }
        };
        let title: String = entry.title.trim().chars().take(500).collect();
        let title = if title.is_empty() { parsed.as_str() } else { &title };
        let tags = entry.tags.into_iter().map(|tag| tag.replace([',', '，', '\n', '\r'], " ").trim().chars().take(40).collect()).collect();
        let tags = serde_json::to_string(&analysis::normalize_manual_tags(tags)?).map_err(|e| e.to_string())?;
        let changed = tx.execute("INSERT INTO items (url, title, tags, content_type) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(url) DO NOTHING", params![parsed.as_str(), title, tags, content_kind::detect(parsed.as_str()).as_str()]).map_err(|e| e.to_string())?;
        if changed == 0 { result.duplicates += 1; } else { result.imported += 1; }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(result)
}

#[tauri::command]
fn import_bookmarks(app: tauri::AppHandle, entries: Vec<BookmarkImportEntry>) -> Result<BookmarkImportResult, String> {
    import_bookmarks_in_db(&database(&app)?, entries)
}

#[tauri::command]
async fn import_online_collection(app: tauri::AppHandle, source: String, input: String, api_key: String) -> Result<BookmarkImportResult, String> {
    let entries = bulk_sources::fetch(&source, &input, &api_key).await?;
    import_bookmarks_in_db(&database(&app)?, entries)
}

#[derive(Deserialize)]
struct NewNoteArticle {
    title: String,
    summary: String,
    tags: Vec<String>,
    body: String,
}

fn create_note_article_in_db(conn: &Connection, note: NewNoteArticle) -> Result<String, String> {
    validate_item_metadata(&note.title, &note.summary)?;
    if note.body.len() > 2 * 1024 * 1024 {
        return Err("正文过长".into());
    }
    let tags = serde_json::to_string(&analysis::normalize_manual_tags(note.tags)?)
        .map_err(|e| e.to_string())?;
    conn.query_row("INSERT INTO items (url, title, summary, tags, body, content_type) VALUES (NULL, ?1, ?2, ?3, ?4, 'note') RETURNING id", params![note.title.trim(), note.summary.trim(), tags, note.body], |r| r.get(0)).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct Inspiration {
    preview: String,
    url: String,
}

// Existing extension captures have no separate source column. Match only the
// generated template so custom HTML and edited articles retain their layout.
fn parse_inspiration(body: &str) -> Option<Inspiration> {
    let html = html_body::fragment(body)?;
    let decode = |s: &str| s.replace("&lt;", "<").replace("&gt;", ">")
        .replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&");
    let (quote, url) = if let Some(clip) = html.strip_prefix("<!--pagehub:clip-->\n<blockquote>") {
        (clip.strip_suffix("</blockquote>")?, String::new())
    } else {
        let (quote, source) = html.strip_prefix("<blockquote>")?
            .split_once("</blockquote><p>来源：<a href=\"")?;
        let (href, label) = source.strip_suffix("</a></p>")?.split_once("\">")?;
        if href != label || href.contains(['<', '"']) {
            return None;
        }
        let url = Url::parse(&decode(href)).ok()?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return None;
        }
        (quote, url.to_string())
    };
    let text = quote.replace("<br>", "\n");
    if text.contains('<') {
        return None;
    }
    let text = decode(&text);
    let mut preview: String = text.chars().take(300).collect();
    if preview.len() < text.len() {
        preview.push('…');
    }
    Some(Inspiration { preview, url })
}

// Browser-selected text is independent of the article URL's uniqueness.
fn save_browser_inspiration_in_db(conn: &Connection, url: &str, title: &str, selection: &str) -> Result<(), String> {
    let url = Url::parse(url).map_err(|_| "请输入有效的网址")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() { return Err("仅支持 HTTP 或 HTTPS 网址".into()); }
    let selection = selection.trim();
    if selection.is_empty() || selection.chars().count() > 10000 { return Err("选中的文字为空或超过 10000 字".into()); }
    fn escape(text: &str) -> String { text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;") }
    let title: String = (if title.trim().is_empty() { url.host_str().unwrap_or("网页灵感") } else { title.trim() }).chars().take(500).collect();
    let summary: String = selection.chars().take(200).collect();
    let body = format!("{}<blockquote>{}</blockquote><p>来源：<a href=\"{}\">{}</a></p>", html_body::PREFIX, escape(selection).replace("\r\n", "\n").replace('\n', "<br>"), escape(url.as_str()), escape(url.as_str()));
    create_note_article_in_db(conn, NewNoteArticle { title, summary, body, tags: vec![] }).map(|_| ())
}

#[tauri::command]
async fn create_note_article(app: tauri::AppHandle, note: NewNoteArticle) -> Result<(), String> {
    validate_item_metadata(&note.title, &note.summary)?;
    let prepared = image_archive::prepare_edit(None, &note.body, &data_dir(&app)?).await?;
    let mut conn = database(&app)?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let id = create_note_article_in_db(&tx, note)?;
    prepared.insert(&tx, &id)?;
    tx.commit().map_err(|e| e.to_string())
}

fn save_item_in_db(conn: &Connection, item: SaveItem) -> Result<(), String> {
    save_item_in_db_with_options(conn, item, false).map(|_| ())
}

fn save_item_in_db_with_options(
    conn: &Connection,
    item: SaveItem,
    only_new: bool,
) -> Result<bool, String> {
    save_item_in_db_with_note(conn, item, only_new, "")
}

fn save_item_in_db_with_note(
    conn: &Connection,
    item: SaveItem,
    only_new: bool,
    note: &str,
) -> Result<bool, String> {
    if note.chars().count() > 10000 {
        return Err("笔记不能超过 10000 个字符".into());
    }
    let parsed = Url::parse(item.url.trim()).map_err(|_| "请输入有效的网址".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("仅支持 HTTP 或 HTTPS 网址".into());
    }
    let title = item.title.trim();
    validate_item_metadata(title, &item.summary)?;
    let tags = analysis::normalize_manual_tags(item.tags)?;
    let tags = serde_json::to_string(&tags).map_err(|e| e.to_string())?;
    let analyzed_kind = item
        .content_type
        .filter(|kind| *kind != content_kind::ContentKind::Note);
    let content_type = analyzed_kind.unwrap_or_else(|| content_kind::detect(parsed.as_str()));
    let link_only = analyzed_kind.is_some_and(|kind| kind.is_link_only());
    let body = if link_only {
        String::new()
    } else {
        item.body.unwrap_or_default()
    };
    if body.len() > 2 * 1024 * 1024 {
        return Err("正文过长".into());
    }
    let source_note = item.source_note.unwrap_or_default();
    if source_note.chars().count() > 1000 {
        return Err("内容提示过长".into());
    }
    let source_incomplete = item.source_incomplete.unwrap_or(!source_note.is_empty());
    let images = if link_only && content_type != content_kind::ContentKind::Video { vec![] } else { item.images.unwrap_or_default() };
    let decoded = decode_images(images)?;
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let old_body: Option<String> = tx
        .query_row(
            "SELECT body FROM items WHERE url = ?1",
            [parsed.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if only_new && old_body.is_some() {
        return Ok(false);
    }
    let replace_source = link_only
        || (!body.is_empty()
            && (!source_incomplete || old_body.as_deref().unwrap_or("").is_empty()));
    tx.execute(
        "INSERT INTO items (url, title, summary, tags, body, source_note, content_type) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(url) DO UPDATE SET title=excluded.title, summary=excluded.summary, tags=excluded.tags, content_type=CASE WHEN ?8 THEN excluded.content_type ELSE items.content_type END, body=CASE WHEN ?8 THEN excluded.body ELSE items.body END, source_note=CASE WHEN ?8 THEN excluded.source_note ELSE items.source_note END",
        params![parsed.as_str(), title, item.summary.trim(), tags, body, source_note, content_type.as_str(), replace_source],
    ).map_err(|e| e.to_string())?;
    if replace_source && !(content_type == content_kind::ContentKind::Video && decoded.is_empty()) {
        let id: String = tx
            .query_row(
                "SELECT id FROM items WHERE url = ?1",
                [parsed.as_str()],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        replace_images(&tx, &id, &decoded, &body, parsed.as_str())?;
    }
    if !note.trim().is_empty() {
        tx.execute("INSERT INTO reader_notes (item_id, body) SELECT id, ?1 FROM items WHERE url = ?2", params![note.trim(), parsed.as_str()]).map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(true)
}

fn decode_images(images: Vec<assets::LocalImage>) -> Result<Vec<(String, String, Vec<u8>)>, String> {
    if images.len() > crate::assets::MAX_IMAGES {
        return Err("图片数量超过限制".into());
    }
    let mut decoded = Vec::new();
    let mut total_size = 0;
    for image in images {
        let bytes = assets::validate(&image)?;
        total_size += bytes.len();
        if total_size > crate::assets::MAX_TOTAL {
            return Err("图片总大小超过限制".into());
        }
        if decoded
            .iter()
            .any(|(source, _, _): &(String, String, Vec<u8>)| source == &image.source)
        {
            return Err("图片地址重复".into());
        }
        decoded.push((image.source, image.mime, bytes));
    }
    Ok(decoded)
}

fn replace_images(
    conn: &Connection,
    item_id: &str,
    images: &[(String, String, Vec<u8>)],
    body: &str,
    url: &str,
) -> Result<(), String> {
    // Read inside the write transaction so a repair completed during the
    // fetch is also available if the same URL failed to download this time.
    let previous = image_store::refs(conn, Some(item_id))?;
    conn.execute("DELETE FROM image_refs WHERE item_id = ?1", [item_id])
        .map_err(|e| e.to_string())?;
    for (source, mime, data) in images {
        let path = conn.path().and_then(|p| std::path::Path::new(p).parent()).ok_or("找不到图片存储目录")?;
        let image = image_store::save(path, source.clone(), mime.clone(), data)?;
        image_store::insert(conn, item_id, &image)?;
    }
    if !previous.is_empty() && !body.is_empty() {
        let mut missing: std::collections::HashSet<_> =
            assets::image_sources(&markdown::reading_markdown(body, url)).into_iter().collect();
        let mut total = 0;
        let mut count = images.len();
        for (source, _, data) in images {
            missing.remove(source);
            total += data.len();
        }
        for image in previous {
            if count >= assets::MAX_IMAGES { break; }
            if missing.contains(&image.source) && total + image.size <= assets::MAX_TOTAL {
                image_store::insert(conn, item_id, &image)?;
                total += image.size;
                count += 1;
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct EditItem {
    id: String,
    title: String,
    summary: String,
    tags: Vec<String>,
    content_type: Option<content_kind::ContentKind>,
    #[serde(default)]
    body: Option<String>,
}

fn edit_item_in_db(conn: &Connection, item: EditItem) -> Result<(), String> {
    use content_kind::ContentKind;
    validate_item_metadata(&item.title, &item.summary)?;
    if item.content_type == Some(ContentKind::Note) {
        return Err("网页收藏不能改为手写文章".into());
    }
    // Switching back to a repository should reopen any saved README without fetching it.
    let kind = if item.content_type == Some(ContentKind::Repo) {
        let (url, has_body): (String, bool) = conn
            .query_row(
                "SELECT url, trim(body) <> '' FROM items WHERE id = ?1 AND url <> ''",
                [&item.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or("找不到可修改类型的网页收藏")?;
        Some(match content_kind::detect(&url) {
            ContentKind::GithubRepo => ContentKind::GithubRepo,
            _ if has_body => ContentKind::ProjectReadme,
            _ => ContentKind::Repo,
        })
    } else {
        item.content_type
    }
    .map(ContentKind::as_str);
    let tags = analysis::normalize_manual_tags(item.tags)?;
    let tags = serde_json::to_string(&tags).map_err(|e| e.to_string())?;
    if item
        .body
        .as_ref()
        .is_some_and(|body| body.len() > 2 * 1024 * 1024)
    {
        return Err("正文过长".into());
    }
    let count = conn
        .execute(
            "UPDATE items SET title = ?1, summary = ?2, tags = ?3,
                body = CASE WHEN content_type = 'note' AND ?5 IS NOT NULL THEN ?5 ELSE body END,
                content_type = coalesce(?6, content_type)
             WHERE id = ?4 AND (?6 IS NULL OR (url <> '' AND content_type <> 'note'))",
            params![item.title.trim(), item.summary.trim(), tags, item.id, item.body, kind],
        )
        .map_err(|e| e.to_string())?;
    if count == 0 {
        if kind.is_some() {
            return Err("找不到可修改类型的网页收藏".into());
        }
        return Err("找不到这条收藏".into());
    }
    Ok(())
}

#[tauri::command]
async fn edit_item(app: tauri::AppHandle, item: EditItem) -> Result<(), String> {
    let Some(body) = &item.body else { return edit_item_in_db(&database(&app)?, item); };
    let old = get_reader_item_in_db(&database(&app)?, &item.id)?;
    if old.content_type != content_kind::ContentKind::Note || old.body == *body {
        return edit_item_in_db(&database(&app)?, item);
    }
    validate_item_metadata(&item.title, &item.summary)?;
    let prepared = image_archive::prepare_edit(Some(&old), body, &data_dir(&app)?).await?;
    let mut conn = database(&app)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    prepared.apply(&tx, &old)?;
    edit_item_in_db(&tx, item)?;
    tx.commit().map_err(|e| e.to_string())
}

fn create_custom_tag_in_db(conn: &Connection, name: &str) -> Result<(), String> {
    let normalized = analysis::normalize_manual_tags(vec![name.to_string()])?;
    let name = normalized.first().ok_or("标签不能为空")?;
    conn.execute(
        "INSERT INTO custom_tags (name) VALUES (?1) ON CONFLICT(name) DO NOTHING",
        [name],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn create_custom_tag(app: tauri::AppHandle, name: String) -> Result<(), String> {
    create_custom_tag_in_db(&database(&app)?, &name)
}

fn rename_desktop_tag_in_db(
    conn: &mut Connection,
    old_name: &str,
    new_name: &str,
) -> Result<(), String> {
    if old_name.trim().is_empty() {
        return Err("标签不能为空".into());
    }
    let normalized = analysis::normalize_manual_tags(vec![new_name.to_string()])?;
    let new_name = normalized.first().ok_or("标签不能为空")?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    for table in ["items", "reader_notes"] {
    let rows = {
        let mut stmt = tx
            .prepare(&format!("SELECT id, tags FROM {table} WHERE json_valid(tags)"))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    for (id, raw_tags) in rows {
        let Ok(serde_json::Value::Array(mut tags)) =
            serde_json::from_str::<serde_json::Value>(&raw_tags)
        else {
            continue;
        };
        let mut renamed = false;
        let mut seen = std::collections::HashSet::new();
        tags.retain_mut(|tag| {
            if tag
                .as_str()
                .is_some_and(|value| value.eq_ignore_ascii_case(old_name))
            {
                *tag = serde_json::Value::String(new_name.clone());
                renamed = true;
            }
            tag.as_str()
                .is_some_and(|value| seen.insert(value.to_lowercase()))
        });
        if renamed {
            let new_tags = serde_json::to_string(&tags).map_err(|e| e.to_string())?;
            tx.execute(
                &format!("UPDATE {table} SET tags = ?1 WHERE id = ?2"),
                params![new_tags, id],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    }
    tx.execute(
        "DELETE FROM custom_tags WHERE name = ?1 COLLATE NOCASE",
        [old_name],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO custom_tags (name) VALUES (?1) ON CONFLICT(name) DO NOTHING",
        [new_name],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

#[tauri::command]
fn rename_desktop_tag(
    app: tauri::AppHandle,
    old_name: String,
    new_name: String,
) -> Result<(), String> {
    rename_desktop_tag_in_db(&mut database(&app)?, &old_name, &new_name)
}

fn delete_desktop_tag_in_db(conn: &mut Connection, name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("标签不能为空".into());
    }
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    for table in ["items", "reader_notes"] {
    let rows = {
        let mut stmt = tx
            .prepare(&format!("SELECT id, tags FROM {table} WHERE json_valid(tags)"))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    for (id, raw_tags) in rows {
        let Ok(serde_json::Value::Array(mut tags)) =
            serde_json::from_str::<serde_json::Value>(&raw_tags)
        else {
            continue;
        };
        let old_len = tags.len();
        tags.retain(|tag| {
            !tag.as_str()
                .is_some_and(|value| value.eq_ignore_ascii_case(name))
        });
        if tags.len() != old_len {
            let new_tags = serde_json::to_string(&tags).map_err(|e| e.to_string())?;
            tx.execute(
                &format!("UPDATE {table} SET tags = ?1 WHERE id = ?2"),
                params![new_tags, id],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    }
    tx.execute(
        "DELETE FROM custom_tags WHERE name = ?1 COLLATE NOCASE",
        [name],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_desktop_tag(app: tauri::AppHandle, name: String) -> Result<(), String> {
    delete_desktop_tag_in_db(&mut database(&app)?, &name)
}

#[tauri::command]
fn list_desktop_tags(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    let conn = database(&app)?;
    list_desktop_tags_in_db(&conn)
}

fn list_desktop_tags_in_db(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare("SELECT name FROM custom_tags UNION ALL SELECT json_each.value FROM items, json_each(CASE WHEN json_valid(items.tags) THEN items.tags ELSE '[]' END) WHERE json_each.type = 'text' UNION ALL SELECT json_each.value FROM reader_notes, json_each(CASE WHEN json_valid(reader_notes.tags) THEN reader_notes.tags ELSE '[]' END) WHERE json_each.type = 'text'")
        .map_err(|e| e.to_string())?;
    let names = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut unique: Vec<String> = Vec::new();
    for name in names {
        if !name.trim().is_empty()
            && !unique
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&name))
        {
            unique.push(name);
        }
    }
    Ok(unique)
}

fn set_item_tags_in_db(conn: &Connection, id: &str, tags: Vec<String>) -> Result<(), String> {
    let tags = analysis::normalize_manual_tags(tags)?;
    let tags = serde_json::to_string(&tags).map_err(|e| e.to_string())?;
    let count = conn
        .execute(
            "UPDATE items SET tags = ?1 WHERE id = ?2",
            params![tags, id],
        )
        .map_err(|e| e.to_string())?;
    if count == 0 {
        return Err("找不到这条收藏".into());
    }
    Ok(())
}

#[tauri::command]
fn set_item_tags(app: tauri::AppHandle, id: String, tags: Vec<String>) -> Result<(), String> {
    set_item_tags_in_db(&database(&app)?, &id, tags)
}

#[derive(Serialize)]
struct ReaderItem {
    capture_pending: bool,
    inspiration: Option<Inspiration>,
    id: String,
    url: String,
    title: String,
    summary: String,
    body: String,
    source_note: String,
    content_type: content_kind::ContentKind,
    images: Vec<image_store::ImageRef>,
}

#[tauri::command]
fn get_reader_item_in_db(conn: &Connection, id: &str) -> Result<ReaderItem, String> {
    let (url, title, summary, body, source_note, kind): (String, String, String, String, String, String) = conn
        .query_row(
            "SELECT coalesce(url, ''), title, summary, body, source_note, content_type FROM items WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .map_err(|_| "找不到这条收藏".to_string())?;
    let images = image_store::refs(conn, Some(id))?;
    Ok(ReaderItem {
        capture_pending: body.is_empty() && capture_queue::pending(conn, Some(id)),
        inspiration: (kind == "note").then(|| parse_inspiration(&body)).flatten(),
        id: id.to_owned(),
        content_type: content_kind::ContentKind::from_stored(&kind, &url),
        url,
        title,
        summary,
        body,
        source_note,
        images,
    })
}

#[tauri::command]
fn get_reader_item(app: tauri::AppHandle, id: String) -> Result<ReaderItem, String> {
    get_reader_item_in_db(&database(&app)?, &id)
}

fn update_reader_body_in_db(
    conn: &mut Connection,
    old: &ReaderItem,
    body: &str,
    prepared: &image_archive::Prepared,
) -> Result<ReaderItem, String> {
    if body.len() > 2 * 1024 * 1024 {
        return Err("正文过长，不能超过 2 MiB".into());
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    prepared.apply(&tx, old)?;
    tx.execute("UPDATE items SET body = ?1 WHERE id = ?2", params![body, old.id])
        .map_err(|e| e.to_string())?;
    let result = get_reader_item_in_db(&tx, &old.id)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(result)
}

#[tauri::command]
async fn update_reader_body(
    app: tauri::AppHandle,
    id: String,
    expected_body: String,
    body: String,
) -> Result<ReaderItem, String> {
    let old = get_reader_item_in_db(&database(&app)?, &id)?;
    if old.body != expected_body {
        return Err("正文已被其他操作修改，请复制当前编辑内容后重新打开文章。".into());
    }
    if old.content_type.is_link_only() { return Err("这条收藏没有可编辑的正文。".into()); }
    let prepared = image_archive::prepare_edit(Some(&old), &body, &data_dir(&app)?).await?;
    update_reader_body_in_db(&mut database(&app)?, &old, &body, &prepared)
}

#[tauri::command]
async fn fetch_reader_content(
    app: tauri::AppHandle,
    id: String,
    force: Option<bool>,
) -> Result<ReaderItem, String> {
    let existing = get_reader_item_in_db(&database(&app)?, &id)?;
    if existing.url.is_empty() {
        return Err("手写文章没有原网页，不能重新获取。".into());
    }
    if (!existing.body.trim().is_empty() || existing.content_type.is_link_only())
        && !force.unwrap_or(false)
    {
        return Ok(existing);
    }
    let source = analysis::fetch_source(&app, &existing.url, analysis::Access::Interactive).await?;
    let settings = get_ai_settings(app.clone())?;
    let (source, summary) = if ai_is_configured(&settings) {
        let key = if settings.has_key { read_key(&app)? } else { String::new() };
        // Updating the article only reports capture problems. Summary
        // diagnostics stay in the AI trace.
        let warning = source.warning.clone();
        let available_tags = list_desktop_tags_in_db(&database(&app)?)?;
        let result = analysis::analyze_source(
            source,
            &existing.url,
            &settings.api_url,
            &settings.model,
            &key,
            &available_tags,
            &settings.system_prompt,
            Some(&app),
        )
        .await?;
        (
            analysis::Source {
                deleted: result.deleted,
                title: result.title,
                body: result.body,
                content_type: result.content_type,
                warning,
                images: result.images,
                incomplete: result.source_incomplete,
            },
            Some(result.summary),
        )
    } else {
        let intro = source.page_intro();
        let summary = (!intro.is_empty()).then_some(intro);
        (source, summary)
    };
    replace_reader_source_in_db(&mut database(&app)?, &existing, source, summary.as_deref())
}

fn replace_reader_source_in_db(
    conn: &mut Connection,
    existing: &ReaderItem,
    mut source: analysis::Source,
    summary: Option<&str>,
) -> Result<ReaderItem, String> {
    if source.deleted {
        conn.execute(
            "UPDATE items SET title = ?1, summary = ?1 WHERE id = ?2 AND url = ?3",
            params![analysis::DELETED_ARTICLE, existing.id, existing.url],
        )
        .map_err(|error| error.to_string())?;
        return get_reader_item_in_db(conn, &existing.id);
    }
    let summary = summary.map(str::trim).filter(|value| !value.is_empty());
    let link_only = source.content_type.is_link_only();
    if link_only {
        source.body.clear();
        if source.content_type != content_kind::ContentKind::Video { source.images.clear(); }
    }
    if source.incomplete
        && (!existing.body.trim().is_empty() || (!link_only && source.body.trim().is_empty()))
    {
        let mut warning = source.warning.unwrap_or_else(|| "未能获取完整的网页正文。".into());
        if !existing.body.trim().is_empty() {
            warning.push_str("已保留原有正文和图片。");
        }
        if let Some(summary) = summary {
            conn.execute(
                "UPDATE items SET summary = ?1, source_note = ?2 WHERE id = ?3 AND url = ?4 AND body = ?5 AND summary = ?6 AND (content_type IN ('', ?7) OR (content_type = 'repo' AND ?7 = 'github_repo'))",
                params![summary, warning, existing.id, existing.url, existing.body, existing.summary, existing.content_type.as_str()],
            ).map_err(|e| e.to_string())?;
            return get_reader_item_in_db(conn, &existing.id);
        }
        return Err(warning);
    }
    if !link_only && source.body.trim().is_empty() {
        return Err(source
            .warning
            .unwrap_or_else(|| "没有可读取的原始内容，请打开原网页。".into()));
    }
    let decoded: Vec<_> = source
        .images
        .iter()
        .map(|image| {
            Ok((
                image.source.clone(),
                image.mime.clone(),
                assets::validate(image)?,
            ))
        })
        .collect::<Result<_, String>>()?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    // Empty AI results indicate failure, so keep the previous introduction.
    // A concurrently edited introduction also takes precedence over this fetch.
    let changed = tx
        .execute(
            "UPDATE items SET body = ?1, source_note = ?2, title = CASE WHEN title = url OR title = substr(url, 1, 500) OR title = '' THEN ?6 ELSE title END, summary = CASE WHEN summary = ?8 THEN coalesce(?7, summary) ELSE summary END, content_type = ?9 WHERE id = ?3 AND url = ?4 AND body = ?5 AND (content_type IN ('', ?10) OR (content_type = 'repo' AND ?10 = 'github_repo'))",
            params![
                source.body,
                source.warning.unwrap_or_default(),
                existing.id,
                existing.url,
                existing.body,
                source.title,
                summary,
                existing.summary,
                source.content_type.as_str(),
                existing.content_type.as_str()
            ],
        )
        .map_err(|e| e.to_string())?;
    if changed > 0 {
        if !link_only || !decoded.is_empty() {
            replace_images(&tx, &existing.id, &decoded, &source.body, &existing.url)?;
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    get_reader_item_in_db(conn, &existing.id)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ExtensionBrowser {
    Chrome,
    Edge,
    Firefox,
}

#[tauri::command]
fn open_extension_store(browser: ExtensionBrowser) -> Result<(), String> {
    let (name, executable, url) = match browser {
        ExtensionBrowser::Chrome => (
            "Google Chrome",
            "chrome.exe",
            "https://chromewebstore.google.com/detail/kdifiohjoggipnfbbhkhlkdkomaekajj",
        ),
        ExtensionBrowser::Edge => (
            "Microsoft Edge",
            "msedge.exe",
            "https://microsoftedge.microsoft.com/addons/detail/phnicdbfpkjcbfgfbgijaaclmfncibdk",
        ),
        ExtensionBrowser::Firefox => (
            "Mozilla Firefox",
            "firefox.exe",
            "https://addons.mozilla.org/firefox/addon/pagehub/",
        ),
    };
    let opened = if cfg!(windows) {
        open::with_detached(url, executable)
    } else {
        open::that_detached(url)
    };
    opened.map_err(|_| {
        format!("无法打开 {name}。请确认已安装该浏览器，或复制以下链接到 {name} 中打开：\n{url}")
    })
}

#[tauri::command]
fn open_original(url: String) -> Result<(), String> {
    let parsed = Url::parse(&url).map_err(|_| "网址无效".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("仅支持 HTTP 或 HTTPS 网址".into());
    }
    open::that(parsed.as_str()).map_err(|_| "无法打开原网页".into())
}

async fn export_images(
    app: &tauri::AppHandle,
    item: &ReaderItem,
) -> Result<Vec<assets::LocalImage>, String> {
    let mut images = Vec::new();
    let dir = data_dir(app)?;
    for image in &item.images {
        images.push(image.hydrate(&dir).await?);
    }
    Ok(images)
}

#[tauri::command]
async fn load_reader_image(app: tauri::AppHandle, id: String, hash: String) -> Result<String, String> {
    let image = image_store::refs(&database(&app)?, Some(&id))?
        .into_iter()
        .find(|image| image.hash == hash)
        .ok_or("文章没有引用这张图片")?;
    Ok(format!(
        "data:{};base64,{}",
        image.mime,
        STANDARD.encode(image.bytes(&data_dir(&app)?).await?)
    ))
}

fn store_video_cover(
    conn: &mut Connection,
    previous: &ReaderItem,
    cover: assets::LocalImage,
) -> Result<image_store::ImageRef, String> {
    let bytes = assets::validate(&cover)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let current = get_reader_item_in_db(&tx, &previous.id)?;
    if current.content_type != content_kind::ContentKind::Video
        || current.url != previous.url || current.images != previous.images
    {
        return Err("视频已更新".into());
    }
    replace_images(&tx, &current.id, &[(cover.source, cover.mime, bytes)], "", &current.url)?;
    let image = image_store::refs(&tx, Some(&current.id))?.into_iter().next().ok_or("封面未保存")?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(image)
}

#[tauri::command]
async fn repair_video_cover(
    app: tauri::AppHandle,
    id: String,
    failed_hash: Option<String>,
) -> Result<image_store::ImageRef, String> {
    let item = get_reader_item_in_db(&database(&app)?, &id)?;
    if item.content_type != content_kind::ContentKind::Video
        || item.images.len() > 1 || item.images.first().map(|i| &i.hash) != failed_hash.as_ref()
    {
        return Err("视频或封面已更新".into());
    }
    let cover = tokio::time::timeout(
        std::time::Duration::from_secs(18), analysis::fetch_video_cover(None, &item.url)
    ).await.ok().flatten().ok_or("未能获取视频封面")?;
    store_video_cover(&mut database(&app)?, &item, cover)
}

#[tauri::command]
fn render_markdown(body: String, images: Vec<image_store::ImageRef>, url: Option<String>) -> Result<String, String> {
    if body.len() > 2 * 1024 * 1024 {
        return Err("正文过长，无法渲染".into());
    }
    markdown::render_refs(&markdown::reading_markdown(&body, url.as_deref().unwrap_or("")), &images)
        .map(html_body::for_webview)
}

#[tauri::command]
fn delete_item(app: tauri::AppHandle, id: String) -> Result<(), String> {
    let mut conn = database(&app)?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM reader_notes WHERE item_id = ?1", [&id])
        .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM image_refs WHERE item_id = ?1", [&id])
        .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM items WHERE id = ?1", [&id])
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

static CLOUD_SYNC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn save_sync_backup(
    app: &tauri::AppHandle,
    local_storage: &std::collections::HashMap<String, String>,
    upload_snapshot: Option<&std::path::Path>,
) -> Result<(), String> {
    let dir = data_dir(app)?.join("backups");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let temporary = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        if let Some(source) = upload_snapshot {
            std::fs::copy(source, &temporary).map_err(|e| e.to_string())?;
        } else {
            local_backup::snapshot(&database(app)?, &temporary)?;
        }
        add_backup_metadata(&temporary, local_storage)?;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&temporary)
            .and_then(|file| file.sync_all())
            .map_err(|e| e.to_string())?;
        std::fs::rename(&temporary, dir.join("pagehub-cloud-sync-latest.sqlite3"))
            .map_err(|e| format!("无法更新同步备份：{e}"))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn backup_filename() -> Result<String, String> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis();
    Ok(format!(
        "pagehub-{stamp}-{}.sqlite3",
        uuid::Uuid::new_v4()
    ))
}

fn export_backup_path(folder: &std::path::Path, date: &str) -> std::path::PathBuf {
    let base = format!("pagehub-backup-{date}");
    let mut path = folder.join(format!("{base}.zip"));
    let mut number = 2;
    while path.exists() {
        path = folder.join(format!("{base}-{number}.zip"));
        number += 1;
    }
    path
}

fn add_backup_metadata(
    path: &std::path::Path,
    local_storage: &std::collections::HashMap<String, String>,
) -> Result<(), String> {
    let snapshot = Connection::open(path).map_err(|e| e.to_string())?;
    snapshot
        .execute_batch(
            "CREATE TABLE backup_metadata (key TEXT PRIMARY KEY, value BLOB NOT NULL);",
        )
        .map_err(|e| e.to_string())?;
    snapshot
        .execute(
            "INSERT INTO backup_metadata VALUES ('format_version', ?1)",
            ["3"],
        )
        .map_err(|e| e.to_string())?;
    snapshot
        .execute(
            "INSERT INTO backup_metadata VALUES ('local_storage', ?1)",
            [serde_json::to_string(&local_storage).map_err(|e| e.to_string())?],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn write_backup(
    current: &Connection,
    target: &std::path::Path,
    local_storage: &std::collections::HashMap<String, String>,
) -> Result<(), String> {
    let temporary = target.with_file_name(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<(), String> {
        local_backup::snapshot(current, &temporary)?;
        add_backup_metadata(&temporary, local_storage)?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map_err(|e| format!("无法保存备份：{e}"))?;
        let copied = (|| -> std::io::Result<()> {
            let mut source = std::fs::File::open(&temporary)?;
            std::io::copy(&mut source, &mut output)?;
            output.sync_all()
        })();
        drop(output);
        if let Err(error) = copied {
            let _ = std::fs::remove_file(target);
            return Err(format!("无法保存备份：{error}"));
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(temporary);
    result
}

#[tauri::command]
async fn export_backup(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(folder) = rfd::FileDialog::new()
            .set_title("选择备份保存文件夹")
            .pick_folder()
        else {
            return Ok(None);
        };
        let date = chrono::Local::now().format("%Y%m%d").to_string();
        let target = export_backup_path(&folder, &date);
        let dir = data_dir(&app)?;
        let work = tempfile::tempdir_in(&dir).map_err(|e| e.to_string())?;
        let db = work.path().join("pagehub.db");
        local_backup::snapshot(&database(&app)?, &db)?;
        local_backup::export(&db, &dir, &target)?;
        Ok(Some(target.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Serialize)]
struct RestoreResult {
    local_storage: Option<std::collections::HashMap<String, String>>,
    safety_backup: String,
}

fn apply_local_restore(
    target: &mut Connection,
    version: i64,
    staged: &Connection,
    safety: &std::path::Path,
    local_storage: &std::collections::HashMap<String, String>,
) -> Result<(), String> {
    write_backup(target, safety, local_storage)?;
    local_backup::preserve_ai(staged, target)?;
    let mcp: Option<String> = target
        .query_row("SELECT value FROM settings WHERE key='mcp_enabled'", [], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some(value) = mcp {
        staged.execute("INSERT OR IGNORE INTO settings(key,value) VALUES ('mcp_enabled', ?1)", [value])
            .map_err(|e| e.to_string())?;
    }

    // A manual restore is a new local change. Commit its clock with the data,
    // so a concurrent sync cannot see the old timestamp and undo the restore.
    let previous: i64 = target.query_row("SELECT updated_ms FROM sync_clock WHERE id=1", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let updated: i64 = staged.query_row(
        "UPDATE sync_clock SET updated_ms=max(updated_ms+1, ?1+1, ?2) WHERE id=1 RETURNING updated_ms",
        params![previous, chrono::Utc::now().timestamp_millis()], |r| r.get(0),
    ).map_err(|_| "无法更新还原后的同步时间")?;
    if updated <= previous || database_version(target).map_err(|e| e.to_string())? != version {
        return Err("还原期间本地数据已变化，请重新选择备份".into());
    }
    sync_restore::replace(target, version, staged).map_err(|e| {
        if e == sync_decision::LOCAL_CHANGED {
            "还原期间本地数据已变化或正在写入，请重新选择备份".into()
        } else {
            e
        }
    })
}

#[tauri::command]
async fn restore_backup(app: tauri::AppHandle, local_storage: std::collections::HashMap<String, String>) -> Result<Option<RestoreResult>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = rfd::FileDialog::new()
            .set_title("选择要还原的备份文件")
            .add_filter("PageHub 备份", &["zip", "db", "sqlite3"])
            .pick_file() else { return Ok(None); };
        let _guard = CLOUD_SYNC_LOCK.try_lock().map_err(|_| "正在同步，请稍后再还原")?;
        let dir = data_dir(&app)?;
        let work = tempfile::tempdir_in(&dir).map_err(|e| e.to_string())?;
        let temp = work.path().join("restore.db");
        let (staged, restored_storage) = if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("zip")) {
            (local_backup::restore(&path, &dir, &temp)?, None)
        } else {
            local_backup::restore_database(&path, &dir, &temp)?
        };
        let mut target = database(&app)?;
        let version = database_version(&target).map_err(|e| e.to_string())?;
        let count = |db: &Connection| db.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))
            .map_err(|e| e.to_string());
        let description = format!(
            "备份文件：{}\n备份中有 {} 条收藏，当前资料库有 {} 条。\n\n还原会先备份当前资料库，再用所选备份替换全部收藏和阅读设置。下次同步会按已设置的方向同步。确定还原吗？",
            path.file_name().unwrap_or_default().to_string_lossy(), count(&staged)?, count(&target)?
        );
        if rfd::MessageDialog::new()
            .set_title("确认还原 PageHub 备份")
            .set_level(rfd::MessageLevel::Warning)
            .set_description(description)
            .set_buttons(rfd::MessageButtons::YesNo)
            .show() != rfd::MessageDialogResult::Yes {
            return Ok(None);
        }
        let backup_dir = dir.join("backups");
        std::fs::create_dir_all(&backup_dir).map_err(|e| e.to_string())?;
        let safety = backup_dir.join(backup_filename()?);
        apply_local_restore(&mut target, version, &staged, &safety, &local_storage)?;
        let _ = write_local_sync_clock(&app, &target);
        Ok(Some(RestoreResult {
            local_storage: restored_storage,
            safety_backup: safety.to_string_lossy().into_owned(),
        }))
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn export_browser_extension(format: String) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if format != "zip" {
            return Err("不支持的插件包格式".into());
        }
        let (filename, extension, bytes): (&str, &str, &[u8]) = (
            "pagehub-extension.zip",
            "zip",
            include_bytes!(concat!(env!("OUT_DIR"), "/pagehub-extension.zip")),
        );
        let Some(path) = rfd::FileDialog::new()
            .set_title("保存浏览器插件包")
            .set_file_name(filename)
            .add_filter(extension, &[extension])
            .save_file()
        else {
            return Ok(None);
        };
        std::fs::write(&path, bytes).map_err(|error| format!("无法保存插件包：{error}"))?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn convert_to_markdown(body: String, url: String) -> Result<String, String> {
    export::as_markdown(&body, &url)
}

#[tauri::command]
async fn export_html(app: tauri::AppHandle, id: String) -> Result<Option<String>, String> {
    let item = get_reader_item_in_db(&database(&app)?, &id)?;
    let images = export_images(&app, &item).await?;
    export::html(item, images).await
}

#[tauri::command]
async fn export_markdown(app: tauri::AppHandle, id: String) -> Result<Option<String>, String> {
    let item = get_reader_item_in_db(&database(&app)?, &id)?;
    let images = export_images(&app, &item).await?;
    export::markdown(item, images).await
}

#[tauri::command]
async fn export_pdf(app: tauri::AppHandle, id: String) -> Result<Option<String>, String> {
    let item = get_reader_item_in_db(&database(&app)?, &id)?;
    let images = export_images(&app, &item).await?;
    export::pdf(&app, item, images).await
}

fn main() {
    if native_capture::is_native_executable() {
        if let Err(error) = native_capture::run() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if stdio_mcp::is_stdio_executable() {
        if let Err(error) = stdio_mcp::run() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    tauri::Builder::default()
        .manage(local_mcp::McpState::default())
        .setup(|app| {
            if let Some(window) = app.get_webview_window("main") {
                window_layout::show_main_window(window)?;
            }
            let handle = app.handle().clone();
            watch_database_changes(handle.clone());
            tauri::async_runtime::spawn(async move {
                local_mcp::restore_on_start(handle);
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            cloud::cloud_locations,
            cloud::cloud_save,
            cloud::cloud_change,
            cloud::cloud_sync,
            cloud::cloud_replicas,
            onedrive::auth::onedrive_client_id,
            onedrive::auth::onedrive_authorize,
            onedrive::auth::onedrive_cancel,
            baidu_auth::baidu_begin_authorization,
            baidu_auth::baidu_finish_authorization,
            baidu_auth::baidu_cancel_authorization,
            baidu_auth::baidu_recover_incomplete_snapshot,
            sync_decision::cloud_editing,
            identity::upgrade_position_keys,
            local_mcp::get_mcp_settings,
            local_mcp::set_mcp_enabled,
            export_backup,
            restore_backup,
            export_browser_extension,
            open_extension_store,
            export_markdown,
            export_html,
            convert_to_markdown,
            export_pdf,
            list_items,
            save_item,
            import_bookmarks,
            import_online_collection,
            create_note_article,
            edit_item,
            delete_item,
            get_ai_settings,
            list_ai_models,
            save_ai_settings,
            analyze_url,
            analysis::analyze_article_draft,
            classify_url,
            get_reader_item,
            update_reader_body,
            image_archive::scan_image_archive,
            image_archive::repair_reader_image,
            image_archive::repair_article_images,
            fetch_reader_content,
            open_original,
            render_markdown,
            load_reader_image,
            repair_video_cover,
            set_item_state,
            list_reader_notes,
            list_all_reader_notes,
            set_reader_note_tags,
            add_annotation,
            edit_reader_note,
            add_reader_note,
            delete_reader_note,
            create_custom_tag,
            rename_desktop_tag,
            delete_desktop_tag,
            list_desktop_tags,
            set_item_tags
        ])
        .run(tauri::generate_context!())
        .expect("无法启动 PageHub 桌面应用");
}

#[cfg(test)]
mod tests {
    use crate::identity::{ID1, ID2};
    #[test]
    fn bookmark_import_skips_duplicates_and_keeps_existing_data() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items(url,title,body,tags) VALUES ('https://example.com/','原题','正文','[\"原标签\"]')", []).unwrap();
        let entry = |url: &str, title: &str, tags: Vec<&str>| BookmarkImportEntry { url: url.into(), title: title.into(), tags: tags.into_iter().map(str::to_string).collect() };
        let result = import_bookmarks_in_db(&conn, vec![entry("https://example.com/", "新题", vec!["覆盖"]), entry("https://example.org/", "标题", vec!["技术", "Rust"]), entry("https://example.org/", "重复", vec![]), entry("javascript:alert(1)", "无效", vec![])]).unwrap();
        assert_eq!((result.imported, result.duplicates, result.invalid), (1, 2, 1));
        let old: (String, String, String) = conn.query_row("SELECT title, body, tags FROM items WHERE url='https://example.com/'", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(old, ("原题".into(), "正文".into(), "[\"原标签\"]".into()));
        let tags: String = conn.query_row("SELECT tags FROM items WHERE url='https://example.org/'", [], |r| r.get(0)).unwrap();
        assert_eq!(tags, "[\"技术\",\"Rust\"]");
    }

    #[test]
    fn reading_an_article_does_not_change_the_sync_clock() {
        let conn = super::Connection::open_in_memory().unwrap();
        super::initialize_database(&conn).unwrap();
        let id: String = conn.query_row("INSERT INTO items(title,body) VALUES ('article','original') RETURNING id", [], |r| r.get(0)).unwrap();
        let before = super::collection_clock(&conn).unwrap();
        let changes = conn.total_changes();
        assert_eq!(super::get_reader_item_in_db(&conn, &id).unwrap().body, "original");
        assert_eq!(conn.total_changes(), changes);
        assert_eq!(super::collection_clock(&conn).unwrap(), before);
        conn.execute("UPDATE items SET body='edited'", []).unwrap();
        assert!(super::collection_clock(&conn).unwrap() > before);
    }
    #[test]
    fn sync_clock_tracks_changes_transactionally() {
        let conn = super::Connection::open_in_memory().unwrap();
        super::initialize_database(&conn).unwrap();
        let clock = || conn.query_row("SELECT updated_ms FROM sync_clock WHERE id=1", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(clock(), 0);
        conn.execute_batch("BEGIN; INSERT INTO items(url,title) VALUES ('https://example.com','example'); ROLLBACK;").unwrap();
        assert_eq!(clock(), 0);
        conn.execute("INSERT INTO items(url,title) VALUES ('https://example.com','example')", []).unwrap();
        assert!(clock() > 0);
    }
    #[test]
    fn refetch_replaces_truncated_url_titles_and_preserves_edits() {
        use super::*;
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        let url = format!(
            "https://mp.weixin.qq.com/s?__biz=test&key={}",
            "a".repeat(600)
        );
        conn.execute(
            "INSERT INTO items(id,url,title,body,liked) VALUES('00000000-0000-4000-8000-000000000001',?1,?2,'旧正文',1)",
            params![url, url.chars().take(500).collect::<String>()],
        )
        .unwrap();
        let source = || analysis::Source {
            deleted: false,
            content_type: content_kind::ContentKind::Article,
            title: "真实文章标题".into(),
            body: "重新获取的正文".into(),
            warning: None,
            images: vec![],
            incomplete: false,
        };
        let existing = get_reader_item_in_db(&conn, ID1).unwrap();
        let result = replace_reader_source_in_db(&mut conn, &existing, source(), None).unwrap();
        assert_eq!(result.title, "真实文章标题");
        assert_eq!(result.body, "重新获取的正文");
        assert_eq!(
            conn.query_row("SELECT liked FROM items WHERE id='00000000-0000-4000-8000-000000000001'", [], |r| r
                .get::<_, bool>(0))
                .unwrap(),
            true
        );
        conn.execute("UPDATE items SET title='自定义标题' WHERE id='00000000-0000-4000-8000-000000000001'", [])
            .unwrap();
        let existing = get_reader_item_in_db(&conn, ID1).unwrap();
        let result = replace_reader_source_in_db(&mut conn, &existing, source(), None).unwrap();
        assert_eq!(result.title, "自定义标题");
        conn.execute("UPDATE items SET body='并发编辑的正文' WHERE id='00000000-0000-4000-8000-000000000001'", [])
            .unwrap();
        let result = replace_reader_source_in_db(&mut conn, &existing, source(), None).unwrap();
        assert_eq!(result.body, "并发编辑的正文");
        let mut incomplete = source();
        incomplete.incomplete = true;
        assert!(replace_reader_source_in_db(&mut conn, &result, incomplete, None).is_err());
        assert_eq!(
            get_reader_item_in_db(&conn, ID1).unwrap().body,
            "并发编辑的正文"
        );
    }

    #[test]
    fn missing_downloads_keep_new_body_original_urls_and_matching_cached_images() {
        use super::*;
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items(id,url,title,body) VALUES('00000000-0000-4000-8000-000000000001','https://example.com/article','文章','原正文')", []).unwrap();
        for url in ["https://127.0.0.1/old.png", "https://127.0.0.1/removed.png"] {
            conn.execute("INSERT INTO image_refs(item_id,source,mime,hash,size) VALUES(?1,?2,'image/png',lower(hex(zeroblob(32))),8)", params![ID1, url]).unwrap();
        }
        let partial = || {
            // Loopback URLs deterministically fail public-address validation.
            let page = serde_json::from_value(serde_json::json!({
                "url": "https://example.com/article", "title": "新标题", "text": "新正文",
                "metadata": "<meta property='og:type' content='article'>",
                "html": "<div id='js_content'><p>新正文</p><img data-src='https://127.0.0.1/old.png'><img data-src='https://127.0.0.1/new.png?a=1&amp;b=2'><p>最后一段</p></div>"
            })).unwrap();
            let source = tauri::async_runtime::block_on(analysis::source_from_page(page)).unwrap();
            assert!(!source.incomplete && source.images.is_empty() && source.warning.is_none());
            source
        };
        let before = get_reader_item_in_db(&conn, ID1).unwrap();
        let result = replace_reader_source_in_db(&mut conn, &before, partial(), Some(" 模型简介 ")).unwrap();
        assert_eq!(result.summary, "模型简介");
        assert_eq!(search_items(&conn, "").unwrap()[0].summary, "模型简介");
        assert!(result.body.contains("新正文") && result.body.contains("最后一段"));
        assert_eq!(result.images.len(), 1);
        assert_eq!(result.images[0].source, "https://127.0.0.1/old.png");
        assert!(result.source_note.is_empty());
        let key = image_archive::missing_key("https://127.0.0.1/new.png?a=1&b=2");
        let rendered = markdown::render_refs(&result.body, &result.images).unwrap();
        assert!(rendered.contains(&key) && rendered.contains(&result.images[0].hash));
        conn.execute("UPDATE items SET summary='手动编辑' WHERE id='00000000-0000-4000-8000-000000000001'", []).unwrap();
        let result = replace_reader_source_in_db(&mut conn, &result, partial(), Some("过时简介")).unwrap();
        assert_eq!(result.summary, "手动编辑");
    }

    #[test]
    fn unfinished_scroll_keeps_previous_body_and_explains_why() {
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items(id,url,title,body) VALUES(?1,'https://example.com/article','文章','原正文')", [ID1]).unwrap();
        let page = serde_json::from_value(serde_json::json!({
            "url": "https://example.com/article", "title": "新标题", "text": "第一段",
            "metadata": "", "incomplete": true, "html": "<div id='js_content'><p>第一段</p></div>"
        })).unwrap();
        let source = tauri::async_runtime::block_on(analysis::source_from_page(page)).unwrap();
        let before = get_reader_item_in_db(&conn, ID1).unwrap();
        let result = replace_reader_source_in_db(&mut conn, &before, source, Some("摘要")).unwrap();
        assert_eq!(result.body, "原正文");
        assert_eq!(result.source_note, "未能滚动到文章末尾，网页正文可能缺少后续段落。已保留原有正文和图片。");
    }

    #[test]
    fn blocked_refetch_updates_only_summary_and_preserves_concurrent_edits() {
        use super::*;
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items(id,url,title,body,summary,tags) VALUES('00000000-0000-4000-8000-000000000001','https://example.com/article','文章','原正文','原简介','[\"原标签\"]')", []).unwrap();
        let source = || analysis::Source {
            deleted: false,
            content_type: content_kind::ContentKind::Article,
            title: "https://example.com/article".into(),
            body: String::new(),
            warning: Some("网页访问受限；未获取原文，已改为直接向 AI 询问链接用途。".into()),
            images: vec![],
            incomplete: true,
        };
        let existing = get_reader_item_in_db(&conn, ID1).unwrap();
        let result =
            replace_reader_source_in_db(&mut conn, &existing, source(), Some("链接用途总结"))
                .unwrap();
        assert_eq!(result.summary, "链接用途总结");
        assert_eq!(result.body, "原正文");
        assert_eq!(result.title, "文章");
        assert_eq!(
            conn.query_row("SELECT tags FROM items WHERE id='00000000-0000-4000-8000-000000000001'", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "[\"原标签\"]"
        );
        conn.execute("UPDATE items SET summary='手工修改' WHERE id='00000000-0000-4000-8000-000000000001'", [])
            .unwrap();
        let result =
            replace_reader_source_in_db(&mut conn, &existing, source(), Some("过时总结")).unwrap();
        assert_eq!(result.summary, "手工修改");
        assert_eq!(result.body, "原正文");
        assert!(replace_reader_source_in_db(&mut conn, &result, source(), Some(" ")).is_err());
    }

    #[test]
    fn refetching_a_deleted_wechat_article_updates_only_title_and_summary() {
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items(id,url,title,body,summary,tags,content_type) VALUES('00000000-0000-4000-8000-000000000001','https://mp.weixin.qq.com/s?mid=1','原标题','原正文','原简介','[\"微信\"]','article')", []).unwrap();
        conn.execute("INSERT INTO image_refs (item_id, source, mime, hash,size) VALUES ('00000000-0000-4000-8000-000000000001', 'image.png', 'image/png', lower(hex(zeroblob(32))), 2)", []).unwrap();
        let existing = get_reader_item_in_db(&conn, ID1).unwrap();
        let result =
            replace_reader_source_in_db(&mut conn, &existing, analysis::Source::deleted(), None)
                .unwrap();
        assert_eq!(result.title, "文章已被删除");
        assert_eq!(result.summary, "文章已被删除");
        assert_eq!(result.body, "原正文");
        assert_eq!(result.images.len(), 1);
        assert_eq!(search_items(&conn, "微信").unwrap()[0].tags, vec!["微信"]);
    }

    #[test]
    fn refetch_reclassifies_a_legacy_portal_and_preserves_manual_summary_edits() {
        use super::*;
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items(id,url,title,body,summary,tags,content_type) VALUES('00000000-0000-4000-8000-000000000001','https://example.com/resources','资源站','旧的网页布局','旧简介','[\"工具\"]','article')", []).unwrap();
        let existing = get_reader_item_in_db(&conn, ID1).unwrap();
        conn.execute("UPDATE items SET summary='手工简介' WHERE id='00000000-0000-4000-8000-000000000001'", [])
            .unwrap();
        let source = analysis::Source {
            deleted: false,
            title: "资源站".into(),
            body: "用于总结的网页信息".into(),
            content_type: content_kind::ContentKind::Website,
            warning: None,
            images: vec![],
            incomplete: false,
        };
        let result =
            replace_reader_source_in_db(&mut conn, &existing, source, Some("新的 AI 简介"))
                .unwrap();
        assert_eq!(result.content_type, content_kind::ContentKind::Website);
        assert!(result.body.is_empty());
        assert!(result.images.is_empty());
        assert_eq!(result.summary, "手工简介");
    }

    #[test]
    fn refetch_updates_summary_without_erasing_it_on_failure_or_concurrent_edit() {
        use super::*;
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items(id,url,title,body,summary,tags) VALUES('00000000-0000-4000-8000-000000000001','https://example.com/article','文章','旧正文','旧简介','[\"原标签\"]')", []).unwrap();
        let source = |body: &str| analysis::Source {
            deleted: false,
            content_type: content_kind::ContentKind::Article,
            title: "文章".into(),
            body: body.into(),
            warning: None,
            images: vec![],
            incomplete: false,
        };
        let existing = get_reader_item_in_db(&conn, ID1).unwrap();
        let result =
            replace_reader_source_in_db(&mut conn, &existing, source("新正文"), Some(" 新简介 "))
                .unwrap();
        assert_eq!(
            (result.body.as_str(), result.summary.as_str()),
            ("新正文", "新简介")
        );
        assert_eq!(
            conn.query_row("SELECT tags FROM items WHERE id='00000000-0000-4000-8000-000000000001'", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "[\"原标签\"]"
        );
        for summary in [None, Some(""), Some("   ")] {
            let existing = get_reader_item_in_db(&conn, ID1).unwrap();
            let result = replace_reader_source_in_db(
                &mut conn,
                &existing,
                source("无 AI 或 AI 失败时获取的正文"),
                summary,
            )
            .unwrap();
            assert_eq!(result.summary, "新简介");
        }
        let existing = get_reader_item_in_db(&conn, ID1).unwrap();
        assert!(
            replace_reader_source_in_db(&mut conn, &existing, source(""), Some("不应写入"))
                .is_err()
        );
        assert_eq!(get_reader_item_in_db(&conn, ID1).unwrap().summary, "新简介");
        conn.execute("UPDATE items SET summary='并发修改的简介' WHERE id='00000000-0000-4000-8000-000000000001'", [])
            .unwrap();
        let result =
            replace_reader_source_in_db(&mut conn, &existing, source("最新正文"), Some("过时简介"))
                .unwrap();
        assert_eq!(result.summary, "并发修改的简介");
        assert_eq!(result.body, "最新正文");
    }

    #[test]
    fn detects_changes_from_another_database_connection() {
        let path = std::env::temp_dir().join(format!(
            "pagehub-watch-{}.sqlite3",
            uuid::Uuid::new_v4()
        ));
        let observer = super::Connection::open(&path).unwrap();
        observer
            .execute_batch("CREATE TABLE test (value TEXT)")
            .unwrap();
        let writer = super::Connection::open(&path).unwrap();
        let before = super::database_version(&observer).unwrap();
        writer
            .execute("INSERT INTO test VALUES ('saved')", [])
            .unwrap();
        assert_ne!(super::database_version(&observer).unwrap(), before);
        drop(writer);
        drop(observer);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn validates_ai_api_prefixes() {
        assert_eq!(
            super::normalize_ai_url(" https://example.com/v1/ ").unwrap(),
            "https://example.com/v1"
        );
        assert!(super::normalize_ai_url("https://user:pass@example.com/v1").is_err());
        assert!(super::normalize_ai_url("https://example.com/v1?token=secret").is_err());
    }

    #[test]
    fn local_ai_can_use_no_key_without_leaking_keys_between_services() {
        let local = "http://127.0.0.1:11434/v1";
        let remote = "https://example.com/v1";
        assert!(super::is_local_ai_url(local));
        assert!(super::is_local_ai_url("http://localhost:11434/v1"));
        assert!(super::is_local_ai_url("http://[::1]:11434/v1"));
        assert!(!super::is_local_ai_url("http://localhost.example.com/v1"));
        assert!(!super::is_local_ai_url("http://192.168.1.1:11434/v1"));
        assert_eq!(super::resolve_ai_key(local, "", "remote-secret", remote).unwrap(), "");
        assert_eq!(super::resolve_ai_key(remote, "", "remote-secret", remote).unwrap(), "remote-secret");
        assert!(super::resolve_ai_key("https://other.example/v1", "", "remote-secret", remote).is_err());
        assert_eq!(super::resolve_ai_key(local, "local-key", "remote-secret", remote).unwrap(), "local-key");
        assert!(super::resolve_ai_key(local, "invalid\nkey", "", remote).is_err());
        let local_settings = super::AiSettings { api_url: local.into(), model: "qwen3.5:0.8b".into(), model_configured: true, has_key: false, system_prompt: String::new(), default_system_prompt: String::new() };
        assert!(super::ai_is_configured(&local_settings));
        let unset = super::AiSettings { model_configured: false, ..local_settings };
        assert!(!super::ai_is_configured(&unset));
    }

    #[test]
    fn fetches_openai_compatible_models_from_configured_prefix() {
        tauri::async_runtime::block_on(async {
            use axum::{routing::get, Router};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let app = Router::new().route("/v1/models", get(|headers: axum::http::HeaderMap| async move {
                assert_eq!(headers.get("authorization").unwrap(), "Bearer test-key");
                axum::Json(serde_json::json!({"data":[{"id":"provider/model"},{"id":"model-a"},{"id":"model-a"}]}))
            }));
            let server = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            let result = super::fetch_ai_models(&format!("http://{address}/v1"), "test-key")
                .await
                .unwrap();
            assert_eq!(result, vec!["model-a", "provider/model"]);
            server.abort();
        });
    }

    #[test]
    fn fetches_local_models_without_authorization_header() {
        tauri::async_runtime::block_on(async {
            use axum::{routing::get, Router};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let app = Router::new().route("/v1/models", get(|headers: axum::http::HeaderMap| async move {
                assert!(!headers.contains_key("authorization"));
                axum::Json(serde_json::json!({"data":[{"id":"qwen3.5:0.8b"}]}))
            }));
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
            assert_eq!(super::fetch_ai_models(&format!("http://{address}/v1"), "").await.unwrap(), vec!["qwen3.5:0.8b"]);
            server.abort();
        });
    }

    #[test]
    fn export_backup_uses_date_and_avoids_existing_files() {
        let dir =
            std::env::temp_dir().join(format!("pagehub-name-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let first = super::export_backup_path(&dir, "20261130");
        assert_eq!(
            first.file_name().unwrap(),
            "pagehub-backup-20261130.zip"
        );
        std::fs::write(&first, b"existing").unwrap();
        let second = super::export_backup_path(&dir, "20261130");
        assert_eq!(
            second.file_name().unwrap(),
            "pagehub-backup-20261130-2.zip"
        );
        assert_eq!(std::fs::read(&first).unwrap(), b"existing");
        std::fs::remove_file(first).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn reads_custom_system_prompt_or_uses_default() {
        let conn = super::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)").unwrap();
        assert_eq!(super::read_ai_system_prompt(&conn).unwrap(), super::analysis::DEFAULT_AI_SYSTEM_PROMPT);
        conn.execute("INSERT INTO settings VALUES ('ai_system_prompt', ?1)", ["优先总结实践步骤"]).unwrap();
        assert_eq!(super::read_ai_system_prompt(&conn).unwrap(), "优先总结实践步骤");
        conn.execute("UPDATE settings SET value='' WHERE key='ai_system_prompt'", []).unwrap();
        assert_eq!(super::read_ai_system_prompt(&conn).unwrap(), super::analysis::DEFAULT_AI_SYSTEM_PROMPT);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn migrates_local_data_without_overwriting_existing_data() {
        let root =
            std::env::temp_dir().join(format!("pagehub-migration-{}", uuid::Uuid::new_v4()));
        let old = root.join("tech.sxyicheng.catchlinger");
        let recent = root.join("catchlinger");
        let new = root.join("tech.sxyicheng.pagehub").join("library");
        std::fs::create_dir_all(recent.join("assets")).unwrap();
        std::fs::write(recent.join("assets").join("example"), b"offline").unwrap();
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join(".env.local"), "test secret").unwrap();
        let db = super::Connection::open(old.join("previous.sqlite3")).unwrap();
        db.execute_batch("CREATE TABLE items (value TEXT); INSERT INTO items VALUES ('existing');")
            .unwrap();
        super::migrate_windows_library(&root, &new).unwrap();
        assert_eq!(std::fs::read(new.join("assets").join("example")).unwrap(), b"offline");
        assert_eq!(
            std::fs::read_to_string(new.join(".env.local")).unwrap(),
            "test secret"
        );
        let copied = super::Connection::open(new.join("pagehub.sqlite3")).unwrap();
        assert_eq!(
            copied
                .query_row("SELECT value FROM items", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "existing"
        );
        copied
            .execute("UPDATE items SET value = 'new'", [])
            .unwrap();
        super::migrate_windows_library(&root, &new).unwrap();
        assert_eq!(
            copied
                .query_row("SELECT value FROM items", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "new"
        );
        drop(copied);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }
    use super::*;

    #[test]
    fn collection_note_is_saved_with_new_item_and_not_with_duplicate() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        let item = || SaveItem {
            url: "https://example.com/".into(), title: "示例".into(), summary: String::new(),
            tags: vec![], body: None, source_note: None, images: None,
            source_incomplete: None, content_type: None,
        };
        assert!(save_item_in_db_with_note(&conn, item(), true, "  想法  ").unwrap());
        assert!(!save_item_in_db_with_note(&conn, item(), true, "重复笔记").unwrap());
        let notes: Vec<String> = conn.prepare("SELECT body FROM reader_notes").unwrap()
            .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(notes, vec!["想法"]);
    }

    #[test]
    fn local_agent_does_not_overwrite_existing_collection() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items (id,url,title,summary,tags,body,liked,archived) VALUES ('00000000-0000-4000-8000-000000000001','https://example.com/','原题','原摘要','[\"原标签\"]','手工正文',1,1)", []).unwrap();
        let incoming = SaveItem {
            url: "https://example.com/".into(),
            title: "新标题".into(),
            summary: "新摘要".into(),
            tags: vec!["新标签".into()],
            body: Some("新正文".into()),
            source_note: None,
            images: None,
            source_incomplete: Some(false),
            content_type: None,
        };
        assert!(!save_item_in_db_with_options(&conn, incoming, true).unwrap());
        let row: (String, String, String, String, bool, bool) = conn
            .query_row(
                "SELECT title,summary,tags,body,liked,archived FROM items WHERE id='00000000-0000-4000-8000-000000000001'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            row,
            (
                "原题".into(),
                "原摘要".into(),
                "[\"原标签\"]".into(),
                "手工正文".into(),
                true,
                true
            )
        );
    }

    #[test]
    fn edits_reader_body_without_losing_images_notes_or_concurrent_changes() {
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items (id, url, title, body) VALUES ('00000000-0000-4000-8000-000000000001', 'https://example.com', '标题', '旧正文 ![图](pic.png)')", []).unwrap();
        conn.execute(
            "INSERT INTO reader_notes (item_id, body) VALUES ('00000000-0000-4000-8000-000000000001', '笔记')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO image_refs (item_id, source, mime, hash,size) VALUES ('00000000-0000-4000-8000-000000000001', 'pic.png', 'image/png', lower(hex(zeroblob(32))), 2)", []).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let old = get_reader_item_in_db(&conn, ID1).unwrap();
        let body = "# 新正文\n![图](pic.png)";
        let prepared = tauri::async_runtime::block_on(image_archive::prepare_edit(Some(&old), body, dir.path())).unwrap();
        let updated = update_reader_body_in_db(&mut conn, &old, body, &prepared).unwrap();
        assert_eq!(updated.body, body);
        assert_eq!(updated.images.len(), 1);
        assert_eq!(list_notes_in_db(&conn, Some(ID1)).unwrap().len(), 1);
        let empty = image_archive::Prepared::default();
        assert!(update_reader_body_in_db(&mut conn, &old, "过期修改", &empty).is_err());
        assert_eq!(get_reader_item_in_db(&conn, ID1).unwrap().body, body);
        let cleared = update_reader_body_in_db(&mut conn, &updated, "", &empty).unwrap();
        assert!(cleared.body.is_empty() && cleared.images.is_empty());
        assert!(update_reader_body_in_db(&mut conn, &cleared, &"x".repeat(2 * 1024 * 1024 + 1), &empty).is_err());
        conn.execute("DELETE FROM items WHERE id='00000000-0000-4000-8000-000000000001'", []).unwrap();
        assert!(update_reader_body_in_db(&mut conn, &cleared, "文本", &empty).is_err());
    }

    #[test]
    fn browser_inspirations_and_shared_annotation_tags() {
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items(id,url,title,tags) VALUES('00000000-0000-4000-8000-000000000001','https://example.com/','文章','[\"共同\"]')", []).unwrap();
        save_browser_inspiration_in_db(&conn, "https://example.com/", "来源", "<script>文字</script>\n第二行").unwrap();
        save_browser_inspiration_in_db(&conn, "https://example.com/", "来源", "另一个选区").unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM items WHERE content_type='note' AND url IS NULL", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        let (id, body): (String, String) = conn.query_row("SELECT id,body FROM items WHERE body LIKE '%script%'", [], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert!(body.contains("&lt;script&gt;"));
        let clip = get_reader_item_in_db(&conn, &id).unwrap().inspiration.unwrap();
        assert_eq!(clip.preview, "<script>文字</script>\n第二行");
        assert_eq!(clip.url, "https://example.com/");
        let manual = format!("{}<!--pagehub:clip-->\n<blockquote>A &amp; B<br>文字</blockquote>", html_body::PREFIX);
        assert_eq!(parse_inspiration(&manual).unwrap().preview, "A & B\n文字");
        assert!(parse_inspiration("手写文章").is_none());
        assert!(parse_inspiration(&format!("{}<blockquote>引用</blockquote>", html_body::PREFIX)).is_none());
        let items = search::search(&conn, "", -1, 0, false).unwrap().items;
        assert_eq!(items.iter().filter(|item| item.inspiration.is_some()).count(), 2);
        assert!(parse_inspiration(&format!("{body}<p>补充</p>")).is_none());
        assert!(parse_inspiration(&body.replace("https://example.com/", "javascript:alert(1)")).is_none());
        assert!(body.contains("https://example.com/"));
        assert!(save_browser_inspiration_in_db(&conn, "javascript:alert(1)", "非法", "选择").is_err());
        let id = add_annotation_in_db(&conn, ID1, "", AnnotationAnchor { text: "引用".into(), start: 1, end: 3, element_index: None }).unwrap();
        set_note_tags_in_db(&conn, &id, ID1, vec!["共同".into(), "灵感独有".into()]).unwrap();
        assert!(list_desktop_tags_in_db(&conn).unwrap().contains(&"灵感独有".into()));
        rename_desktop_tag_in_db(&mut conn, "共同", "改名").unwrap();
        assert!(list_notes_in_db(&conn, Some(ID1)).unwrap()[0].tags.contains(&"改名".into()));
        delete_desktop_tag_in_db(&mut conn, "改名").unwrap();
        assert_eq!(list_notes_in_db(&conn, Some(ID1)).unwrap()[0].tags, vec!["灵感独有"]);
    }

    #[test]
    fn annotation_migration_order_edit_and_legacy_notes() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, url TEXT UNIQUE, title TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
            INSERT INTO items VALUES(1,'https://example.com','文章',CURRENT_TIMESTAMP);
            CREATE TABLE reader_notes (id INTEGER PRIMARY KEY, item_id INTEGER NOT NULL, body TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
            INSERT INTO reader_notes VALUES (1,1,'旧笔记',CURRENT_TIMESTAMP);").unwrap();
        initialize_database(&conn).unwrap();
        let article_id: String = conn.query_row("SELECT id FROM items", [], |r| r.get(0)).unwrap();
        for (text, start) in [("后", 20), ("前", 3)] {
            add_annotation_in_db(
                &conn,
                &article_id,
                text,
                AnnotationAnchor {
                    text: text.into(),
                    start,
                    end: start + 1,
                    element_index: None,
                },
            )
            .unwrap();
        }
        let notes = list_notes_in_db(&conn, Some(&article_id)).unwrap();
        assert_eq!(
            notes.iter().map(|n| n.body.as_str()).collect::<Vec<_>>(),
            ["前", "后", "旧笔记"]
        );
        edit_note_in_db(&conn, &notes[0].id, &article_id, "修改").unwrap();
        let updated = list_notes_in_db(&conn, Some(&article_id)).unwrap();
        assert_eq!(updated[0].body, "修改");
        assert!(!updated[0].updated_at.is_empty());
        assert_eq!(updated[0].anchor_text, "前");
        assert!(edit_note_in_db(&conn, &notes[0].id, ID2, "错误文章").is_err());
        edit_note_in_db(&conn, &notes[0].id, &article_id, "  ").unwrap();
        assert_eq!(list_notes_in_db(&conn, Some(&article_id)).unwrap()[0].body, "");
        assert!(edit_note_in_db(&conn, &notes[2].id, &article_id, "").is_err());
        add_annotation_in_db(
            &conn,
            &article_id,
            "",
            AnnotationAnchor {
                text: "引用".into(),
                start: 1,
                end: 3,
                element_index: None,
            },
        )
        .unwrap();
        let saved = list_notes_in_db(&conn, Some(&article_id)).unwrap();
        assert_eq!(saved[0].anchor_text, "引用");
        assert_eq!(saved[0].body, "");
        assert!(add_annotation_in_db(
            &conn,
            &article_id,
            "笔记",
            AnnotationAnchor {
                text: "".into(),
                start: 0,
                end: 0,
                element_index: None
            }
        )
        .is_err());
    }

    #[test]
    fn migrates_types_and_saves_multiple_editable_notes_without_urls() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, url TEXT NOT NULL UNIQUE, title TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP); INSERT INTO items(id,url,title) VALUES(7,'https://github.com/a/b','项目');").unwrap();
        initialize_database(&conn).unwrap();
        initialize_database(&conn).unwrap();
        for title in ["第一篇", "第二篇"] {
            create_note_article_in_db(
                &conn,
                NewNoteArticle {
                    title: title.into(),
                    summary: "简介".into(),
                    tags: vec!["学习".into()],
                    body: "# 独立正文\n内容".into(),
                },
            )
            .unwrap();
        }
        let all = search_items(&conn, "").unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(
            all.iter().find(|i| i.url == "https://github.com/a/b").unwrap().content_type,
            content_kind::ContentKind::GithubRepo
        );
        let note = all.iter().find(|i| i.title == "第一篇").unwrap();
        assert_eq!(note.content_type, content_kind::ContentKind::Note);
        assert_eq!(note.url, "");
        edit_item_in_db(
            &conn,
            EditItem {
                id: note.id.clone(),
                title: "改后".into(),
                summary: "".into(),
                tags: vec![],
                content_type: None,
                body: Some("更新后的正文".into()),
            },
        )
        .unwrap();
        assert_eq!(
            get_reader_item_in_db(&conn, &note.id).unwrap().body,
            "更新后的正文"
        );
        assert_eq!(search_items(&conn, "更新后的正文").unwrap().len(), 1);
        assert_eq!(
            conn.query_row("SELECT count(*) FROM items WHERE url IS NULL", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    #[test]
    fn upgrades_existing_items_without_losing_content() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, url TEXT NOT NULL UNIQUE, title TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, summary TEXT NOT NULL DEFAULT '', tags TEXT NOT NULL DEFAULT '[]', body TEXT NOT NULL DEFAULT ''); INSERT INTO items(url,title,body) VALUES ('https://example.com','标题','正文');").unwrap();
        initialize_database(&conn).unwrap();
        initialize_database(&conn).unwrap();
        let (title, body, liked, archived): (String, String, bool, bool) = conn
            .query_row(
                "SELECT title, body, liked, archived FROM items",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            (title.as_str(), body.as_str(), liked, archived),
            ("标题", "正文", false, false)
        );
    }

    #[test]
    fn search_matches_title_tags_and_body_including_archived() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute(
            "INSERT INTO items (url, title, tags, body, archived) VALUES (?1, ?2, ?3, ?4, 1)",
            params![
                "https://example.com",
                "Rust 入门",
                r#"["学习","数据库"]"#,
                "这篇正文包含百分号 100% 的测试"
            ],
        )
        .unwrap();
        for query in ["rust", "数据库", "正文", "100%", "https://example.com", "EXAMPLE.COM"] {
            let items = search_items(&conn, query).unwrap();
            assert_eq!(items.len(), 1, "query: {query}");
            assert!(items[0].archived);
        }
        assert!(search_items(&conn, "不存在").unwrap().is_empty());
        assert!(search_items(&conn, "_").unwrap().is_empty());
        assert!(search_items(&conn, "[").unwrap().is_empty());
        assert_eq!(search_items(&conn, " ").unwrap().len(), 1);
    }

    #[test]
    fn list_counts_notes_for_each_item() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items (id, url, title, archived) VALUES ('00000000-0000-4000-8000-000000000001', 'https://example.com', '有笔记', 1), ('00000000-0000-4000-8000-000000000002','https://example.org', '无笔记', 0)", []).unwrap();
        conn.execute(
            "INSERT INTO reader_notes (item_id, body) VALUES ('00000000-0000-4000-8000-000000000001', '一'), ('00000000-0000-4000-8000-000000000001','二')",
            [],
        )
        .unwrap();
        let items = search_items(&conn, "").unwrap();
        assert_eq!(
            items.iter().find(|item| item.id == ID1).unwrap().note_count,
            2
        );
        assert_eq!(
            items.iter().find(|item| item.id == ID2).unwrap().note_count,
            0
        );
    }

    #[test]
    fn custom_tags_persist_and_manual_assignment_preserves_item() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        create_custom_tag_in_db(&conn, "  Rust  ").unwrap();
        create_custom_tag_in_db(&conn, "rust").unwrap();
        let count: i64 = conn
            .query_row("SELECT count(*) FROM custom_tags", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
        assert!(create_custom_tag_in_db(&conn, " ").is_err());
        conn.execute("INSERT INTO items(id, url, title, body, archived) VALUES ('00000000-0000-4000-8000-000000000001', 'https://example.com', '标题', '正文', 1)", []).unwrap();
        set_item_tags_in_db(
            &conn,
            ID1,
            vec![
                " Rust ".into(),
                "rust".into(),
                "学习".into(),
                "技术".into(),
                "设计".into(),
            ],
        )
        .unwrap();
        let items = search_items(&conn, "学习").unwrap();
        assert_eq!(items[0].tags, vec!["Rust", "学习", "技术", "设计"]);
        assert!(items[0].archived);
        let available = list_desktop_tags_in_db(&conn).unwrap();
        assert_eq!(
            available
                .iter()
                .filter(|tag| tag.eq_ignore_ascii_case("rust"))
                .count(),
            1
        );
        assert!(available.contains(&"学习".to_string()));
        conn.execute("DELETE FROM items WHERE id = '00000000-0000-4000-8000-000000000001'", []).unwrap();
        assert!(list_desktop_tags_in_db(&conn)
            .unwrap()
            .contains(&"Rust".to_string()));
        assert!(set_item_tags_in_db(&conn, "missing", vec![]).is_err());
    }

    #[test]
    fn deleting_tag_removes_all_bindings_without_changing_other_content() {
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        create_custom_tag_in_db(&conn, "Rust").unwrap();
        conn.execute("INSERT INTO items (id, url, title, body, tags, archived) VALUES ('00000000-0000-4000-8000-000000000001', 'https://a.example', '标题', '正文', ?1, 1), ('00000000-0000-4000-8000-000000000002','https://b.example', '其他', '', ?2, 0)", params![r#"["Rust","学习"]"#, r#"["rust","工具"]"#]).unwrap();
        delete_desktop_tag_in_db(&mut conn, "RUST").unwrap();
        assert!(!list_desktop_tags_in_db(&conn)
            .unwrap()
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case("rust")));
        let item = search_items(&conn, "标题").unwrap().remove(0);
        assert_eq!(item.tags, vec!["学习"]);
        assert!(item.archived);
        let body: String = conn
            .query_row("SELECT body FROM items WHERE id = '00000000-0000-4000-8000-000000000001'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(body, "正文");
        assert_eq!(search_items(&conn, "工具").unwrap()[0].tags, vec!["工具"]);
    }

    #[test]
    fn deleting_tag_rolls_back_if_any_item_update_fails() {
        let mut conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        create_custom_tag_in_db(&conn, "测试").unwrap();
        conn.execute("INSERT INTO items (id, url, title, tags) VALUES ('00000000-0000-4000-8000-000000000001', 'https://a.example', '一', ?1), ('00000000-0000-4000-8000-000000000002','https://b.example', '二', ?1)", [r#"["测试"]"#]).unwrap();
        conn.execute_batch("CREATE TRIGGER block_update BEFORE UPDATE ON items WHEN OLD.id = '00000000-0000-4000-8000-000000000002' BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();
        assert!(delete_desktop_tag_in_db(&mut conn, "测试").is_err());
        assert_eq!(search_items(&conn, "测试").unwrap().len(), 2);
        assert!(list_desktop_tags_in_db(&conn)
            .unwrap()
            .contains(&"测试".to_string()));
    }

    #[test]
    fn saves_source_for_all_types_and_keeps_existing_item_state() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        for (url, expected_body) in [
            ("https://github.com/a/b", "正文"),
            ("https://www.youtube.com/watch?v=abc", "正文"),
            ("https://www.bilibili.com/video/BV123", "正文"),
            ("https://example.com/article", "正文"),
        ] {
            save_item_in_db(
                &conn,
                SaveItem {
                    url: url.into(),
                    title: "标题".into(),
                    summary: "摘要".into(),
                    tags: vec![],
                    body: Some("正文".into()),
                    source_note: None,
                    images: None,
                    source_incomplete: None,
                    content_type: None,
                },
            )
            .unwrap();
            let body: String = conn
                .query_row("SELECT body FROM items WHERE url = ?1", [url], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(body, expected_body, "{url}");
        }
        conn.execute("UPDATE items SET archived=1, liked=1, body='旧正文' WHERE url='https://github.com/a/b'", []).unwrap();
        save_item_in_db(
            &conn,
            SaveItem {
                url: "https://github.com/a/b".into(),
                title: "新标题".into(),
                summary: "".into(),
                tags: vec![],
                body: Some(String::new()),
                source_note: Some("未获取到 README".into()),
                images: None,
                source_incomplete: None,
                content_type: None,
            },
        )
        .unwrap();
        let (body, archived, liked): (String, bool, bool) = conn
            .query_row(
                "SELECT body, archived, liked FROM items WHERE url='https://github.com/a/b'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!((body.as_str(), archived, liked), ("旧正文", true, true));
        let note: String = conn
            .query_row(
                "SELECT source_note FROM items WHERE url='https://github.com/a/b'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(note.is_empty());
    }

    #[test]
    fn keeps_source_warning_with_fallback_and_clears_it_after_full_content() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        let item = |body: &str, note: Option<&str>| SaveItem {
            url: "https://github.com/a/b".into(),
            title: "项目".into(),
            summary: String::new(),
            tags: vec![],
            body: Some(body.into()),
            source_note: note.map(str::to_string),
            images: None,
            source_incomplete: None,
            content_type: None,
        };
        save_item_in_db(&conn, item("公开简介", Some("README 不可用"))).unwrap();
        let saved: (String, String) = conn
            .query_row("SELECT body, source_note FROM items", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(saved, ("公开简介".into(), "README 不可用".into()));
        save_item_in_db(&conn, item("# README", None)).unwrap();
        let saved: (String, String) = conn
            .query_row("SELECT body, source_note FROM items", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(saved, ("# README".into(), String::new()));
        save_item_in_db(&conn, item("不完整简介", Some("README 不可用"))).unwrap();
        let saved: (String, String) = conn
            .query_row("SELECT body, source_note FROM items", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(saved, ("# README".into(), String::new()));
        let mut complete = item("## 正文", Some("AI 格式校验失败，已保留本地转换结果"));
        complete.source_incomplete = Some(false);
        save_item_in_db(&conn, complete).unwrap();
        let body: String = conn
            .query_row("SELECT body FROM items", [], |row| row.get(0))
            .unwrap();
        assert_eq!(body, "## 正文");
    }

    #[test]
    fn repository_choice_restores_readme_or_keeps_link_only_mode() {
        use content_kind::ContentKind::{GithubRepo, ProjectReadme, Repo, Website};
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        for (url, body, expected) in [
            ("https://gitlab.com/a/b", "# README", ProjectReadme),
            ("https://github.com/a/b", "# README", GithubRepo),
            ("https://gitee.com/a/b", "", Repo),
        ] {
            let id: String = conn.query_row(
                "INSERT INTO items(url,title,body,content_type) VALUES(?1,'项目',?2,?3) RETURNING id",
                params![url, body, expected.as_str()],
                |row| row.get(0),
            ).unwrap();
            for kind in [Website, Repo] {
                edit_item_in_db(&conn, EditItem {
                    id: id.clone(),
                    title: "项目".into(),
                    summary: String::new(),
                    tags: vec![],
                    body: None,
                    content_type: Some(kind),
                }).unwrap();
            }
            let reader = get_reader_item_in_db(&conn, &id).unwrap();
            assert_eq!(reader.content_type, expected);
            assert_eq!(reader.body, body);
        }
    }

    #[test]
    fn edits_bookmark_type_without_replacing_body_or_notes() {
        use content_kind::ContentKind::{Article, Note, Website};
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute(
            "INSERT INTO items(id,url,title,body,content_type) VALUES
                (?1,'https://example.com/dashboard','管理页','原文','article'),
                (?2,NULL,'手写文章','手写正文','note')",
            params![ID1, ID2],
        ).unwrap();
        conn.execute("INSERT INTO reader_notes(item_id,body) VALUES(?1,'笔记')", [ID1]).unwrap();
        let edit = |id: &str, content_type| edit_item_in_db(&conn, EditItem {
            id: id.into(),
            title: "管理页".into(),
            summary: "简介".into(),
            tags: vec![],
            body: None,
            content_type,
        });

        edit(ID1, Some(Website)).unwrap();
        edit(ID1, None).unwrap();
        let list = search_items(&conn, "").unwrap();
        let bookmark = list.iter().find(|item| item.id == ID1).unwrap();
        assert_eq!(bookmark.content_type, Website);
        assert_eq!(bookmark.note_count, 1);
        assert_eq!(get_reader_item_in_db(&conn, ID1).unwrap().content_type, Website);

        edit(ID1, Some(Article)).unwrap();
        let reader = get_reader_item_in_db(&conn, ID1).unwrap();
        assert_eq!(reader.content_type, Article);
        assert_eq!(reader.body, "原文");
        assert_eq!(list_notes_in_db(&conn, Some(ID1)).unwrap()[0].body, "笔记");
        assert!(edit(ID1, Some(Note)).is_err());
        assert!(edit(ID2, Some(Website)).is_err());
        assert_eq!(get_reader_item_in_db(&conn, ID2).unwrap().title, "手写文章");
    }

    #[test]
    fn edits_metadata_without_replacing_original_or_reading_state() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items (id, url, title, summary, tags, body, source_note, archived, liked, created_at) VALUES ('00000000-0000-4000-8000-000000000001', 'https://example.com/a', '旧标题', '旧简介', '[]', '原文', '原来源提示', 1, 1, '2020-01-01')", []).unwrap();
        edit_item_in_db(
            &conn,
            EditItem {
                id: ID1.to_string(),
                title: " 新标题 ".into(),
                summary: " 新简介 ".into(),
                tags: vec!["Rust".into(), "rust".into(), "学习".into()],
                content_type: None,
                body: None,
            },
        )
        .unwrap();
        let row: (String, String, String, String, String, bool, bool, String) = conn.query_row(
            "SELECT title, summary, tags, body, source_note, archived, liked, created_at FROM items WHERE id = '00000000-0000-4000-8000-000000000001'", [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?)),
        ).unwrap();
        assert_eq!(
            row,
            (
                "新标题".into(),
                "新简介".into(),
                r#"["Rust","学习"]"#.into(),
                "原文".into(),
                "原来源提示".into(),
                true,
                true,
                "2020-01-01".into()
            )
        );
        assert!(edit_item_in_db(
            &conn,
            EditItem {
                id: ID1.to_string(),
                title: " ".into(),
                summary: "".into(),
                tags: vec![],
                content_type: None,
                body: None,
            }
        )
        .is_err());
        assert_eq!(get_reader_item_in_db(&conn, ID1).unwrap().title, "新标题");
    }

    #[test]
    fn empty_content_can_be_saved_and_read_without_network() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_database(&conn).unwrap();
        save_item_in_db(
            &conn,
            SaveItem {
                url: "https://example.com/empty".into(),
                title: "手工标题".into(),
                summary: "".into(),
                tags: vec![],
                body: None,
                source_note: None,
                images: None,
                source_incomplete: None,
                content_type: None,
            },
        )
        .unwrap();
        let item = get_reader_item_in_db(&conn, &only_article_id(&conn)).unwrap();
        assert_eq!(item.title, "手工标题");
        assert!(item.body.is_empty());
        assert!(get_reader_item_in_db(&conn, "missing").is_err());
    }

    fn only_article_id(db: &Connection) -> String {
        db.query_row("SELECT id FROM items", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn long_article_keeps_all_images_in_reader_and_export() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let conn = Connection::open(dir.join("db")).unwrap();
        initialize_database(&conn).unwrap();
        let mut body = String::from("正文\n\n");
        let mut images = Vec::new();
        for i in 0..61 {
            let source = format!("{i}.gif");
            body.push_str(&format!("![图](<{source}>)\n\n"));
            let mut bytes = b"GIF89a".to_vec();
            bytes.resize(if i < 3 { 3 * 1024 * 1024 } else { 16 }, i);
            images.push(assets::LocalImage {
                source,
                mime: "image/gif".into(),
                data: STANDARD.encode(bytes),
            });
        }
        assert_eq!(markdown::render(&body, &images).unwrap().matches("<img ").count(), 61);
        let item = SaveItem {
            url: "https://example.com/long".into(),
            title: "长文章".into(),
            summary: String::new(),
            tags: vec![],
            body: Some(body.clone()),
            source_note: None,
            images: Some(images),
            source_incomplete: None,
            content_type: None,
        };
        save_item_in_db(&conn, item).unwrap();
        let saved = get_reader_item_in_db(&conn, &only_article_id(&conn)).unwrap();
        assert_eq!(saved.body, body);
        assert_eq!(saved.images.len(), 61);
        let html = markdown::render_refs(&body, &saved.images).unwrap();
        assert_eq!(html.matches("pagehub-image:").count(), 61);
        drop(conn);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn video_cover_repair_preserves_metadata_and_respects_newer_covers() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Connection::open(dir.path().join("db")).unwrap();
        initialize_database(&conn).unwrap();
        let video = || SaveItem {
            url: "https://example.org/watch".into(), title: "视频".into(), summary: "手写简介".into(),
            tags: vec![], body: None, source_note: None, images: None,
            source_incomplete: None, content_type: Some(content_kind::ContentKind::Video),
        };
        save_item_in_db(&conn, video()).unwrap();
        let id = only_article_id(&conn);
        let old = get_reader_item_in_db(&conn, &id).unwrap();
        let cover = assets::LocalImage {
            source: "https://example.org/cover.png".into(),
            mime: "image/png".into(),
            data: "iVBORw0KGgo=".into(),
        };
        let saved = store_video_cover(&mut conn, &old, cover.clone()).unwrap();
        assert!(store_video_cover(&mut conn, &old, cover).is_err());
        save_item_in_db(&conn, video()).unwrap();
        let result = get_reader_item_in_db(&conn, &id).unwrap();
        assert_eq!(result.summary, "手写简介");
        assert_eq!(result.images, vec![saved]);
        assert!(result.images[0].cached(dir.path()).is_ok());
    }

    #[test]
    fn saves_images_atomically_with_their_markdown() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let conn = Connection::open(dir.join("db")).unwrap();
        initialize_database(&conn).unwrap();
        let image = assets::LocalImage {
            source: "pic.png".into(),
            mime: "image/png".into(),
            data: "iVBORw0KGgo=".into(),
        };
        let item = |body: &str, note: Option<&str>, images: Vec<assets::LocalImage>| SaveItem {
            url: "https://example.com/a".into(),
            title: "标题".into(),
            summary: "".into(),
            tags: vec![],
            body: Some(body.into()),
            source_note: note.map(str::to_string),
            images: Some(images),
            source_incomplete: None,
            content_type: None,
        };
        save_item_in_db(&conn, item("![图](pic.png)", None, vec![image.clone()])).unwrap();
        let saved = get_reader_item_in_db(&conn, &only_article_id(&conn)).unwrap();
        assert_eq!(saved.body, "![图](pic.png)");
        assert_eq!(saved.images.len(), 1);
        assert_eq!(STANDARD.encode(std::fs::read(dir.join("assets").join(&saved.images[0].hash[..2]).join(&saved.images[0].hash)).unwrap()), image.data);
        save_item_in_db(&conn, item("不完整", Some("部分图片失败"), vec![])).unwrap();
        let saved = get_reader_item_in_db(&conn, &only_article_id(&conn)).unwrap();
        assert_eq!(saved.body, "![图](pic.png)");
        assert_eq!(saved.images.len(), 1);
        let invalid = assets::LocalImage {
            source: "bad".into(),
            mime: "image/png".into(),
            data: "bm90LWltYWdl".into(),
        };
        assert!(save_item_in_db(&conn, item("新正文", None, vec![invalid])).is_err());
        assert_eq!(
            get_reader_item_in_db(&conn, &only_article_id(&conn)).unwrap().body,
            "![图](pic.png)"
        );
        save_item_in_db(&conn, item("新正文", None, vec![])).unwrap();
        assert!(get_reader_item_in_db(&conn, &only_article_id(&conn)).unwrap().images.is_empty());
        drop(conn);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
