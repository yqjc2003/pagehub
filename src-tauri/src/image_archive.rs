use crate::{
    assets, data_dir, database, get_reader_item_in_db,
    image_store::{self, ImageRef},
    markdown, ReaderItem,
};
use futures_util::{stream, StreamExt};
use rusqlite::Connection;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};

fn sources(body: &str, url: &str) -> Vec<String> {
    assets::image_sources(&markdown::reading_markdown(body, url))
}

pub(crate) fn missing_key(source: &str) -> String {
    format!("missing-{}", image_store::content_hash(source.as_bytes()))
}

#[derive(Serialize)]
pub(crate) struct Status {
    id: String,
    title: String,
    total: usize,
    saved: usize,
    // Multiple source URLs can share a file. Lazy cloud loads update all of them.
    pending_hashes: HashMap<String, usize>,
    failures: BTreeMap<String, usize>,
}

fn status(
    item: &ReaderItem,
    dir: &Path,
    verified: &mut HashMap<(String, usize, String), bool>,
) -> Status {
    let urls = sources(&item.body, &item.url);
    let mut result = Status {
        id: item.id.clone(),
        title: item.title.clone(),
        total: urls.len(),
        saved: 0,
        pending_hashes: HashMap::new(),
        failures: BTreeMap::new(),
    };
    let mut unindexed: HashSet<_> = urls.into_iter().collect();
    for image in item.images.iter().filter(|i| unindexed.remove(&i.source)) {
        let key = (image.hash.clone(), image.size, image.mime.clone());
        if *verified
            .entry(key)
            .or_insert_with(|| image.cached(dir).is_ok())
        {
            result.saved += 1;
        } else {
            *result.pending_hashes.entry(image.hash.clone()).or_default() += 1;
        }
    }
    for source in unindexed {
        result.pending_hashes.insert(missing_key(&source), 1);
    }
    result
}

fn scan(conn: &Connection, dir: &Path, id: Option<String>) -> Result<Vec<Status>, String> {
    let ids = match id {
        Some(ref id) => vec![id.clone()],
        None => {
            let mut stmt = conn
                .prepare("SELECT id FROM items WHERE body <> '' ORDER BY created_at DESC, id DESC")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<String>, _>>()
                .map_err(|e| e.to_string())?
        }
    };
    let mut verified = HashMap::new();
    let mut rows = Vec::new();
    for item_id in ids {
        let item = get_reader_item_in_db(conn, &item_id)?;
        if item.content_type.is_link_only() {
            continue;
        }
        let mut row = status(&item, dir, &mut verified);
        if id.is_some() || row.saved < row.total {
            if id.is_none() {
                row.pending_hashes.clear();
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

#[tauri::command]
pub(crate) async fn scan_image_archive(
    app: tauri::AppHandle,
    id: Option<String>,
) -> Result<Vec<Status>, String> {
    tauri::async_runtime::spawn_blocking(move || scan(&database(&app)?, &data_dir(&app)?, id))
        .await
        .map_err(|e| e.to_string())?
}

enum Mode {
    Edit,
    Repair,
}

#[derive(Default)]
pub(crate) struct Prepared {
    images: Vec<ImageRef>,
    failures: BTreeMap<String, usize>,
}

impl Prepared {
    fn failed(&mut self, reason: String, count: usize) {
        *self.failures.entry(reason).or_default() += count;
    }

    // Run inside the same transaction as the edit. A refresh or sync may have
    // replaced the article while downloads were pending.
    pub(crate) fn apply(
        &self,
        tx: &rusqlite::Transaction<'_>,
        old: &ReaderItem,
    ) -> Result<(), String> {
        let current = get_reader_item_in_db(tx, &old.id)?;
        if current.body != old.body
            || current.url != old.url
            || current.content_type != old.content_type
            || current.images != old.images
        {
            return Err("正文或图片已变更，请重新打开文章后再试。".into());
        }
        for image in &old.images {
            if !self.images.contains(image) {
                tx.execute(
                    "DELETE FROM image_refs WHERE item_id=?1 AND source=?2",
                    rusqlite::params![old.id, image.source],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        for image in &self.images {
            if !old.images.contains(image) {
                image_store::insert(tx, &old.id, image)?;
            }
        }
        Ok(())
    }

    pub(crate) fn insert(&self, tx: &Connection, id: &str) -> Result<(), String> {
        for image in &self.images {
            image_store::insert(tx, id, image)?;
        }
        Ok(())
    }
}

async fn restore<F, Fut>(image: &ImageRef, dir: &Path, fetch: &F) -> Result<(), String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<(String, Vec<u8>), String>>,
{
    if image.bytes(dir).await.is_ok() {
        return Ok(());
    }
    let (_, bytes) = fetch(image.source.clone()).await?;
    // A changed CDN response must never overwrite the original archived file.
    image.store(dir, &bytes).map_err(|e| {
        if e.starts_with("图片校验失败") {
            "原图已变化，无法恢复原版本".to_owned()
        } else {
            e
        }
    })
}

// A reader request names an image in the stored article, never a caller-supplied URL.
async fn fetch_one<F, Fut>(
    item: &ReaderItem,
    key: &str,
    dir: &Path,
    fetch: F,
) -> Result<ImageRef, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<(String, Vec<u8>), String>>,
{
    if item.content_type.is_link_only() {
        return Err("这条收藏没有可修复的正文。".into());
    }
    let urls = sources(&item.body, &item.url);
    let source = if key.starts_with("missing-") {
        urls.iter().find(|url| missing_key(url) == key)
    } else {
        item.images
            .iter()
            .find(|i| i.hash == key && urls.contains(&i.source))
            .map(|i| &i.source)
    }
    .ok_or("正文已不再引用这张图片")?;
    if let Some(image) = item.images.iter().find(|i| i.source == *source) {
        restore(image, dir, &fetch).await?;
        return Ok(image.clone());
    }
    check_capacity(&item.images, 0)?;
    let (mime, bytes) = fetch(source.clone()).await?;
    check_capacity(&item.images, bytes.len())?;
    image_store::save(dir, source.clone(), mime, &bytes)
}

fn check_capacity(images: &[ImageRef], added: usize) -> Result<(), String> {
    if images.len() >= assets::MAX_IMAGES {
        return Err(format!("超出每篇 {} 张上限", assets::MAX_IMAGES));
    }
    if images.iter().map(|i| i.size).sum::<usize>() + added > assets::MAX_TOTAL {
        return Err(format!("超出每篇 {} MiB 上限", assets::MAX_TOTAL >> 20));
    }
    Ok(())
}

// Other images may have finished concurrently. Merge just this reference
// and recheck the budget under the write lock, without touching the body.
fn commit_one(conn: &mut Connection, old: &ReaderItem, image: &ImageRef) -> Result<(), String> {
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let current = get_reader_item_in_db(&tx, &old.id)?;
    if current.body != old.body
        || current.url != old.url
        || current.content_type != old.content_type
    {
        return Err("正文已变更，请重新打开文章。".into());
    }
    if let Some(existing) = current.images.iter().find(|i| i.source == image.source) {
        if existing != image {
            return Err("图片已变更，请重新打开文章。".into());
        }
    } else {
        check_capacity(&current.images, image.size)?;
        image_store::insert(&tx, &old.id, image)?;
    }
    tx.commit().map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn repair_reader_image(
    app: tauri::AppHandle,
    id: String,
    key: String,
) -> Result<ImageRef, String> {
    let item = get_reader_item_in_db(&database(&app)?, &id)?;
    let url = item.url.as_str();
    let image = fetch_one(&item, &key, &data_dir(&app)?, |source| async move {
        assets::download_source(&source, url).await
    })
    .await?;
    commit_one(&mut database(&app)?, &item, &image)?;
    Ok(image)
}

pub(crate) async fn prepare_edit(
    old: Option<&ReaderItem>,
    body: &str,
    dir: &Path,
) -> Result<Prepared, String> {
    if body.len() > 2 * 1024 * 1024 {
        return Err("正文过长，不能超过 2 MiB".into());
    }
    Ok(prepare(old, body, dir, Mode::Edit).await)
}

async fn prepare(old: Option<&ReaderItem>, body: &str, dir: &Path, mode: Mode) -> Prepared {
    let url = old.map_or("", |item| item.url.as_str());
    prepare_with(old, body, dir, mode, |source| async move {
        assets::download_source(&source, url).await
    })
    .await
}

async fn prepare_with<F, Fut>(
    old: Option<&ReaderItem>,
    body: &str,
    dir: &Path,
    mode: Mode,
    fetch: F,
) -> Prepared
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<(String, Vec<u8>), String>>,
{
    let url = old.map_or("", |item| item.url.as_str());
    let urls = sources(body, url);
    let used: HashSet<_> = urls.iter().map(String::as_str).collect();
    let mut result = Prepared::default();
    if let Some(item) = old {
        result.images.extend(
            item.images
                .iter()
                .filter(|i| used.contains(i.source.as_str()))
                .cloned(),
        );
    }
    let mut skip: HashSet<_> = result.images.iter().map(|i| i.source.clone()).collect();
    if let Mode::Edit = mode {
        // A text-only edit should never contact all the old image hosts.
        if let Some(item) = old {
            skip.extend(sources(&item.body, url));
        }
    } else {
        let mut pending = Vec::new();
        for image in &result.images {
            pending.push(restore(image, dir, &fetch));
        }
        let mut restores = stream::iter(pending).buffer_unordered(4);
        while let Some(outcome) = restores.next().await {
            if let Err(reason) = outcome {
                *result.failures.entry(reason).or_default() += 1;
            }
        }
    }
    let available = assets::MAX_IMAGES.saturating_sub(result.images.len());
    let mut missing: Vec<_> = urls.into_iter().filter(|url| !skip.contains(url)).collect();
    if missing.len() > available {
        result.failed(
            format!("超出每篇 {} 张上限", assets::MAX_IMAGES),
            missing.len() - available,
        );
        missing.truncate(available);
    }
    let mut size: usize = result.images.iter().map(|i| i.size).sum();
    let mut requests = stream::iter(missing.into_iter().map(|source| {
        let response = fetch(source.clone());
        async move { (source, response.await) }
    }))
    .buffer_unordered(4);
    while let Some((source, response)) = requests.next().await {
        let saved = response.and_then(|(mime, bytes)| {
            if size + bytes.len() > assets::MAX_TOTAL {
                return Err(format!("超出每篇 {} MiB 上限", assets::MAX_TOTAL >> 20));
            }
            image_store::save(dir, source, mime, &bytes)
        });
        match saved {
            Ok(image) => {
                size += image.size;
                result.images.push(image);
            }
            Err(reason) => result.failed(reason, 1),
        }
    }
    result
}

#[tauri::command]
pub(crate) async fn repair_article_images(
    app: tauri::AppHandle,
    id: String,
) -> Result<Status, String> {
    let dir = data_dir(&app)?;
    let item = get_reader_item_in_db(&database(&app)?, &id)?;
    if item.content_type.is_link_only() {
        return Err("这条收藏没有可修复的正文。".into());
    }
    let prepared = prepare(Some(&item), &item.body, &dir, Mode::Repair).await;
    let mut conn = database(&app)?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    prepared.apply(&tx, &item)?;
    tx.commit().map_err(|e| e.to_string())?;
    let mut row = status(
        &get_reader_item_in_db(&conn, &id)?,
        &dir,
        &mut HashMap::new(),
    );
    row.failures = prepared.failures;
    Ok(row)
}

#[cfg(test)]
mod tests {
    use crate::identity::ID1;
    use super::*;
    use tauri::async_runtime::block_on;

    fn fixture(body: &str) -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let conn = Connection::open(dir.path().join("pagehub.sqlite3")).unwrap();
        crate::initialize_database(&conn).unwrap();
        conn.execute("INSERT INTO items(id,title,url,body,content_type,archived) VALUES('00000000-0000-4000-8000-000000000001','历史文章','https://example.org/a',?1,'article',1)", [body]).unwrap();
        (dir, conn)
    }

    #[test]
    fn edits_download_only_added_sources_and_repair_finds_old_gaps_without_warnings() {
        let (dir, mut conn) = fixture("![之前缺失](old.png) ![](removed.gif)");
        let removed = image_store::save(
            dir.path(),
            "removed.gif".into(),
            "image/gif".into(),
            b"GIF89a",
        )
        .unwrap();
        image_store::insert(&conn, crate::identity::ID1, &removed).unwrap();
        let item = get_reader_item_in_db(&conn, ID1).unwrap();
        let body =
            "![之前缺失](old.png) ![新增](new.png) ![](new.png) ![失败](bad.png) `![](code)`";
        let plan = block_on(prepare_with(
            Some(&item),
            body,
            dir.path(),
            Mode::Edit,
            |src| {
                std::future::ready(match src.as_str() {
                    "new.png" => Ok(("image/png".into(), b"\x89PNG\r\n\x1a\n".to_vec())),
                    "bad.png" => Err("图片请求失败".to_owned()),
                    _ => panic!("编辑时不应请求 {src}"),
                })
            },
        ));
        assert_eq!(plan.failures["图片请求失败"], 1);
        let saved = crate::update_reader_body_in_db(&mut conn, &item, body, &plan).unwrap();
        assert_eq!(saved.body, body);
        assert_eq!(saved.images.len(), 1);
        assert_eq!(saved.images[0].source, "new.png");
        assert!(removed.cached(dir.path()).is_ok());
        let rows = scan(&conn, dir.path(), None).unwrap();
        assert_eq!((rows.len(), rows[0].saved, rows[0].total), (1, 1, 3));
        let repaired = block_on(prepare_with(
            Some(&saved),
            body,
            dir.path(),
            Mode::Repair,
            |src| {
                assert!(matches!(src.as_str(), "old.png" | "bad.png"));
                std::future::ready(Ok(("image/gif".into(), b"GIF89a".to_vec())))
            },
        ));
        let tx = conn.transaction().unwrap();
        repaired.apply(&tx, &saved).unwrap();
        tx.commit().unwrap();
        let final_item = get_reader_item_in_db(&conn, ID1).unwrap();
        assert_eq!(final_item.body, body);
        assert_eq!(final_item.images.len(), 3);
        assert!(scan(&conn, dir.path(), None).unwrap().is_empty());
        assert_eq!(
            markdown::render_refs(body, &final_item.images)
                .unwrap()
                .matches("pagehub-image:")
                .count(),
            4
        );
    }

    #[test]
    fn old_badges_are_neither_displayed_nor_retried_or_counted() {
        let stars = "https://img.shields.io/github/stars/a/b";
        let body = format!(
            "![Stars]({stars}) ![CI](https://badgen.net/github/checks/a/b) ![示意图](chart.png)"
        );
        let (dir, conn) = fixture(&body);
        let cached =
            image_store::save(dir.path(), stars.into(), "image/gif".into(), b"GIF89a").unwrap();
        image_store::insert(&conn, crate::identity::ID1, &cached).unwrap();
        let item = get_reader_item_in_db(&conn, ID1).unwrap();
        let html = markdown::render_refs(&body, &item.images).unwrap();
        assert!(!html.contains(&cached.hash));
        assert_eq!(html.matches("pagehub-image:").count(), 1);
        let rows = scan(&conn, dir.path(), Some(ID1.to_owned())).unwrap();
        assert_eq!((rows[0].saved, rows[0].total), (0, 1));
        assert_eq!(rows[0].pending_hashes.len(), 1);
        let download = |src: String| {
            assert_eq!(src, "chart.png");
            std::future::ready(Ok(("image/gif".into(), b"GIF87a".to_vec())))
        };
        assert!(block_on(fetch_one(&item, &cached.hash, dir.path(), download)).is_err());
        for (old, mode) in [(None, Mode::Edit), (Some(&item), Mode::Repair)] {
            let plan = block_on(prepare_with(old, &body, dir.path(), mode, download));
            assert!(plan.failures.is_empty());
            assert_eq!(plan.images.len(), 1);
            assert_eq!(plan.images[0].source, "chart.png");
        }
        assert_eq!(get_reader_item_in_db(&conn, ID1).unwrap().body, body);
        assert!(cached.cached(dir.path()).is_ok());
    }

    #[test]
    fn verifies_html_files_and_ignores_video_covers_and_stale_mappings() {
        let (dir, conn) = fixture("<!--pagehub:html-->\n<img src=\"https://example.org/img?a=1&amp;b=2\"><img src=\"missing.gif\">");
        let image = image_store::save(
            dir.path(),
            "https://example.org/img?a=1&b=2".into(),
            "image/gif".into(),
            b"GIF89a",
        )
        .unwrap();
        image_store::insert(&conn, crate::identity::ID1, &image).unwrap();
        let mut stale = image.clone();
        stale.source = "old.gif".into();
        image_store::insert(&conn, crate::identity::ID1, &stale).unwrap();
        conn.execute("INSERT INTO items(id,title,body,content_type) VALUES('00000000-0000-4000-8000-000000000002','视频','![](cover)','video'), ('00000000-0000-4000-8000-000000000003','手写文章','![](https://example.org/i.jpg)','note')", []).unwrap();
        let rows = scan(&conn, dir.path(), None).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[1].id.as_str(), rows[1].total, rows[1].saved), (ID1, 2, 1));
        let file = dir
            .path()
            .join("assets")
            .join(&image.hash[..2])
            .join(&image.hash);
        std::fs::write(&file, b"GIF87a").unwrap();
        let rows = scan(&conn, dir.path(), Some(ID1.to_owned())).unwrap();
        assert_eq!(rows[0].saved, 0);
        assert_eq!(rows[0].pending_hashes[&image.hash], 1);
        let changed =
            |_: String| std::future::ready(Ok(("image/gif".to_owned(), b"GIF87a".to_vec())));
        assert!(block_on(restore(&image, dir.path(), &changed)).is_err());
        assert!(image.cached(dir.path()).is_err());
        std::fs::remove_file(file).unwrap();
        assert_eq!(scan(&conn, dir.path(), Some(ID1.to_owned())).unwrap()[0].saved, 0);
        let original =
            |_: String| std::future::ready(Ok(("image/gif".to_owned(), b"GIF89a".to_vec())));
        block_on(restore(&image, dir.path(), &original)).unwrap();
        assert_eq!(image.cached(dir.path()).unwrap(), b"GIF89a");
    }

    #[test]
    fn handwritten_html_adds_only_one_index_for_decoded_repeated_sources() {
        let (dir, mut conn) = fixture("");
        let body = "<!--pagehub:html-->\n<p><img src=\"https://example.org/p?a=1&amp;b=2\"><img src=\"https://example.org/p?a=1&amp;b=2\"></p>";
        let plan = block_on(prepare_with(None, body, dir.path(), Mode::Edit, |src| {
            assert_eq!(src, "https://example.org/p?a=1&b=2");
            std::future::ready(Ok(("image/gif".into(), b"GIF89a".to_vec())))
        }));
        let tx = conn.transaction().unwrap();
        let id = crate::create_note_article_in_db(
            &tx,
            crate::NewNoteArticle {
                title: "手写文章".into(),
                summary: String::new(),
                tags: vec![],
                body: body.into(),
            },
        )
        .unwrap();
        plan.insert(&tx, &id).unwrap();
        tx.commit().unwrap();
        let item = get_reader_item_in_db(&conn, &id).unwrap();
        assert_eq!(item.images.len(), 1);
        assert_eq!(
            markdown::render_refs(body, &item.images)
                .unwrap()
                .matches("pagehub-image:")
                .count(),
            2
        );
    }

    #[test]
    fn a_concurrent_image_change_cannot_be_overwritten_and_limits_include_kept_refs() {
        let (dir, mut conn) = fixture("![](existing.gif)");
        let mut image = image_store::save(
            dir.path(),
            "existing.gif".into(),
            "image/gif".into(),
            b"GIF89a",
        )
        .unwrap();
        image_store::insert(&conn, crate::identity::ID1, &image).unwrap();
        let old = get_reader_item_in_db(&conn, ID1).unwrap();
        let mut body = old.body.clone();
        for i in 0..assets::MAX_IMAGES {
            body.push_str(&format!(" ![]({i}.gif)"));
        }
        let plan = block_on(prepare_with(
            Some(&old),
            &body,
            dir.path(),
            Mode::Edit,
            |_| std::future::ready(Ok(("image/gif".into(), b"GIF89a".to_vec()))),
        ));
        assert_eq!(plan.images.len(), assets::MAX_IMAGES);
        assert_eq!(plan.failures.values().sum::<usize>(), 1);
        image.source = "sync.gif".into();
        image_store::insert(&conn, crate::identity::ID1, &image).unwrap();
        assert!(crate::update_reader_body_in_db(&mut conn, &old, &body, &plan).is_err());
        let current = get_reader_item_in_db(&conn, ID1).unwrap();
        assert_eq!(current.images.len(), 2);
        assert_eq!(current.body, old.body);
    }

    #[test]
    fn reader_keeps_clickable_positions_without_exposing_remote_sources_to_the_webview() {
        let key = missing_key("https://example.org/img?a=1&b=2");
        for input in [
            "[![示意图](https://example.org/img?a=1&b=2)](https://example.org/docs)\n\n![](https://example.org/img?a=1&b=2)",
            "<!--pagehub:html-->\n<p><img alt=\"示意图\" src=\"https://example.org/img?a=1&amp;b=2\"><img src=\"https://example.org/img?a=1&amp;b=2\"></p>",
        ] {
            let html = markdown::render_refs(input, &[]).unwrap();
            assert_eq!(html.matches(&format!("pagehub-image:{key}")).count(), 2, "{html}");
            assert!(html.contains("示意图"));
            assert!(!html.contains("example.org/img"));
            assert!(!markdown::render(input, &[]).unwrap().contains("pagehub-image:"));
        }
    }

    #[test]
    fn single_retries_merge_in_parallel_reject_unrelated_sources_and_preserve_edits() {
        let (dir, mut conn) = fixture("![](first.png) ![](second.png) ![](first.png)");
        let item = get_reader_item_in_db(&conn, ID1).unwrap();
        let pending = scan(&conn, dir.path(), Some(ID1.to_owned())).unwrap();
        assert_eq!(pending[0].pending_hashes.len(), 2);
        let download = |source: String| {
            let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
            data.extend_from_slice(source.as_bytes());
            std::future::ready(Ok(("image/png".to_owned(), data)))
        };
        assert!(block_on(fetch_one(
            &item,
            &missing_key("other.png"),
            dir.path(),
            download
        ))
        .is_err());
        let first = block_on(fetch_one(
            &item,
            &missing_key("first.png"),
            dir.path(),
            download,
        ))
        .unwrap();
        let second = block_on(fetch_one(
            &item,
            &missing_key("second.png"),
            dir.path(),
            download,
        ))
        .unwrap();
        commit_one(&mut conn, &item, &first).unwrap();
        commit_one(&mut conn, &item, &second).unwrap();
        commit_one(&mut conn, &item, &first).unwrap();
        let saved = get_reader_item_in_db(&conn, ID1).unwrap();
        assert_eq!(saved.body, item.body);
        assert_eq!(saved.images.len(), 2);
        assert!(scan(&conn, dir.path(), None).unwrap().is_empty());
        let path = dir
            .path()
            .join("assets")
            .join(&first.hash[..2])
            .join(&first.hash);
        std::fs::remove_file(path).unwrap();
        assert_eq!(
            block_on(fetch_one(&saved, &first.hash, dir.path(), download)).unwrap(),
            first
        );
        assert!(first.cached(dir.path()).is_ok());
        conn.execute("UPDATE items SET body='新正文' WHERE id='00000000-0000-4000-8000-000000000001'", [])
            .unwrap();
        assert!(commit_one(&mut conn, &item, &first).is_err());
        assert_eq!(get_reader_item_in_db(&conn, ID1).unwrap().body, "新正文");
    }

    #[test]
    fn rejects_local_and_unresolvable_note_sources_without_losing_the_body() {
        let (dir, mut conn) = fixture("");
        let old = get_reader_item_in_db(&conn, ID1).unwrap();
        let body = "![](file:///private.png) ![](http://127.0.0.1/image)";
        let plan = block_on(prepare_edit(Some(&old), body, dir.path())).unwrap();
        assert_eq!(plan.failures.values().sum::<usize>(), 2);
        let saved = crate::update_reader_body_in_db(&mut conn, &old, body, &plan).unwrap();
        assert_eq!(saved.body, body);
        assert!(saved.images.is_empty());
        assert!(block_on(assets::download_source("relative.png", "")).is_err());
    }
}
