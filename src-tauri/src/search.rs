//! The FTS index is a local cache. Only small change markers live in the library.
use crate::{content_kind::ContentKind, Item};
use jieba_rs::Jieba;
use rusqlite::{params, Connection, Result};
use std::{fmt::Write, path::Path, sync::LazyLock};

static JIEBA: LazyLock<Jieba> = LazyLock::new(Jieba::new);

fn han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{20000}'..='\u{323af}')
}

pub(super) fn initialize_revisions(db: &Connection) -> Result<()> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='search_revisions')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    // Random revisions survive restores and distinguish reused IDs and divergent libraries.
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS search_revisions(id TEXT PRIMARY KEY, rev BLOB NOT NULL) WITHOUT ROWID;
         INSERT OR IGNORE INTO search_revisions SELECT id, randomblob(16) FROM items;
         CREATE TRIGGER IF NOT EXISTS search_insert AFTER INSERT ON items BEGIN
            INSERT OR REPLACE INTO search_revisions VALUES(new.id, randomblob(16));
         END;
         CREATE TRIGGER IF NOT EXISTS search_update AFTER UPDATE OF title,tags,summary,url,body ON items BEGIN
            UPDATE search_revisions SET rev=randomblob(16) WHERE id=new.id;
         END;
         CREATE TRIGGER IF NOT EXISTS search_delete AFTER DELETE ON items BEGIN
            DELETE FROM search_revisions WHERE id=old.id;
         END;"
    )?;
    tx.commit()
}

// ASCII tokenizer keeps UTF-8 intact. One token per character preserves substring
// searches (including English and URLs). Encode separators so "知，识" != "知识".
fn literal_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for c in text.chars() {
        if c.is_ascii() && !c.is_ascii_alphanumeric() {
            write!(out, "p{:x}", c as u8).unwrap();
        } else {
            out.push(c.to_ascii_lowercase());
        }
        out.push(' ');
    }
    out
}

// Keep the positional character stream intact. Multi-character words occupy a
// separate token namespace in the same column, so field weights apply to both.
fn tokens(text: &str) -> String {
    let mut out = literal_tokens(text);
    for run in text.split(|c| !han(c)).filter(|s| s.len() >= 6) {
        for token in JIEBA.cut(run, false) {
            if token.end - token.start > 1 {
                out.push('w');
                out.push_str(token.word);
                out.push(' ');
            }
        }
    }
    out
}

#[derive(Default)]
struct Query {
    groups: Vec<std::ops::Range<usize>>,
    expression: String,
    highlights: Vec<String>,
}

impl Query {
    fn parse(text: &str) -> std::result::Result<Self, String> {
        let terms: Vec<_> = text.split_whitespace().take(33).collect();
        if terms.len() > 32 || text.chars().count() > 1024 {
            return Err("搜索最多支持 32 个关键词、1024 个字符".into());
        }
        let mut query = Self::default();
        for term in terms {
            let start = query.highlights.len();
            if !query.expression.is_empty() {
                query.expression.push_str(" AND ");
            }
            query.highlights.push(term.to_ascii_lowercase());
            let literal = format!("\"{}\"", literal_tokens(term));
            // Only expand unambiguous Chinese terms. Keep URLs, code, unknown
            // names and fragments exact instead of matching scattered characters.
            if term.chars().all(han) && term.chars().count() > 1 {
                let words = JIEBA.cut(term, false);
                if (1..=16).contains(&words.len()) && words.iter().all(|w| w.end - w.start > 1) {
                    let parts = words
                        .iter()
                        .map(|w| format!("\"w{}\"", w.word))
                        .collect::<Vec<_>>()
                        .join(" AND ");
                    if words.len() > 1 {
                        query
                            .highlights
                            .extend(words.iter().map(|w| w.word.to_owned()));
                        // Don't combine two unrelated tags into one Chinese phrase.
                        write!(
                            query.expression,
                            "({literal} OR {{title summary body}} : ({parts}))"
                        )
                        .unwrap();
                    } else {
                        write!(query.expression, "({literal} OR {parts})").unwrap();
                    }
                    query.groups.push(start..query.highlights.len());
                    continue;
                }
            }
            query.expression.push_str(&literal);
            query.groups.push(start..query.highlights.len());
        }
        Ok(query)
    }
}

#[derive(serde::Serialize)]
pub(super) struct Results {
    pub items: Vec<Item>,
    highlights: Vec<String>,
}

fn refresh_index(db: &Connection) -> Result<()> {
    // Take the cache write lock before reading the library, also across stdio processes.
    db.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS cache.docs USING fts5(
             title, tags, summary, url, body, tokenize='ascii', content='', contentless_delete=1
         );",
    )?;
    // FTS5 requires integer rowids. These are private to the disposable index.
    // Version 4 rebuilds the cache using article UUIDs.
    if db.query_row("PRAGMA cache.user_version", [], |row| row.get::<_, i64>(0))? < 4 {
        db.execute_batch(
            "INSERT INTO cache.docs(docs) VALUES('delete-all');
            DROP TABLE IF EXISTS cache.versions;
            CREATE TABLE cache.versions(id TEXT PRIMARY KEY, rev BLOB NOT NULL);
            PRAGMA cache.user_version=4;",
        )?;
    }
    db.execute_batch(
        "DELETE FROM cache.docs WHERE rowid IN (
             SELECT v.rowid FROM cache.versions v LEFT JOIN main.search_revisions r ON r.id=v.id
             WHERE r.rev IS NOT v.rev
         );
         DELETE FROM cache.versions WHERE NOT EXISTS (
             SELECT 1 FROM main.search_revisions r WHERE r.id=versions.id AND r.rev=versions.rev
         );",
    )?;
    let mut changed = db.prepare(
        "INSERT INTO cache.versions(id,rev)
         SELECT r.id,r.rev FROM main.search_revisions r LEFT JOIN cache.versions v ON v.id=r.id
         WHERE v.id IS NULL RETURNING rowid,id",
    )?;
    let mut fetch = db.prepare("SELECT title,tags,summary,coalesce(url,''),body FROM main.items WHERE id=?1")?;
    let mut insert = db.prepare("INSERT INTO cache.docs(rowid,title,tags,summary,url,body) VALUES(?,?,?,?,?,?)")?;
    let mut rows = changed.query([])?;
    while let Some(entry) = rows.next()? {
        let slot: i64 = entry.get(0)?;
        fetch.query_row([entry.get_ref(1)?.as_str()?], |row| {
            let tags: Vec<String> = serde_json::from_str(row.get_ref(1)?.as_str()?).unwrap_or_default();
            insert.execute(params![
                slot,
                tokens(row.get_ref(0)?.as_str()?),
                tokens(&tags.join(" ")),
                tokens(row.get_ref(2)?.as_str()?),
                tokens(row.get_ref(3)?.as_str()?),
                tokens(&crate::knowledge::index_text(row.get_ref(4)?.as_str()?, row.get_ref(3)?.as_str()?))
            ])?;
            Ok(())
        })?;
    }
    Ok(())
}

fn snippet(body: &str, terms: &[String]) -> Option<(String, usize)> {
    let lower = body.to_ascii_lowercase();
    let pos = terms.iter().filter_map(|term| lower.find(term)).min()?;
    let offset = body[..pos].chars().count().saturating_sub(20);
    let mut chars = body.chars().skip(offset);
    let mut text: String = chars.by_ref().take(200).collect();
    if offset > 0 {
        text.insert(0, '…');
    }
    if chars.next().is_some() {
        text.push('…');
    }
    Some((text, offset))
}

const FIELDS: &str = "i.id, coalesce(i.url,''), i.title, i.created_at, i.summary, i.tags,
    i.liked, i.archived, (SELECT count(*) FROM reader_notes WHERE item_id=i.id), i.content_type";

#[derive(Default, serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(super) struct Filters {
    /// Restrict results to a single saved item.
    item_id: Option<String>,
    /// Exact tag names. Every listed tag must be present.
    tags: Option<Vec<String>>,
    /// Filter by favourite status. Omit to include both.
    liked: Option<bool>,
    /// Filter by archive status. Omit to include both.
    archived: Option<bool>,
    /// Filter by presence of reading annotations, independent of handwritten articles.
    has_notes: Option<bool>,
    /// article, website (includes profile), video, repo (includes github_repo and project_readme), or note. Source subtypes can also be queried directly.
    content_type: Option<String>,
    /// Inclusive collection date in the desktop's local time (YYYY-MM-DD).
    date_from: Option<String>,
    /// Inclusive collection date in the desktop's local time (YYYY-MM-DD).
    date_to: Option<String>,
}

#[derive(Default)]
struct Conditions {
    sql: String,
    values: Vec<rusqlite::types::Value>,
}

impl Filters {
    fn conditions(&self) -> std::result::Result<Conditions, String> {
        let mut result = Conditions::default();
        // Parameters 1-3 are reserved for pagination and the FTS expression.
        let mut bind = |predicate: &str, value: rusqlite::types::Value| {
            result.values.push(value);
            result.sql.push_str(" AND ");
            result
                .sql
                .push_str(&predicate.replace('?', &format!("?{}", result.values.len() + 3)));
        };
        if let Some(id) = &self.item_id {
            bind("i.id = ?", id.clone().into());
        }
        if let Some(tags) = &self.tags {
            if tags.len() > 32 || tags.iter().any(|tag| tag.trim().is_empty()) {
                return Err("标签不能为空，最多指定 32 个标签".into());
            }
            for tag in tags {
                bind("EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(i.tags) THEN i.tags ELSE '[]' END) t WHERE t.value = ? COLLATE NOCASE)", tag.trim().to_owned().into());
            }
        }
        if let Some(liked) = self.liked {
            bind("i.liked = ?", liked.into());
        }
        if let Some(archived) = self.archived {
            bind("i.archived = ?", archived.into());
        }
        if let Some(has_notes) = self.has_notes {
            bind(
                "EXISTS (SELECT 1 FROM reader_notes n WHERE n.item_id=i.id) = ?",
                has_notes.into(),
            );
        }
        if let Some(kind) = &self.content_type {
            match kind.as_str() {
                "repo" => bind(
                    "i.content_type IN (?, 'github_repo', 'project_readme')",
                    kind.clone().into(),
                ),
                "website" => bind("i.content_type IN (?, 'profile')", kind.clone().into()),
                "article" | "note" | "video" | "github_repo" | "project_readme"
                | "profile" => bind("i.content_type = ?", kind.clone().into()),
                _ => return Err("不支持的 content_type".into()),
            }
        }
        for (date, predicate) in [
            (&self.date_from, "date(i.created_at,'localtime') >= ?"),
            (&self.date_to, "date(i.created_at,'localtime') <= ?"),
        ] {
            if let Some(date) = date {
                if date.len() != 10 || chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_err()
                {
                    return Err("日期请使用有效的 YYYY-MM-DD 格式".into());
                }
                bind(predicate, date.clone().into());
            }
        }
        if self.date_to.is_some() && self.date_from > self.date_to {
            return Err("开始日期不能晚于结束日期".into());
        }
        Ok(result)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Excerpts {
    None,
    Reader,
    Markdown,
}

fn collect(
    db: &Connection,
    query: &Query,
    filters: &Conditions,
    limit: i64,
    offset: i64,
    excerpts: Excerpts,
) -> Result<Vec<Item>> {
    let conditions = &filters.sql;
    let sql = if query.expression.is_empty() {
        format!("SELECT {FIELDS} FROM items i WHERE 1 {conditions} ORDER BY i.created_at DESC, i.id DESC LIMIT ?1 OFFSET ?2")
    } else {
        // Limit before fetching bodies. FTS5 returns more relevant matches first in ascending order.
        format!(
            "WITH hits AS MATERIALIZED (
            SELECT i.id, bm25(docs, 10.0, 6.0, 3.0, 2.0, 1.0) AS score FROM cache.docs
            JOIN cache.versions v ON v.rowid=docs.rowid JOIN items i ON i.id=v.id
            WHERE docs MATCH ?3 {conditions} ORDER BY score, i.created_at DESC, i.id DESC LIMIT ?1 OFFSET ?2
        ) SELECT {FIELDS} FROM hits JOIN items i ON i.id=hits.id ORDER BY hits.score, i.created_at DESC, i.id DESC"
        )
    };
    let mut stmt = db.prepare(&sql)?;
    stmt.raw_bind_parameter(1, limit)?;
    stmt.raw_bind_parameter(2, offset)?;
    if !query.expression.is_empty() {
        stmt.raw_bind_parameter(3, &query.expression)?;
    }
    for (index, value) in filters.values.iter().enumerate() {
        stmt.raw_bind_parameter(index + 4, value)?;
    }
    let mut rows = stmt.raw_query();
    // Avoid copying whole Markdown documents into the ORDER BY temporary table.
    let mut body = db.prepare("SELECT body FROM items WHERE id=?1")?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let url = row.get::<_, String>(1)?;
        let content_type = ContentKind::from_stored(row.get_ref(9)?.as_str()?, &url);
        let (excerpt, inspiration) =
            if excerpts != Excerpts::None || content_type == ContentKind::Note {
                body.query_row([&id], |r| {
                    let source = r.get_ref(0)?.as_str()?;
                    let excerpt = match excerpts {
                        Excerpts::None => None,
                        Excerpts::Reader => {
                            snippet(&crate::html_body::plain(source), &query.highlights)
                        }
                        Excerpts::Markdown => crate::export::as_markdown(source, &url)
                            .ok()
                            .and_then(|md| crate::knowledge::excerpt(&md, &query.highlights)),
                    };
                    let inspiration = if content_type == ContentKind::Note {
                        crate::parse_inspiration(source)
                    } else {
                        None
                    };
                    Ok((excerpt, inspiration))
                })?
            } else {
                (None, None)
            };
        items.push(Item {
            id,
            content_type,
            inspiration,
            url,
            title: row.get(2)?,
            created_at: row.get(3)?,
            summary: row.get(4)?,
            tags: serde_json::from_str(row.get_ref(5)?.as_str()?).unwrap_or_default(),
            liked: row.get(6)?,
            archived: row.get(7)?,
            note_count: row.get(8)?,
            snippet_offset: excerpt.as_ref().map(|(_, start)| *start),
            snippet: excerpt.map(|(text, _)| text),
        });
    }
    Ok(items)
}

pub(super) fn search(
    db: &Connection,
    query: &str,
    limit: i64,
    offset: i64,
    excerpts: bool,
) -> std::result::Result<Results, String> {
    filtered(
        db,
        query,
        limit,
        offset,
        if excerpts {
            Excerpts::Reader
        } else {
            Excerpts::None
        },
        &Filters::default(),
    )
}

pub(super) fn filtered(
    db: &Connection,
    query: &str,
    limit: i64,
    offset: i64,
    excerpts: Excerpts,
    filters: &Filters,
) -> std::result::Result<Results, String> {
    let filters = filters.conditions()?;
    let query = Query::parse(query)?;
    if query.expression.is_empty() {
        let items = collect(db, &query, &filters, limit, offset, Excerpts::None)
            .map_err(|e| e.to_string())?;
        return Ok(Results {
            items,
            highlights: Vec::new(),
        });
    }
    let items = with_index(db, |tx| {
        collect(tx, &query, &filters, limit, offset, excerpts)
    })?;
    Ok(Results {
        items,
        highlights: query.highlights,
    })
}

fn with_index<T>(
    db: &Connection,
    read: impl Fn(&Connection) -> Result<T>,
) -> std::result::Result<T, String> {
    let run = |path: &str| -> Result<T> {
        db.execute("ATTACH DATABASE ?1 AS cache", [path])?;
        let result = (|| {
            let tx = db.unchecked_transaction()?;
            refresh_index(&tx)?;
            let results = read(&tx)?;
            tx.commit()?;
            Ok(results)
        })();
        db.execute_batch("DETACH DATABASE cache")?;
        result
    };
    if let Some(dir) = db
        .path()
        .filter(|p| !p.is_empty())
        .and_then(|p| Path::new(p).parent())
    {
        let cache = dir.join("indexes");
        if std::fs::create_dir_all(&cache).is_ok() {
            if let Ok(results) = run(&cache.join("fulltext-v1.db").to_string_lossy()) {
                return Ok(results);
            }
        }
    }
    // A damaged or unwritable cache must never make the user's library unsearchable.
    run(":memory:").map_err(|e| format!("无法搜索收藏：{e}"))
}

#[derive(
    Clone, Copy, Default, serde::Serialize, serde::Deserialize, rmcp::schemars::JsonSchema,
)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "lowercase")]
pub(super) enum Scope {
    #[default]
    Article,
    Section,
    Paragraph,
}

// Rank candidate articles using the existing FTS index, then require all query
// terms within the same passage. Apply pagination to passages, not articles.
pub(super) fn passages(
    db: &Connection,
    query: &str,
    scope: Scope,
    filters: &Filters,
    limit: i64,
    offset: i64,
) -> std::result::Result<Vec<serde_json::Value>, String> {
    let filters = filters.conditions()?;
    let query = Query::parse(query)?;
    if query.expression.is_empty() {
        return Err("章节或段落检索需要提供关键词".into());
    }
    with_index(db, |tx| {
        let mut stmt = tx.prepare(&format!(
            "SELECT i.id FROM cache.docs JOIN cache.versions v ON v.rowid=docs.rowid JOIN items i ON i.id=v.id
             WHERE docs MATCH ?3 {} ORDER BY bm25(docs), i.created_at DESC, i.id DESC",
            filters.sql
        ))?;
        stmt.raw_bind_parameter(3, format!("body : ({})", query.expression))?;
        for (index, value) in filters.values.iter().enumerate() {
            stmt.raw_bind_parameter(index + 4, value)?;
        }
        let mut rows = stmt.raw_query();
        let mut fetch = tx.prepare("SELECT title,coalesce(url,''),body FROM items WHERE id=?1")?;
        let mut results = Vec::new();
        let mut skip = offset;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let (title, url, body): (String, String, String) =
                fetch.query_row([&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let md = crate::export::as_markdown(&body, &url)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
            let mut byte = 0;
            let mut start = 0;
            for block in crate::knowledge::passages(&md, matches!(scope, Scope::Section)) {
                let source = &md[block.bytes.clone()];
                let visible = crate::knowledge::text(source).to_ascii_lowercase();
                if !query.groups.iter().all(|group| {
                    let terms = &query.highlights[group.clone()];
                    visible.contains(&terms[0])
                        || (terms.len() > 1 && terms[1..].iter().all(|word| visible.contains(word)))
                }) {
                    continue;
                }
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                start += md[byte..block.bytes.start].chars().count();
                byte = block.bytes.start;
                let chars = source.chars().count();
                let (excerpt, pos) = if chars <= 200 {
                    (source.to_owned(), 0)
                } else {
                    crate::knowledge::excerpt(source, &query.highlights)
                        .unwrap_or_else(|| (source.chars().take(200).collect(), 0))
                };
                results.push(serde_json::json!({
                    "id":id, "title":title, "url":url, "scope":scope, "body_format":"markdown",
                    "heading_path":block.heading_path.as_ref(), "snippet":excerpt,"snippet_offset":start+pos,
                    "offset":start, "end_offset":start + chars,
                }));
                if results.len() as i64 >= limit {
                    return Ok(results);
                }
            }
        }
        Ok(results)
    })
}

#[cfg(test)]
mod tests {
    use crate::identity::{ID1, ID2, ID3};
    use super::*;

    fn items(
        db: &Connection,
        query: &str,
        limit: i64,
        offset: i64,
        excerpts: bool,
    ) -> std::result::Result<Vec<Item>, String> {
        Ok(search(db, query, limit, offset, excerpts)?.items)
    }

    fn library() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open(dir.path().join("pagehub.sqlite3")).unwrap();
        crate::initialize_database(&db).unwrap();
        (dir, db)
    }

    fn ids(db: &Connection, query: &str) -> Vec<String> {
        crate::search_items(db, query)
            .unwrap()
            .iter()
            .map(|i| i.id.clone())
            .collect()
    }

    #[test]
    fn bookmark_filters_include_source_subtypes_and_allow_exact_queries() {
        let (_dir, db) = library();
        for kind in ["website", "profile", "repo", "github_repo", "project_readme"] {
            db.execute("INSERT INTO items(title,content_type) VALUES(?1,?1)", [kind]).unwrap();
        }
        for (kind, expected) in [
            ("website", vec!["profile", "website"]),
            ("repo", vec!["github_repo", "project_readme", "repo"]),
            ("profile", vec!["profile"]),
            ("project_readme", vec!["project_readme"]),
        ] {
            let filters = Filters {
                content_type: Some(kind.into()),
                ..Filters::default()
            };
            let results = filtered(&db, "", 10, 0, Excerpts::None, &filters).unwrap();
            let mut titles: Vec<_> = results.items.into_iter().map(|item| item.title).collect();
            titles.sort();
            assert_eq!(titles, expected);
        }
    }

    #[test]
    fn chinese_phrases_literals_and_mixed_keywords() {
        let (_dir, db) = library();
        db.execute("INSERT INTO items(id,title, tags, summary, body) VALUES('00000000-0000-4000-8000-000000000001','Rust入门',?1,'简介','我用本地知识库管理收藏的文章 C++ 100% _ [a] 🐱')", [r#"["技术","教程"]"#]).unwrap();
        db.execute(
            "INSERT INTO items(id,title,body) VALUES('00000000-0000-4000-8000-000000000002','第二篇','知，识  知 识  知a识 C 100')",
            [],
        )
        .unwrap();
        for q in [
            "库",
            "知识",
            "知识库",
            "库管理",
            "本地知识库",
            "rust 技术 文章",
            "ust入",
            "简介",
            "C++",
            "100%",
            "_",
            "[a]",
            "🐱",
        ] {
            assert_eq!(ids(&db, q), [ID1], "{q}");
        }
        for q in [
            "知识管理",
            "知识 其他",
            "OR",
            "NEAR",
            "技术教程",
            "*",
            r#"""#,
            "100_",
        ] {
            assert!(ids(&db, q).is_empty(), "{q}");
        }
        assert_eq!(ids(&db, "知，识"), [ID2]);
    }

    #[test]
    fn jieba_recalls_separated_words_and_prefers_the_literal_phrase() {
        let (_dir, db) = library();
        db.execute_batch(
            "INSERT INTO items(id,title,body) VALUES
            ('00000000-0000-4000-8000-000000000001','第一篇','数据库性能优化'),
            ('00000000-0000-4000-8000-000000000002','第二篇','优化数据库的查询性能'),
            ('00000000-0000-4000-8000-000000000003','第三篇','数据库的性能测试'),
            ('00000000-0000-4000-8000-000000000004','第四篇','优化过的数据库');",
        )
        .unwrap();
        let results = search(&db, "数据库性能优化", 10, 0, true).unwrap();
        assert_eq!(
            results.highlights,
            ["数据库性能优化", "数据库", "性能", "优化"]
        );
        assert_eq!(
            results.items.iter().map(|i| i.id.clone()).collect::<Vec<_>>(),
            [ID1, ID2]
        );
        assert_eq!(
            results.items[1].snippet.as_deref(),
            Some("优化数据库的查询性能")
        );
        assert_eq!(ids(&db, "第二篇 数据库性能优化"), [ID2]);
        assert_eq!(items(&db, "数据库性能优化", 1, 1, false).unwrap()[0].id, ID2);
        assert!(ids(&db, "数据库性能优化++").is_empty());
    }

    #[test]
    fn upgrades_character_only_cache_even_when_revisions_are_unchanged() {
        let (dir, db) = library();
        db.execute(
            "INSERT INTO items(id,title) VALUES('00000000-0000-4000-8000-000000000001','优化数据库的查询性能')",
            [],
        )
        .unwrap();
        let cache = dir.path().join("indexes");
        std::fs::create_dir(&cache).unwrap();
        let old = Connection::open(cache.join("fulltext-v1.db")).unwrap();
        old.execute_batch("CREATE VIRTUAL TABLE docs USING fts5(title,tags,summary,url,body,tokenize='ascii',content='',contentless_delete=1);
            CREATE TABLE versions(id INTEGER PRIMARY KEY, rev BLOB NOT NULL);
            INSERT INTO docs(rowid,title) VALUES(1,'旧 索 引');").unwrap();
        let rev: Vec<u8> = db
            .query_row("SELECT rev FROM search_revisions", [], |r| {
                r.get(0)
            })
            .unwrap();
        old.execute("INSERT INTO versions VALUES(1,?1)", [rev])
            .unwrap();
        drop(old);
        assert_eq!(ids(&db, "数据库性能优化"), [ID1]);
        assert!(ids(&db, "旧索引").is_empty());
    }

    #[test]
    fn bm25_order_pagination_and_excerpts() {
        let (_dir, db) = library();
        db.execute_batch(
            "INSERT INTO items(id,title,body) VALUES ('00000000-0000-4000-8000-000000000001','同步','说明'),('00000000-0000-4000-8000-000000000002','说明','同步'),('00000000-0000-4000-8000-000000000003','说明','同步');",
        )
        .unwrap();
        assert_eq!(ids(&db, "同步"), [ID1, ID3, ID2]);
        assert_eq!(ids(&db, " "), [ID3, ID2, ID1]);
        let hits = items(&db, "同步", 1, 1, true).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, ID3);
        assert_eq!(hits[0].snippet.as_deref(), Some("同步"));
        assert!(items(&db, "同步", 1, 1, false).unwrap()[0]
            .snippet
            .is_none());
        assert_eq!(items(&db, "", 1, 1, true).unwrap()[0].id, ID2);
        assert!(items(&db, "同步", 1, 3, true).unwrap().is_empty());
    }

    #[test]
    fn updates_sidecar_without_writing_library_and_recovers_after_restore() {
        let (dir, mut db) = library();
        let path = dir.path().join("indexes/fulltext-v1.db");
        db.execute("INSERT INTO items(id,title, body) VALUES('00000000-0000-4000-8000-000000000001','测试','初稿')", [])
            .unwrap();
        let observer = Connection::open(dir.path().join("pagehub.sqlite3")).unwrap();
        let before = crate::database_version(&observer).unwrap();
        assert_eq!(ids(&db, "初稿"), [ID1]);
        assert!(path.is_file());
        assert_eq!(crate::database_version(&observer).unwrap(), before);
        let backup = dir.path().join("snapshot.db");
        crate::local_backup::snapshot(&db, &backup).unwrap();
        let index = Connection::open(&path).unwrap();
        let version = crate::database_version(&index).unwrap();
        db.execute("UPDATE items SET liked=1", []).unwrap();
        assert_eq!(ids(&db, "初稿"), [ID1]);
        assert_eq!(crate::database_version(&index).unwrap(), version);
        observer
            .execute("UPDATE items SET body='改稿'", [])
            .unwrap();
        assert!(ids(&db, "初稿").is_empty());
        assert_eq!(ids(&db, "改稿"), [ID1]);
        assert_ne!(crate::database_version(&index).unwrap(), version);
        db.execute("DELETE FROM items", []).unwrap();
        assert!(ids(&db, "改稿").is_empty());
        db.execute("INSERT INTO items(id,title) VALUES('00000000-0000-4000-8000-000000000001','新文章')", [])
            .unwrap();
        assert_eq!(ids(&db, "新文章"), [ID1]);
        db.restore(
            rusqlite::DatabaseName::Main,
            backup,
            None::<fn(rusqlite::backup::Progress)>,
        )
        .unwrap();
        assert!(ids(&db, "新文章").is_empty());
        assert_eq!(ids(&db, "初稿"), [ID1]);
        drop(index);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(ids(&db, "初稿"), [ID1]);
        std::fs::write(path, "invalid cache").unwrap();
        assert_eq!(ids(&db, "初稿"), [ID1]);
    }
}
