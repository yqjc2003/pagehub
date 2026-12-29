//! A three-way merge is only possible for the bidirectional primary and a
//! verified common ancestor. Never infer a deletion from an absent baseline.
use crate::{
    sync_decision::{self, SyncPlan, LOCAL_CHANGED},
    sync_delta::{self, Change, Cut, Operation},
    sync_journal::TRACKED,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Rows, TransactionBehavior};
use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

const CACHE: &str = "sync-base.db";
type Fields = Map<String, Value>;

pub fn file_hash(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut bytes = vec![0u8; 65536];
    loop {
        let n = file.read(&mut bytes).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        context.update(&bytes[..n]);
    }
    Ok(context
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn readonly(path: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())
}

// A single local cache is enough. Switching primary, restoring from backup or
// changing accounts invalidates the cursor/identity needed to use the file.
pub fn ancestor(dir: &Path, cut: &Cut) -> Option<PathBuf> {
    let (seq, time) = cut.previous?;
    let path = dir.join(CACHE);
    let db = readonly(&path).ok()?;
    db.query_row(
        "SELECT 1 FROM merge_origin WHERE location=?1 AND device=?2 AND sequence=?3 AND clock=?4",
        params![cut.location, cut.device, seq, time],
        |_| Ok(()),
    )
    .ok()?;
    Some(path)
}

pub fn remember(dir: &Path, db: &Connection, cut: &Cut, time: i64) -> Result<(), String> {
    let current = Cut::capture(db, &cut.location, Some(time)).map_err(|e| e.to_string())?;
    let Some((seq, _)) = current.previous else {
        return Ok(());
    };
    if crate::collection_clock(db)? != time {
        return Ok(());
    }
    if let Some(path) = ancestor(dir, &current) {
        if origin_state(&path)
            .is_some_and(|state| sync_delta::fingerprint(db).is_ok_and(|live| live == state))
        {
            return Ok(());
        }
    }
    let work = tempfile::tempdir_in(dir).map_err(|e| e.to_string())?;
    let tmp = work.path().join(CACHE);
    crate::local_backup::snapshot(db, &tmp)?;
    if crate::local_backup::snapshot_time(&tmp)? != time {
        return Ok(());
    }
    {
        let copy = Connection::open(&tmp).map_err(|e| e.to_string())?;
        let digest = sync_delta::fingerprint(&copy).map_err(|e| e.to_string())?;
        copy.execute_batch("CREATE TABLE merge_origin(location TEXT, device TEXT, sequence INTEGER, clock INTEGER, state TEXT)").map_err(|e|e.to_string())?;
        copy.execute(
            "INSERT INTO merge_origin VALUES(?1,?2,?3,?4,?5)",
            params![cut.location, cut.device, seq, time, digest],
        )
        .map_err(|e| e.to_string())?;
    }
    std::fs::rename(tmp, dir.join(CACHE)).map_err(|e| e.to_string())
}

pub fn origin_state(path: &Path) -> Option<String> {
    readonly(path)
        .ok()?
        .query_row("SELECT state FROM merge_origin", [], |r| r.get(0))
        .ok()
}

fn tags(base: &Value, local: &Value, remote: &Value) -> Option<Value> {
    fn decode(value: &Value) -> Option<Vec<String>> {
        serde_json::from_str(value.as_str()?).ok()
    }
    let old = decode(base)?.into_iter().collect::<BTreeSet<_>>();
    let left = decode(local)?;
    let right = decode(remote)?;
    // Keep additions on either side. Removal of a pre-existing tag wins over
    // an unchanged binding, without reintroducing the tag on the next sync.
    let mut merged = Vec::new();
    for name in left.iter().chain(&right) {
        if (!old.contains(name) || (left.contains(name) && right.contains(name)))
            && !merged.contains(name)
        {
            merged.push(name.clone());
        }
    }
    let normalized = crate::analysis::normalize_manual_tags(merged.clone()).ok()?;
    if normalized.len() != merged.len() {
        return None;
    }
    Some(Value::String(serde_json::to_string(&normalized).ok()?))
}

fn label(kind: &str) -> &'static str {
    match kind {
        "article" => "文章",
        "note" => "批注",
        "image" => "图片引用",
        _ => "标签",
    }
}

fn decode(json: &str) -> Result<Fields, String> {
    serde_json::from_str(json).map_err(|_| "记录格式无效".into())
}

fn reconcile(
    kind: &str,
    key: String,
    [base, local, remote]: [Option<String>; 3],
) -> Result<Option<Change>, String> {
    if local == remote || base == remote {
        return Ok(None);
    }
    let (op, data) = if local == base
        && (local.is_none() || remote.is_none() || matches!(kind, "image" | "tag"))
    {
        match remote {
            None => (Operation::Delete, Fields::new()),
            Some(value) => (Operation::Put, decode(&value)?),
        }
    } else {
        let (Some(before), Some(left), Some(right)) = (base, local, remote) else {
            return Err(format!(
                "同一条{}出现删除与修改冲突，或两端新增的内容不同",
                label(kind)
            ));
        };
        if !matches!(kind, "article" | "note") {
            return Err(format!("两端修改了同一个{}", label(kind)));
        }
        let (old, ours, theirs) = (decode(&before)?, decode(&left)?, decode(&right)?);
        let mut patch = Fields::new();
        for (name, value) in theirs {
            let previous = &old[&name];
            let current = &ours[&name];
            if previous == &value || current == &value {
                continue;
            }
            let merged = if current == previous {
                value
            } else if name == "tags" {
                tags(previous, current, &value).ok_or("标签无法安全合并")?
            } else if name == "updated_at" {
                if current.as_str() >= value.as_str() {
                    continue;
                }
                value
            } else {
                let field = match name.as_str() {
                    "title" => "标题",
                    "body" => "正文",
                    "summary" => "摘要",
                    _ => "同一字段",
                };
                return Err(format!("两端修改了同一条{}的{field}", label(kind)));
            };
            patch.insert(name, merged);
        }
        if patch.is_empty() {
            return Ok(None);
        }
        (Operation::Patch, patch)
    };
    Ok(Some(Change {
        kind: kind.into(),
        key,
        op,
        data,
    }))
}

fn advance(rows: &mut Rows<'_>) -> Result<Option<(String, String)>, String> {
    rows.next()
        .and_then(|row| row.map(|r| Ok((r.get(0)?, r.get(1)?))).transpose())
        .map_err(|e| e.to_string())
}

// Stream in key order. Only outstanding changes and the three current rows
// need to be retained, even for libraries containing large articles.
fn changes(
    base: &Connection,
    local: &Connection,
    remote: &Connection,
) -> Result<Vec<Change>, String> {
    let mut result = Vec::new();
    for &(table, kind, selector, fields) in TRACKED {
        let columns = fields
            .split_whitespace()
            .map(|f| format!("'{f}',{f}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT {},json_object({columns}) FROM {table} ORDER BY 1 COLLATE BINARY",
            selector.replace("@.", "")
        );
        let mut statements = [base, local, remote]
            .into_iter()
            .map(|db| db.prepare(&sql))
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;
        let mut rows = statements
            .iter_mut()
            .map(|s| s.query([]))
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;
        let mut heads = rows
            .iter_mut()
            .map(advance)
            .collect::<Result<Vec<_>, _>>()?;
        while let Some(key) = heads.iter().flatten().map(|(k, _)| k).min().cloned() {
            let mut values = [None, None, None];
            for i in 0..3 {
                if heads[i].as_ref().is_some_and(|(k, _)| k == &key) {
                    values[i] = heads[i].take().map(|(_, v)| v);
                    heads[i] = advance(&mut rows[i])?;
                }
            }
            if let Some(change) = reconcile(kind, key, values)? {
                result.push(change)
            }
        }
    }
    Ok(result)
}

// The common cursor still denotes the last confirmed publication. Until a
// publish succeeds, compare subsequent edits against the remote input we
// already absorbed, not against that older cursor.
pub fn resume(
    dir: &Path,
    db: &Connection,
    location: &str,
    plan: &mut SyncPlan,
) -> Result<(), String> {
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM journal.sqlite_master WHERE name='pending_merge')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if !exists {
        return Ok(());
    }
    let row=db.query_row("SELECT remote_ms,merged_ms,state,file_id,merged_state FROM journal.pending_merge WHERE location=?1",[location],
        |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).optional().map_err(|e|e.to_string())?;
    if let Some((remote, merged, state, id, merged_state)) = row {
        let uuid = uuid::Uuid::parse_str(&id).map_err(|_| "待发布合并记录损坏")?;
        let path = dir.join(format!("sync-pending-{uuid}.db"));
        if crate::collection_clock(db)? < merged || !path.is_file() {
            return Err("待发布合并与本机版本不匹配，已停止同步".into());
        }
        plan.base = Some(remote);
        plan.base_state = Some(state);
        plan.retry = Some(path.clone());
        plan.retry_result = Some((merged, merged_state));
        plan.ancestor = Some(path);
    }
    Ok(())
}

pub fn finish(db: &Connection, location: &str, path: &Path) -> Result<(), String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("待发布快照路径无效")?;
    let removed=db.execute("DELETE FROM journal.pending_merge WHERE location=?1 AND 'sync-pending-'||file_id||'.db'=?2",params![location,name]).map_err(|e|e.to_string())?;
    if removed == 1 {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

fn commit(
    target: &mut Connection,
    observer: &Connection,
    version: i64,
    local: i64,
    remote: i64,
    edits: &[Change],
    pending: (&str, &str, &str),
) -> Result<i64, String> {
    let tx = target
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    sync_decision::check_restore(observer, version)?;
    if crate::collection_clock(&tx)? != local {
        return Err(LOCAL_CHANGED.into());
    }
    for edit in edits {
        if edit.op != Operation::Patch {
            let (table, selector, _) = sync_delta::schema(&edit.kind).map_err(|e| e.to_string())?;
            let removed = tx
                .execute(
                    &format!("DELETE FROM {table} WHERE {selector}"),
                    [&edit.key],
                )
                .map_err(|e| e.to_string())?;
            if edit.op == Operation::Put
                && removed > 0
                && matches!(edit.kind.as_str(), "article" | "note")
            {
                return Err("本地记录已变化".into());
            }
        }
    }
    for edit in edits {
        sync_delta::apply(&tx, edit).map_err(|_| {
            format!(
                "{}合并失败，可能存在重复网址或不兼容的内容",
                label(&edit.kind)
            )
        })?;
    }
    let detached:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM reader_notes n WHERE NOT EXISTS(SELECT 1 FROM items WHERE id=n.item_id))
        OR EXISTS(SELECT 1 FROM image_refs r WHERE NOT EXISTS(SELECT 1 FROM items WHERE id=r.item_id))",[],|r|r.get(0)).map_err(|e|e.to_string())?;
    if detached {
        return Err("删除文章与另一端的批注或图片改动冲突".into());
    }
    crate::image_store::refs(&tx, None)?;
    let floor = local.max(remote).checked_add(1).ok_or("同步时间无效")?;
    let merged: i64 = tx
        .query_row(
            "UPDATE sync_clock SET updated_ms=max(updated_ms,?1) WHERE id=1 RETURNING updated_ms",
            [floor],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    // Persist this pointer in the attached local journal in the very same
    // transaction as the rows and clock. It must never enter cloud snapshots.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS journal.pending_merge(
        location TEXT PRIMARY KEY, remote_ms INTEGER NOT NULL, merged_ms INTEGER NOT NULL,
        state TEXT NOT NULL, file_id TEXT NOT NULL, merged_state TEXT NOT NULL)",
    )
    .map_err(|e| e.to_string())?;
    let result_state = sync_delta::fingerprint(&tx).map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT OR REPLACE INTO journal.pending_merge VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            pending.0,
            remote,
            merged,
            pending.1,
            pending.2,
            result_state
        ],
    )
    .map_err(|e| e.to_string())?;
    // The IMMEDIATE transaction already excludes other writers.
    sync_decision::check_idle()?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(merged)
}

fn run(
    dir: &Path,
    plan: &SyncPlan,
    observer: &Connection,
    version: i64,
    target: &mut Connection,
    path: &Path,
) -> Result<(i64, usize), String> {
    let versions = plan.conflict.ok_or("缺少冲突版本")?;
    sync_decision::check_restore(observer, version)?;
    let base_path = plan.ancestor.as_deref().ok_or("缺少共同快照")?;
    if plan.retry.as_deref() != Some(base_path)
        && plan
            .cut
            .as_ref()
            .and_then(|cut| ancestor(dir, cut))
            .as_deref()
            != Some(base_path)
    {
        return Err("共同版本已变化".into());
    }
    let base = readonly(base_path)?;
    let digest: String = if plan.retry.is_some() {
        plan.base_state.clone().ok_or("缺少已合并版本摘要")?
    } else {
        base.query_row("SELECT state FROM merge_origin", [], |r| r.get(0))
            .map_err(|e| e.to_string())?
    };
    if Some(crate::local_backup::snapshot_time(base_path)?) != versions.base
        || plan.base_state.as_ref().is_some_and(|s| *s != digest)
        || sync_delta::fingerprint(&base).map_err(|e| e.to_string())? != digest
    {
        return Err("共同快照校验失败".into());
    }
    if crate::local_backup::snapshot_time(path)? != versions.remote {
        return Err("云端版本已改变".into());
    }
    let remote = readonly(path)?;
    if crate::identity::needs_upgrade(&remote).map_err(|e| e.to_string())?
        || crate::image_store::legacy(&remote)?
    {
        return Err("旧版资料库需要先升级".into());
    }
    crate::image_store::refs(&remote, None)?;
    let work = tempfile::tempdir_in(dir).map_err(|e| e.to_string())?;
    let tmp = work.path().join("before.db");
    crate::local_backup::snapshot(observer, &tmp)?;
    if crate::local_backup::snapshot_time(&tmp)? != versions.local {
        return Err(LOCAL_CHANGED.into());
    }
    let local = readonly(&tmp)?;
    let setting = |db: &Connection| {
        db.query_row(
            "SELECT (SELECT value FROM settings WHERE key='mcp_enabled')",
            [],
            |row| row.get::<_, Option<String>>(0),
        )
        .map_err(|e| e.to_string())
    };
    if setting(&base)? != setting(&remote)? && setting(&local)? != setting(&remote)? {
        return Err("两端的 MCP 服务设置不同".into());
    }
    let edits = changes(&base, &local, &remote)?;
    drop(local);
    let backups = dir.join("backups");
    std::fs::create_dir_all(&backups).map_err(|e| e.to_string())?;
    std::fs::rename(
        &tmp,
        backups.join(format!("pre-merge-{}.sqlite3", uuid::Uuid::new_v4())),
    )
    .map_err(|e| e.to_string())?;
    let cut = plan.cut.as_ref().ok_or("缺少本机变更记录")?;
    let id = uuid::Uuid::new_v4().to_string();
    let next = dir.join(format!("sync-pending-{id}.db"));
    let staged = work.path().join("remote.db");
    crate::local_backup::snapshot(&remote, &staged)?;
    let state = crate::sync_pair::file_state(&staged)?;
    std::fs::rename(staged, &next).map_err(|e| e.to_string())?;
    let result = commit(
        target,
        observer,
        version,
        versions.local,
        versions.remote,
        &edits,
        (&cut.location, &state, &id),
    );
    if result.is_err() {
        let _ = std::fs::remove_file(&next);
    }
    let time = result?;
    drop(base);
    if let Some(old) = &plan.retry {
        let _ = std::fs::remove_file(old);
    }
    Ok((time, edits.len()))
}

// The caller must re-check the cloud version and publish the new local clock
// through the normal upload path before advancing replicas.
pub fn merge(
    dir: &Path,
    plan: &mut SyncPlan,
    observer: &Connection,
    version: i64,
    mut target: Connection,
    path: &Path,
) -> crate::cloud::Outcome {
    // Delta replay changes SQLite page layout. Compare the cloud snapshot's
    // original hash on the upload pass, not the reconstructed file's bytes.
    let hash = match &plan.staged_hash {
        Some(hash) => hash.clone(),
        None => file_hash(path)?,
    };
    match run(dir, plan, observer, version, &mut target, path) {
        Ok((clock, count)) => {
            let location = plan.cut.as_ref().unwrap().location.clone();
            resume(dir, observer, &location, plan)?;
            plan.merged = Some((clock, hash));
            let remote = plan.conflict.take().map(|versions| versions.remote);
            Ok((format!("已自动合并，应用了 {count} 条云端改动"), remote))
        }
        Err(error) if error == LOCAL_CHANGED => Err(error),
        Err(reason) => {
            plan.conflict_reason = Some(reason);
            Ok(("未能安全合并，已保留两端数据".into(), None))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync_decision::{SyncDecision, SyncPlan};
    use crate::sync_delta::tests::open;
    use tempfile::TempDir;

    struct Pair {
        dir: TempDir,
        local: Connection,
        remote: Connection,
        base: i64,
    }
    impl Pair {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let local = open(dir.path());
            local
                .execute_batch(
                    "INSERT INTO items(title,body,tags) VALUES('title','text','[\"old\"]');
                INSERT INTO reader_notes(item_id,body) SELECT id,'note' FROM items;
                INSERT INTO settings VALUES('ai_system_prompt','secret')",
                )
                .unwrap();
            let base = crate::collection_clock(&local).unwrap();
            let cut = Cut::capture(&local, "primary", None).unwrap();
            cut.acknowledge(&local, base).unwrap();
            remember(dir.path(), &local, &cut, base).unwrap();
            let path = dir.path().join("other.db");
            crate::local_backup::snapshot(&local, &path).unwrap();
            let remote = Connection::open(&path).unwrap();
            Self {
                dir,
                local,
                remote,
                base,
            }
        }
        fn plan(&self) -> SyncPlan {
            let cut = Cut::capture(&self.local, "primary", Some(self.base)).unwrap();
            let mut plan = SyncPlan {
                ancestor: ancestor(self.dir.path(), &cut),
                cut: Some(cut),
                base: Some(self.base),
                ..Default::default()
            };
            assert_eq!(
                plan.decision(
                    crate::collection_clock(&self.local).unwrap(),
                    Some(crate::collection_clock(&self.remote).unwrap()),
                    "bidirectional",
                    false
                )
                .unwrap(),
                Some(SyncDecision::Merge)
            );
            plan
        }
        fn run(&self) -> SyncPlan {
            let mut plan = self.plan();
            let version = crate::database_version(&self.local).unwrap();
            merge(
                self.dir.path(),
                &mut plan,
                &self.local,
                version,
                open(self.dir.path()),
                &self.dir.path().join("other.db"),
            )
            .unwrap();
            plan
        }
    }

    #[test]
    fn lost_publication_response_is_acknowledged_only_for_matching_content() {
        let pair = Pair::new();
        pair.local
            .execute_batch("UPDATE items SET liked=1")
            .unwrap();
        pair.remote
            .execute_batch("UPDATE items SET title='remote'")
            .unwrap();
        let merged = pair.run().merged.unwrap().0;
        let state = sync_delta::fingerprint(&pair.local).unwrap();
        for edited in [false, true] {
            if edited {
                pair.local
                    .execute_batch("UPDATE items SET title='newer local'")
                    .unwrap();
            }
            let local = crate::collection_clock(&pair.local).unwrap();
            let mut plan = SyncPlan::default();
            resume(pair.dir.path(), &pair.local, "primary", &mut plan).unwrap();
            plan.inspect(&pair.local, local, merged, state.clone())
                .unwrap();
            let expected = if edited {
                SyncDecision::Upload
            } else {
                SyncDecision::Unchanged
            };
            assert_eq!(
                plan.decision(local, Some(merged), "bidirectional", false)
                    .unwrap(),
                Some(expected)
            );
            assert!(plan.conflict.is_none());
        }
    }

    #[test]
    fn retry_after_restart_respects_remote_deletion_and_later_local_edits() {
        let pair = Pair::new();
        pair.local
            .execute_batch("UPDATE items SET liked=1")
            .unwrap();
        pair.remote
            .execute_batch("INSERT INTO items(title) VALUES('temporary')")
            .unwrap();
        let first = pair.run();
        let old = first.retry.unwrap();
        let root = pair.dir.path();
        let db = open(root);
        db.execute_batch("INSERT INTO items(title) VALUES('later local')")
            .unwrap();
        pair.remote
            .execute_batch("DELETE FROM items WHERE title='temporary'")
            .unwrap();
        let mut retry = SyncPlan {
            cut: Some(Cut::capture(&db, "primary", Some(pair.base)).unwrap()),
            ..Default::default()
        };
        resume(root, &db, "primary", &mut retry).unwrap();
        let local = crate::collection_clock(&db).unwrap();
        let remote = crate::collection_clock(&pair.remote).unwrap();
        retry
            .inspect(
                &db,
                local,
                remote,
                sync_delta::fingerprint(&pair.remote).unwrap(),
            )
            .unwrap();
        assert_eq!(
            retry
                .decision(local, Some(remote), "bidirectional", false)
                .unwrap(),
            Some(SyncDecision::Merge)
        );
        merge(
            root,
            &mut retry,
            &db,
            crate::database_version(&db).unwrap(),
            open(root),
            &root.join("other.db"),
        )
        .unwrap();
        assert!(retry.merged.is_some(), "{:?}", retry.conflict_reason);
        assert!(!old.exists());
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM items WHERE title='temporary'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM items WHERE liked=1 OR title='later local'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
        let pending = retry.retry.unwrap();
        finish(&db, "primary", &pending).unwrap();
        assert!(!pending.exists());
        let mut clean = SyncPlan::default();
        resume(root, &db, "primary", &mut clean).unwrap();
        assert!(clean.retry.is_none());
    }

    #[test]
    fn disjoint_fields_tags_new_notes_and_images_preserve_both_sides() {
        let pair = Pair::new();
        pair.local
            .execute_batch(
                "UPDATE items SET title='local',tags='[\"left\"]';
            UPDATE reader_notes SET body='local note';
            INSERT INTO items(title) VALUES('local new')",
            )
            .unwrap();
        pair.remote.execute_batch("UPDATE items SET liked=1,body='remote text',tags='[\"old\",\"right\"]';
            UPDATE reader_notes SET tags='[\"tag\"]';
            INSERT INTO reader_notes(item_id,body) SELECT id,'other' FROM items;
            INSERT INTO image_refs SELECT id,'pic','image/png',lower(hex(zeroblob(32))),8 FROM items;
            INSERT INTO custom_tags VALUES('new tag');
            INSERT INTO items(title) VALUES('remote new')").unwrap();
        let high = crate::collection_clock(&pair.remote)
            .unwrap()
            .max(crate::collection_clock(&pair.local).unwrap());
        // Equal clocks above the common base must not hide divergent edits.
        for db in [&pair.local, &pair.remote] {
            db.execute("UPDATE sync_clock SET updated_ms=?1", [high])
                .unwrap();
        }
        let plan = pair.run();
        assert!(plan.conflict.is_none(), "{:?}", plan.conflict_reason);
        assert!(plan.merged.unwrap().0 > high);
        let db = &pair.local;
        let count = |sql| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT count(*) FROM items"), 3);
        assert_eq!(count("SELECT count(*) FROM items WHERE title='local' AND body='remote text' AND liked=1 AND tags='[\"left\",\"right\"]'"),1);
        assert_eq!(
            count("SELECT count(*) FROM reader_notes WHERE body='local note' AND tags='[\"tag\"]'"),
            1
        );
        assert_eq!(count("SELECT count(*) FROM reader_notes"), 2);
        assert_eq!(count("SELECT count(*) FROM image_refs"), 1);
        assert_eq!(count("SELECT count(*) FROM custom_tags"), 1);
        assert_eq!(
            count("SELECT count(*) FROM settings WHERE value='secret'"),
            1
        );
        assert_eq!(
            count("SELECT count(*) FROM journal.sync_changes WHERE entity_type='image'"),
            1
        );
        assert_eq!(crate::search_items(db, "remote text").unwrap().len(), 1);
        let backup = std::fs::read_dir(pair.dir.path().join("backups"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(crate::local_backup::snapshot_time(&backup).unwrap(), high);
        assert_eq!(
            readonly(&backup)
                .unwrap()
                .query_row("SELECT count(*) FROM settings", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn collision_or_deleted_parent_rolls_back_every_change_including_tombstones() {
        for (local, remote) in [
            (
                "UPDATE items SET title='mine'",
                "UPDATE items SET title='theirs'",
            ),
            (
                "UPDATE items SET body='mine'",
                "DELETE FROM reader_notes; DELETE FROM items",
            ),
            (
                "INSERT INTO reader_notes(item_id,body) SELECT id,'later' FROM items",
                "DELETE FROM reader_notes; DELETE FROM items",
            ),
            (
                "INSERT INTO items(url,content_type,title) VALUES('https://example.org/','article','mine')",
                "INSERT INTO items(url,content_type,title) VALUES('https://example.org/','article','other')",
            ),
        ] {
            let pair = Pair::new();
            pair.local.execute_batch(local).unwrap();
            pair.remote.execute_batch(remote).unwrap();
            pair.remote
                .execute_batch("INSERT INTO custom_tags VALUES('no partial merge')")
                .unwrap();
            let before = sync_delta::fingerprint(&pair.local).unwrap();
            let clock = crate::collection_clock(&pair.local).unwrap();
            let plan = pair.run();
            assert!(plan.conflict.is_some() && plan.merged.is_none());
            assert_eq!(before, sync_delta::fingerprint(&pair.local).unwrap());
            assert_eq!(clock, crate::collection_clock(&pair.local).unwrap());
            assert_eq!(
                pair.local
                    .query_row("SELECT count(*) FROM sync_tombstones", [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn safe_deletion_and_identical_edit_merge_once() {
        let pair = Pair::new();
        pair.local
            .execute_batch("UPDATE items SET liked=1")
            .unwrap();
        pair.remote
            .execute_batch("UPDATE items SET liked=1; DELETE FROM reader_notes")
            .unwrap();
        assert!(pair.run().merged.is_some());
        assert_eq!(
            pair.local
                .query_row("SELECT count(*) FROM reader_notes", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            pair.local
                .query_row("SELECT count(*) FROM sync_tombstones", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn stale_observer_corrupt_cache_and_reassigned_location_never_merge() {
        let pair = Pair::new();
        pair.local
            .execute_batch("UPDATE items SET liked=1")
            .unwrap();
        pair.remote
            .execute_batch("UPDATE items SET title='remote'")
            .unwrap();
        let mut plan = pair.plan();
        let version = crate::database_version(&pair.local).unwrap();
        let target = open(pair.dir.path());
        target
            .execute_batch("UPDATE items SET title='concurrent'")
            .unwrap();
        assert_eq!(
            merge(
                pair.dir.path(),
                &mut plan,
                &pair.local,
                version,
                target,
                &pair.dir.path().join("other.db")
            )
            .unwrap_err(),
            LOCAL_CHANGED
        );
        Connection::open(pair.dir.path().join(CACHE))
            .unwrap()
            .execute_batch("UPDATE items SET title='changed'")
            .unwrap();
        assert!(pair.run().conflict_reason.unwrap().contains("校验"));
        let other = Cut::capture(&pair.local, "another", None).unwrap();
        other.acknowledge(&pair.local, pair.base).unwrap();
        let other = Cut::capture(&pair.local, "another", Some(pair.base)).unwrap();
        assert!(ancestor(pair.dir.path(), &other).is_none());
    }
}
