//! Browser requests acknowledge a durable capture. Only one worker per library
//! processes the local queue, whether started by a native host or the desktop.
use crate::{analysis, browser_capture::Page, content_kind::ContentKind};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::fs::File;
use tauri::AppHandle;

pub fn enqueue(db: &Connection, raw_url: &str, mut page: Page) -> Result<Value, String> {
    let url = url::Url::parse(raw_url.trim()).map_err(|_| "请输入有效的 HTTP(S) 网址")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("仅支持 HTTP 或 HTTPS 网址".into());
    }
    if page.url != url.as_str() {
        return Err("页面地址已改变，请重新收录".into());
    }
    page.validate_size()?;
    page.title = page.title.trim().chars().take(500).collect();
    crate::validate_item_metadata(&page.title, "")?;
    let kind = if page.selected_element {
        ContentKind::Article
    } else {
        crate::content_kind::detect(&page.url)
    };
    let payload = serde_json::to_string(&page).map_err(|e| e.to_string())?;
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    let created = tx.execute(
        "INSERT INTO items(url,title,content_type) VALUES (?1,?2,?3) ON CONFLICT(url) DO NOTHING",
        params![page.url, page.title, kind.as_str()],
    ).map_err(|e| e.to_string())? == 1;
    let id: String = tx
        .query_row("SELECT id FROM items WHERE url=?1", [&page.url], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())?;
    if created {
        tx.execute(
            "INSERT INTO journal.capture_queue(item_id,page) VALUES (?1,?2)",
            params![id, payload],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(
        json!({"id":id, "url":page.url, "title":page.title, "status":if created { "created" } else { "exists" }}),
    )
}

pub fn pending(db: &Connection, id: Option<&str>) -> bool {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM journal.capture_queue WHERE ?1 IS NULL OR item_id=?1)",
        [id],
        |r| r.get(0),
    )
    .unwrap_or(false)
}

// File locks are released by the OS even when a browser terminates its native
// host. Never hold a database transaction while downloading images or using AI.
fn acquire(app: &AppHandle) -> Result<Option<File>, String> {
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(crate::data_dir(app)?.join("capture.lock"))
        .map_err(|e| e.to_string())?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub fn start(app: AppHandle) -> Option<tauri::async_runtime::JoinHandle<()>> {
    let lock = match acquire(&app) {
        Ok(lock) => lock?,
        Err(error) => {
            eprintln!("无法启动收录任务：{error}");
            return None;
        }
    };
    Some(tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = drain(&app, lock) {
            eprintln!("后台收录中断：{error}");
        }
    }))
}

fn drain(app: &AppHandle, mut lock: File) -> Result<(), String> {
    let db = crate::database(app)?;
    loop {
        let next = db
            .query_row(
                "SELECT q.item_id, q.page, i.url FROM journal.capture_queue q
             LEFT JOIN items i ON i.id=q.item_id AND i.body='' AND i.source_note=''
             ORDER BY q.rowid LIMIT 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((id, payload, url)) = next else {
            // An enqueue between the last SELECT and unlock may have seen us busy.
            drop(lock);
            if !pending(&db, None) {
                return Ok(());
            }
            let Some(next_lock) = acquire(app)? else {
                return Ok(());
            };
            lock = next_lock;
            continue;
        };
        let Some(url) = url else {
            db.execute("DELETE FROM journal.capture_queue WHERE item_id=?1", [&id])
                .map_err(|e| e.to_string())?;
            continue;
        };
        let Ok(page) = serde_json::from_str::<Page>(&payload) else {
            finish(&db, &id, &url, "", Err("页面数据无效".into()))?;
            continue;
        };
        if page.url != url {
            finish(&db, &id, &url, "", Err("页面地址已改变".into()))?;
            continue;
        }
        let title = page.title.clone();
        let result = tauri::async_runtime::block_on(async {
            let source = analysis::source_from_page(page).await?;
            crate::analyze_captured_source(app, &url, source).await
        });
        finish(&db, &id, &url, &title, result)?;
    }
}

fn finish(
    db: &Connection,
    id: &str,
    url: &str,
    title: &str,
    result: Result<analysis::Analysis, String>,
) -> Result<(), String> {
    let prepared = result.and_then(|mut data| {
        if data.body.len() > 2 * 1024 * 1024 {
            return Err("正文过长".into());
        }
        let images = crate::decode_images(std::mem::take(&mut data.images))?;
        Ok((data, images))
    });
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    if tx
        .execute("DELETE FROM journal.capture_queue WHERE item_id=?1", [id])
        .map_err(|e| e.to_string())?
        == 0
    {
        return Ok(());
    }
    match prepared {
        Ok((data, images)) => {
            let tags = serde_json::to_string(&data.tags).map_err(|e| e.to_string())?;
            // A manual edit or refresh during processing wins. Never insert on
            // completion: a re-capture of the same URL has a different UUID.
            let changed = tx
                .execute(
                    "UPDATE items SET body=?3, source_note=?4,
                    title=CASE WHEN title=?5 AND ?6<>'' THEN ?6 ELSE title END,
                    summary=CASE WHEN summary='' THEN ?7 ELSE summary END,
                    tags=CASE WHEN tags='[]' THEN ?8 ELSE tags END,
                    content_type=CASE WHEN content_type=?9 THEN ?10 ELSE content_type END
                 WHERE id=?1 AND url=?2 AND body='' AND source_note=''",
                    params![
                        id,
                        url,
                        data.body,
                        data.warning.unwrap_or_default(),
                        title,
                        data.title.trim(),
                        data.summary.trim(),
                        tags,
                        crate::content_kind::detect(url).as_str(),
                        data.content_type.as_str()
                    ],
                )
                .map_err(|e| e.to_string())?;
            if changed == 1 {
                crate::replace_images(&tx, id, &images, &data.body, url)?;
            }
        }
        Err(error) => {
            let warning = format!("无法处理网页：{error}。已保留链接，可点击“更新”重试。");
            tx.execute("UPDATE items SET source_note=?3 WHERE id=?1 AND url=?2 AND body='' AND source_note=''",
                params![id, url, warning]).map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://example.org/post";

    fn setup() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        crate::initialize_database(&db).unwrap();
        db.execute_batch(
            "ATTACH ':memory:' AS journal;
            CREATE TABLE journal.capture_queue(item_id TEXT PRIMARY KEY, page TEXT NOT NULL);",
        )
        .unwrap();
        db
    }

    fn page() -> Page {
        serde_json::from_value(json!({
            "url": URL, "title": "浏览器标题", "html": "<p>抓取正文</p>", "text": "", "metadata": ""
        }))
        .unwrap()
    }

    fn result() -> analysis::Analysis {
        analysis::Analysis {
            title: "正文标题".into(),
            summary: "简介".into(),
            tags: vec!["标签".into()],
            body: "整理正文".into(),
            deleted: false,
            content_type: ContentKind::Article,
            images: vec![],
            warning: None,
            source_incomplete: false,
        }
    }

    #[test]
    fn receipt_requires_valid_data_and_atomic_queue_write() {
        let db = setup();
        assert!(enqueue(&db, "file:///test", page()).is_err());
        assert!(enqueue(&db, "https://other.org/", page()).is_err());
        let mut huge = page();
        huge.html = "x".repeat(2 * 1024 * 1024 + 1);
        assert!(enqueue(&db, URL, huge).is_err());
        db.execute_batch("DROP TABLE journal.capture_queue")
            .unwrap();
        assert!(enqueue(&db, URL, page()).is_err());
        assert_eq!(
            db.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn edits_during_capture_win_over_background_analysis() {
        let db = setup();
        let receipt = enqueue(&db, URL, page()).unwrap();
        let id = receipt["id"].as_str().unwrap();
        assert!(
            crate::get_reader_item_in_db(&db, id)
                .unwrap()
                .capture_pending
        );
        db.execute(
            "UPDATE items SET title='手写',summary='手填',tags='[\"手动\"]',liked=1",
            [],
        )
        .unwrap();
        finish(&db, id, URL, "浏览器标题", Ok(result())).unwrap();
        let item = crate::get_reader_item_in_db(&db, id).unwrap();
        assert!(!item.capture_pending);
        assert_eq!(item.body, "整理正文");
        assert_eq!(item.title, "手写");
        assert_eq!(item.summary, "手填");
        assert_eq!(
            db.query_row("SELECT tags FROM items WHERE liked=1", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "[\"手动\"]"
        );
    }

    #[test]
    fn completion_cannot_resurrect_or_overwrite_a_recaptured_page() {
        let db = setup();
        let old = enqueue(&db, URL, page()).unwrap();
        db.execute("DELETE FROM items", []).unwrap();
        let new = enqueue(&db, URL, page()).unwrap();
        let id = new["id"].as_str().unwrap();
        finish(
            &db,
            old["id"].as_str().unwrap(),
            URL,
            "浏览器标题",
            Ok(result()),
        )
        .unwrap();
        assert!(pending(&db, Some(id)));
        db.execute("UPDATE items SET body='手动更新'", []).unwrap();
        finish(&db, id, URL, "浏览器标题", Ok(result())).unwrap();
        assert_eq!(
            crate::get_reader_item_in_db(&db, id).unwrap().body,
            "手动更新"
        );
        assert!(!pending(&db, None));
    }

    #[test]
    fn failed_extraction_keeps_the_browser_title_and_reports_a_retry() {
        let db = setup();
        let receipt = enqueue(&db, URL, page()).unwrap();
        let id = receipt["id"].as_str().unwrap();
        finish(&db, id, URL, "浏览器标题", Err("无法读取".into())).unwrap();
        let item = crate::get_reader_item_in_db(&db, id).unwrap();
        assert!(!item.capture_pending);
        assert_eq!(item.title, "浏览器标题");
        assert!(item.source_note.contains("重试"));
    }
}
