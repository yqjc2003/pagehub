use crate::search;
use rmcp::schemars;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Deserialize, schemars::JsonSchema)]
pub(super) struct Page {
    /// Number of records to return (default 10, max 50; annotations default 3, max 10).
    limit: Option<u32>,
    /// Number of records to skip, starting at zero.
    offset: Option<u32>,
}

impl Page {
    fn bounds(&self, default: u32, max: u32) -> (i64, i64) {
        (
            self.limit.unwrap_or(default).clamp(1, max).into(),
            self.offset.unwrap_or(0).into(),
        )
    }
}

// Fetch one extra row so the last full page never advertises a phantom page.
fn page<T: Serialize>(mut items: Vec<T>, limit: i64, offset: i64) -> Value {
    let next = (items.len() > limit as usize).then_some(offset + limit);
    items.truncate(limit as usize);
    json!({"items": items, "offset": offset, "next_offset": next})
}

#[derive(Deserialize, schemars::JsonSchema)]
pub(super) struct Listing {
    #[serde(flatten)]
    filters: search::Filters,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub(super) struct SearchQuery {
    /// Chinese queries are segmented automatically. Space-separated keywords must all match.
    pub query: Option<String>,
    /// Default article. Section and paragraph require body access and a query.
    #[serde(default)]
    pub scope: search::Scope,
    #[serde(flatten)]
    pub listing: Listing,
}

pub(super) fn list(
    db: &Connection,
    args: Listing,
    query: &str,
    excerpts: bool,
) -> Result<Value, String> {
    let (limit, offset) = args.page.bounds(10, 50);
    let mode = if excerpts {
        search::Excerpts::Markdown
    } else {
        search::Excerpts::None
    };
    let mut results = search::filtered(db, query, limit + 1, offset, mode, &args.filters)?;
    // Desktop inspiration previews contain the full selected passage.
    for item in &mut results.items {
        item.inspiration = None;
    }
    Ok(page(results.items, limit, offset))
}

pub(super) fn search(db: &Connection, args: SearchQuery, read_body: bool) -> Result<Value, String> {
    let query = args.query.as_deref().unwrap_or("");
    if matches!(args.scope, search::Scope::Article) {
        return list(db, args.listing, query, read_body);
    }
    if !read_body {
        return Err("请先在 MCP 设置中允许读取正文，再使用章节或段落检索".into());
    }
    let (limit, offset) = args.listing.page.bounds(10, 50);
    let hits = search::passages(
        db,
        query,
        args.scope,
        &args.listing.filters,
        limit + 1,
        offset,
    )?;
    Ok(page(hits, limit, offset))
}

#[derive(Deserialize, schemars::JsonSchema)]
pub(super) struct ByItem {
    /// PageHub item ID from pagehub_list, pagehub_search or pagehub_save.
    pub id: String,
    #[serde(flatten)]
    pub page: Page,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub(super) struct NoteSearch {
    /// Literal keywords to find in annotation text or the highlighted passage. Spaces mean AND.
    pub query: String,
    /// Restrict results to a single article if provided.
    pub item_id: Option<String>,
    #[serde(flatten)]
    pub page: Page,
}

fn require_item(db: &Connection, id: &str) -> Result<(), String> {
    db.query_row("SELECT 1 FROM items WHERE id=?1", [id], |_| Ok(()))
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "找不到这条收藏".into())
}

pub(super) fn notes(
    db: &Connection,
    id: Option<String>,
    query: Option<&str>,
    pagination: Page,
) -> Result<Value, String> {
    let (limit, offset) = pagination.bounds(3, 10);
    let terms: Vec<_> = query.unwrap_or("").split_whitespace().take(33).collect();
    if query.is_some()
        && (terms.is_empty() || terms.len() > 32 || query.unwrap_or("").chars().count() > 1024)
    {
        return Err("请提供 1 至 32 个批注关键词，最多 1024 个字符".into());
    }
    if let Some(id) = &id {
        require_item(db, id)?;
    }
    // Keep private annotations out of the shared full-text index and its cache.
    let mut stmt = db
        .prepare(
            "SELECT n.id, n.item_id, i.title, i.url, n.body, n.anchor_text, n.created_at,
                coalesce(nullif(n.updated_at, ''),n.created_at)
         FROM reader_notes n JOIN items i ON i.id=n.item_id
         WHERE (?1 IS NULL OR n.item_id=?1) AND NOT EXISTS (
             SELECT 1 FROM json_each(?2) t WHERE instr(lower(n.body),lower(t.value))=0
                AND instr(lower(n.anchor_text),lower(t.value))=0
         ) ORDER BY n.created_at DESC,n.id DESC LIMIT ?3 OFFSET ?4",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(
            params![id, json!(terms).to_string(), limit + 1, offset],
            |row| {
                Ok(json!({
                    "note_id": row.get::<_, String>(0)?, "item_id": row.get::<_, String>(1)?,
                    "title": row.get::<_, String>(2)?, "url": row.get::<_, Option<String>>(3)?,
                    "body": row.get::<_, String>(4)?, "anchor_text": row.get::<_, String>(5)?,
                    "created_at": row.get::<_, String>(6)?, "updated_at": row.get::<_, String>(7)?
                }))
            },
        )
        .map_err(|e| e.to_string())?;
    let items = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    Ok(page(items, limit, offset))
}

pub(super) fn related(db: &Connection, args: ByItem) -> Result<Value, String> {
    let (limit, offset) = args.page.bounds(10, 50);
    require_item(db, &args.id)?;
    let mut stmt = db
        .prepare(
            "WITH source AS MATERIALIZED (
            SELECT DISTINCT t.value COLLATE NOCASE AS tag FROM items i,
            json_each(CASE WHEN json_valid(i.tags) THEN i.tags ELSE '[]' END) t
            WHERE i.id=?1 AND t.type='text' AND trim(t.value)<>''
         )
         SELECT i.id,i.title,i.url,i.summary,json_group_array(DISTINCT s.tag)
         FROM items i JOIN json_each(CASE WHEN json_valid(i.tags) THEN i.tags ELSE '[]' END) t
         JOIN source s ON s.tag=t.value COLLATE NOCASE WHERE i.id<>?1
         GROUP BY i.id ORDER BY count(DISTINCT s.tag) DESC,i.created_at DESC,i.id DESC LIMIT ?2 OFFSET ?3",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![args.id, limit + 1, offset], |row| {
            let shared: Vec<String> =
                serde_json::from_str(row.get_ref(4)?.as_str()?).unwrap_or_default();
            Ok(json!({
                "id": row.get::<_, String>(0)?, "title": row.get::<_, String>(1)?,
                "url": row.get::<_, Option<String>>(2)?, "summary": row.get::<_, String>(3)?,
                "shared_tags": shared
            }))
        })
        .map_err(|e| e.to_string())?;
    let items = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    Ok(page(items, limit, offset))
}

#[cfg(test)]
mod tests {
    use crate::identity::{ID1, ID2, ID3, ID4};
    use super::*;

    fn library() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        crate::initialize_database(&db).unwrap();
        db.execute_batch(r#"
        INSERT INTO items(id,title,body,content_type,tags,liked,archived,created_at) VALUES
            ('00000000-0000-4000-8000-000000000001','第一篇','优化数据库的查询性能','article','["Rust","数据库"]',1,0,datetime('2026-12-01 00:05:00','utc')),
            ('00000000-0000-4000-8000-000000000002','第二篇','优化数据库的查询性能','note','["rust","数据库"]',1,1,datetime('2026-12-02 08:00:00','utc')),
            ('00000000-0000-4000-8000-000000000003','数据库性能优化','正文','article','["Rust"]',0,0,datetime('2026-12-03 01:00:00','utc')),
            ('00000000-0000-4000-8000-000000000004','链接','','video','[]',0,0,datetime('2026-12-04 09:00:00','utc'));
        INSERT INTO reader_notes(id,item_id,body,anchor_text) VALUES
            ('00000000-0000-4000-8000-000000000001','00000000-0000-4000-8000-000000000001','私人笔记','索引 Rust'),('00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000001','下次研究','数据库'),('00000000-0000-4000-8000-000000000003','00000000-0000-4000-8000-000000000002','私人笔记','Hello');"#).unwrap();
        db
    }

    fn parse<T: serde::de::DeserializeOwned>(value: Value) -> T {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn applies_filters_before_pagination_for_browse_and_search() {
        let db = library();
        for query in ["", "数据库性能优化"] {
            let result = list(
                &db,
                parse(json!({"tags":["RUST","数据库"], "limit":1})),
                query,
                true,
            )
            .unwrap();
            assert_eq!(result["items"][0]["id"], ID2);
            assert_eq!(result["next_offset"], 1);
            let last = list(
                &db,
                parse(json!({"tags":["RUST","数据库"],"offset":1,"limit":1})),
                query,
                true,
            )
            .unwrap();
            assert_eq!(last["items"][0]["id"], ID1);
            assert_eq!(last["next_offset"], Value::Null);
            let only = list(
                &db,
                parse(json!({"date_from":"2026-12-01","date_to":"2026-12-01",
                "content_type":"article","liked":true,"archived":false,"has_notes":true})),
                query,
                true,
            )
            .unwrap();
            assert_eq!(only["items"].as_array().unwrap().len(), 1);
            assert_eq!(only["items"][0]["id"], ID1);
        }
        let hit = list(
            &db,
            parse(json!({"tags":["Rust"],"liked":false,"has_notes":false})),
            "",
            false,
        )
        .unwrap();
        assert_eq!(hit["items"][0]["id"], ID3);
        assert_eq!(
            list(&db, parse(json!({"tags":["Rus"]})), "", false).unwrap()["items"],
            json!([])
        );
        for invalid in [
            json!({"date_from":"2026-02-30"}),
            json!({"date_to":"2026-01-10","date_from":"2026-01-11"}),
            json!({"content_type":"bad"}),
            json!({"tags":[" "]}),
        ] {
            assert!(list(&db, parse(invalid), "", false).is_err());
        }
    }

    #[test]
    fn annotations_are_separate_from_articles_and_search_matches_both_fields() {
        let db = library();
        let hit = notes(&db, None, Some("私人 rust"), parse(json!({}))).unwrap();
        assert_eq!(hit["items"][0]["item_id"], ID1);
        assert_eq!(hit["items"][0]["anchor_text"], "索引 Rust");
        assert_eq!(hit["items"].as_array().unwrap().len(), 1);
        let recent = notes(&db, Some(ID1.into()), None, parse(json!({"limit":1}))).unwrap();
        assert_eq!(recent["items"][0]["body"], "下次研究");
        assert_eq!(recent["next_offset"], 1);
        assert!(notes(&db, None, Some(" "), parse(json!({}))).is_err());
        assert!(notes(&db, Some("missing".into()), None, parse(json!({}))).is_err());
        assert_eq!(
            list(&db, parse(json!({})), "私人笔记", true).unwrap()["items"],
            json!([])
        );
    }

    #[test]
    fn related_excludes_source_and_orders_by_distinct_shared_tags() {
        let db = library();
        let hit = related(&db, parse(json!({"id":ID1}))).unwrap();
        assert_eq!(hit["items"].as_array().unwrap().len(), 2);
        assert_eq!(hit["items"][0]["id"], ID2);
        assert_eq!(hit["items"][0]["shared_tags"].as_array().unwrap().len(), 2);
        assert_eq!(hit["items"][1]["id"], ID3);
        assert_eq!(
            related(&db, parse(json!({"id":ID4}))).unwrap()["items"],
            json!([])
        );
        assert!(related(&db, parse(json!({"id":"missing"}))).is_err());
        assert_eq!(
            stats(&db).unwrap(),
            json!({"total":4,"liked":2,"archived":1,"handwritten":1,"annotations":3,"tags":2})
        );
    }
}

pub(super) fn stats(db: &Connection) -> Result<Value, String> {
    let tag_count = crate::list_desktop_tags_in_db(db)?.len();
    db.query_row(
        "SELECT count(*),count(*) FILTER (WHERE liked),count(*) FILTER (WHERE archived),
            count(*) FILTER (WHERE content_type='note'),(SELECT count(*) FROM reader_notes)
         FROM items",
        [],
        |row| {
            Ok(json!({
               "total":row.get::<_, i64>(0)?, "liked":row.get::<_, i64>(1)?,
               "archived":row.get::<_, i64>(2)?, "handwritten":row.get::<_, i64>(3)?,
               "annotations":row.get::<_, i64>(4)?, "tags":tag_count
            }))
        },
    )
    .map_err(|e| e.to_string())
}
