use crate::onedrive::auth::Account;
use crate::retention::{Action, Job, Policy, Preview};
use crate::sync_decision::{Conflict, Resolution, SyncPlan, LOCAL_CHANGED, REPLICA_UNCONFIRMED};
use crate::webdav::Config;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, path::Path};

// Image downloads can rotate tokens even while a sync is in progress.
// Writers take this lock last, never the sync lock from a token refresh.
pub(super) static CONFIG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Serialize, Deserialize)]
pub struct Location {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub mode: String,
    #[serde(default)]
    synced_ms: Option<i64>,
    #[serde(default)]
    synced_state: Option<String>,
    #[serde(default)]
    needs_verification: bool,
    #[serde(default)]
    backup: BackupSchedule,
    #[serde(default)]
    retention: Policy,
    pub dav: Option<Config>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onedrive: Option<Account>,
    token: Option<String>,
    expires_at: i64,
}
impl Location {
    fn provider(&self) -> &'static str {
        if self.dav.is_some() {
            "webdav"
        } else if self.onedrive.is_some() {
            "onedrive"
        } else {
            "baidu"
        }
    }

    fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "id":self.id,"name":self.name,"enabled":self.enabled,"mode":self.mode,
            "retention":self.retention,
            "provider": self.provider(), "synced": self.synced_ms,
            "clientId": self.onedrive.as_ref().map(|a| &a.client_id),
            "dav": self.dav.as_ref().map(|d|serde_json::json!({"url":d.url,"username":d.username,"insecure":d.allow_invalid_cert})),
            "expired": self.provider()=="baidu" && self.token().is_err(), "backupPaused": self.backup.paused
        })
    }
    pub fn token(&self) -> Result<&str, String> {
        self.token
            .as_deref()
            .filter(|_| self.expires_at > chrono::Utc::now().timestamp() + 60)
            .ok_or_else(|| "请重新授权百度网盘".into())
    }
}
const FILE: &str = "cloud-locations.json";
pub fn load(dir: &Path) -> Result<Vec<Location>, String> {
    match fs::read(dir.join(FILE)) {
        Ok(b) => return serde_json::from_slice(&b).map_err(|_| "云备份配置损坏".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    let mut items = vec![];
    if dir.join("webdav.json").exists() {
        let dav: Config =
            serde_json::from_slice(&fs::read(dir.join("webdav.json")).map_err(|e| e.to_string())?)
                .map_err(|_| "WebDAV 配置无效")?;
        items.push(Location {
            id: "webdav".into(),
            name: "WebDAV".into(),
            mode: dav.mode.clone(),
            dav: Some(dav),
            onedrive: None,
            enabled: false,
            synced_ms: None,
            synced_state: None,
            needs_verification: false,
            backup: BackupSchedule::default(),
            retention: Policy::default(),
            token: None,
            expires_at: 0,
        });
    }
    if dir.join("baidu-session.json").exists() {
        let v: serde_json::Value = serde_json::from_slice(
            &fs::read(dir.join("baidu-session.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|_| "百度授权无效")?;
        items.push(Location {
            id: "baidu".into(),
            name: "百度网盘".into(),
            mode: "bidirectional".into(),
            dav: None,
            onedrive: None,
            enabled: false,
            synced_ms: None,
            synced_state: None,
            needs_verification: false,
            backup: BackupSchedule::default(),
            retention: Policy::default(),
            token: v["token"].as_str().map(String::from),
            expires_at: v["expires_at"].as_i64().unwrap_or_default(),
        });
    }
    Ok(items)
}
pub(super) fn save(dir: &Path, items: &[Location]) -> Result<(), String> {
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let bytes = serde_json::to_vec(items).map_err(|e| e.to_string())?;
    fs::write(&tmp, bytes)
        .and_then(|_| fs::rename(&tmp, dir.join(FILE)))
        .map_err(|e| {
            let _ = fs::remove_file(tmp);
            e.to_string()
        })
}
#[tauri::command]
pub async fn cloud_locations(
    app: tauri::AppHandle,
    legacy: HashMap<String, String>,
) -> Result<Vec<serde_json::Value>, String> {
    let _guard = crate::CLOUD_SYNC_LOCK.lock().await;
    let _config = CONFIG_LOCK.lock().await;
    let dir = crate::data_dir(&app)?;
    let mut items = load(&dir)?;
    if !dir.join(FILE).exists() {
        for item in &mut items {
            item.enabled = legacy.get(&item.id).is_some_and(|s| s == "true");
            if item.dav.is_none() {
                if let Some(m) = legacy.get("mode") {
                    item.mode = m.clone();
                }
            }
        }
        items.sort_by_key(|i| {
            (
                !i.enabled,
                i.mode == "push",
                legacy.get("selected") != Some(&i.id),
            )
        });
        save(&dir, &items)?;
    }
    Ok(items.iter().map(Location::summary).collect())
}
#[derive(Clone, Deserialize)]
pub struct Edit {
    pub id: Option<String>,
    pub name: String,
    pub enabled: bool,
    pub mode: String,
}
fn upsert(
    items: &mut Vec<Location>,
    edit: Edit,
    dav: Option<Config>,
    onedrive: Option<Account>,
    token: Option<String>,
    expires_at: i64,
) -> Result<(), String> {
    if !matches!(edit.mode.as_str(), "push" | "pull" | "bidirectional")
        || edit.name.trim().is_empty()
    {
        return Err("请输入位置名称并选择同步方式".into());
    }
    let mut item = Location {
        synced_ms: None,
        synced_state: None,
        needs_verification: false,
        backup: BackupSchedule::default(),
        retention: Policy::default(),
        id: edit
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        name: edit.name.trim().into(),
        enabled: edit.enabled,
        mode: edit.mode,
        dav,
        onedrive,
        token,
        expires_at,
    };
    if items.iter().any(|i| {
        i.id != item.id
            && (i.name == item.name
                || match (&i.dav, &item.dav) {
                    (Some(a), Some(b)) => a.url == b.url && a.username == b.username,
                    (None, None) => match (&i.onedrive, &item.onedrive) {
                        (Some(a), Some(b)) => a.root_id == b.root_id,
                        (None, None) => i.token == item.token,
                        _ => false,
                    },
                    _ => false,
                })
    }) {
        return Err("名称或同步位置重复".into());
    }
    if let Some(id) = edit.id {
        let old = items
            .iter_mut()
            .find(|i| i.id == id && i.provider() == item.provider())
            .ok_or("位置不存在")?;
        if old
            .onedrive
            .as_ref()
            .zip(item.onedrive.as_ref())
            .is_some_and(|(a, b)| a.root_id != b.root_id)
        {
            return Err("此位置已绑定其他 OneDrive 文件夹，请重新选择原账号或添加新位置".into());
        }
        let same_target = match (&old.dav, &item.dav) {
            (Some(a), Some(b)) => a.url == b.url && a.username == b.username,
            _ => item.onedrive.is_some() || old.token == item.token,
        };
        if same_target {
            item.synced_ms = old.synced_ms;
            item.synced_state = old.synced_state.clone();
            item.needs_verification = old.needs_verification;
            item.backup = old.backup;
            item.retention = old.retention;
        } else if old.provider() == "baidu" && item.provider() == "baidu" {
            // OAuth token rotation is not a new backup location. Preserve the
            // previous content proof, NOT an assumption of matching accounts.
            // Sync must re-verify the actual remote; no cleanup policy is inherited
            // across an unverified credential change.
            item.synced_ms = old.synced_ms;
            item.synced_state = old.synced_state.clone();
            item.needs_verification = true;
        }
        *old = item;
    } else {
        items.push(item)
    }
    Ok(())
}
pub fn authorized(dir: &Path, edit: Edit, token: String, expires: i64) -> Result<(), String> {
    let _guard = crate::CLOUD_SYNC_LOCK
        .try_lock()
        .map_err(|_| "正在同步，请稍后重新授权")?;
    let _config = CONFIG_LOCK
        .try_lock()
        .map_err(|_| "正在更新授权，请稍后重试")?;
    let mut items = load(dir)?;
    let id = edit.id.clone();
    upsert(&mut items, edit, None, None, Some(token), expires)?;
    if let Some(item) = items.iter_mut().find(|i| id.as_ref() == Some(&i.id)) {
        // Reauthorization allows a fresh check, but never bypasses content verification.
        item.backup.paused = false;
        item.backup.retry_ms = Some(chrono::Utc::now().timestamp_millis() + 60_000);
    }
    save(dir, &items)
}
pub async fn connect_onedrive(dir: &Path, edit: Edit, account: Account) -> Result<(), String> {
    let _guard = crate::CLOUD_SYNC_LOCK.lock().await;
    let _config = CONFIG_LOCK.lock().await;
    let mut items = load(dir)?;
    upsert(&mut items, edit, None, Some(account), None, 0)?;
    save(dir, &items)
}
#[tauri::command]
pub async fn cloud_save(
    app: tauri::AppHandle,
    edit: Edit,
    mut dav: Option<Config>,
) -> Result<(), String> {
    let _guard = crate::CLOUD_SYNC_LOCK.lock().await;
    let _config = CONFIG_LOCK.lock().await;
    let dir = crate::data_dir(&app)?;
    let mut items = load(&dir)?;
    let old = items
        .iter()
        .find(|i| Some(&i.id) == edit.id.as_ref())
        .cloned();
    if let Some(d) = &mut dav {
        d.mode = edit.mode.clone();
        crate::webdav::validate(d, old.as_ref().and_then(|i| i.dav.as_ref())).await?;
        upsert(&mut items, edit, dav, None, None, 0)?;
    } else {
        let old = old.ok_or("请先授权")?;
        upsert(
            &mut items,
            edit,
            None,
            old.onedrive,
            old.token,
            old.expires_at,
        )?;
    }
    save(&dir, &items)
}
fn change(items: &mut Vec<Location>, id: &str, remove: bool) -> Result<(), String> {
    let idx = items.iter().position(|i| i.id == id).ok_or("位置不存在")?;
    if remove {
        if idx == 0 && items.len() > 1 {
            return Err("请先将其他位置设为主库".into());
        }
        items.remove(idx);
    } else if idx != 0 {
        items.swap(0, idx);
        items[0].mode = "bidirectional".into();
        items[0].backup = BackupSchedule::default();
        items[idx].backup = BackupSchedule::default();
    }
    Ok(())
}
#[tauri::command]
pub async fn cloud_change(app: tauri::AppHandle, id: String, remove: bool) -> Result<(), String> {
    let _guard = crate::CLOUD_SYNC_LOCK.lock().await;
    let _config = CONFIG_LOCK.lock().await;
    let dir = crate::data_dir(&app)?;
    let mut items = load(&dir)?;
    change(&mut items, &id, remove)?;
    save(&dir, &items)
}
fn writable_archive_location(items: &[Location], id: &str) -> Result<usize, String> {
    let index = items.iter().position(|i| i.id == id).ok_or("位置不存在")?;
    if items[index].dav.is_some() || (index == 0 && items[index].mode == "pull") {
        return Err("此位置没有可管理的云端历史快照或为只读主库".into());
    }
    Ok(index)
}

#[tauri::command]
pub async fn save_retention(
    app: tauri::AppHandle,
    id: String,
    policy: Policy,
) -> Result<(), String> {
    policy.validate()?;
    let _sync = crate::CLOUD_SYNC_LOCK.lock().await;
    let _config = CONFIG_LOCK.lock().await;
    let dir = crate::data_dir(&app)?;
    let mut items = load(&dir)?;
    let idx = writable_archive_location(&items, &id)?;
    items[idx].retention = policy;
    save(&dir, &items)
}

async fn manage_location(
    app: &tauri::AppHandle,
    item: &Location,
    action: Action<'_>,
) -> Result<Preview, String> {
    let job = Job {
        repair_dir: Some(&crate::data_dir(app)?),
        location: &item.id,
        policy: item.retention,
        action,
    };
    if item.onedrive.is_some() {
        crate::onedrive::retention::run(&crate::data_dir(app)?, &job).await
    } else if item.dav.is_none() {
        crate::baidu_auth::retention::run(item.token()?, &job).await
    } else {
        Err("此位置不支持清理历史快照".into())
    }
}

#[tauri::command]
pub async fn manage_archives(
    app: tauri::AppHandle,
    id: String,
    confirm: Option<String>,
) -> Result<Preview, String> {
    let _sync = crate::CLOUD_SYNC_LOCK.lock().await;
    let items = load(&crate::data_dir(&app)?)?;
    let idx = writable_archive_location(&items, &id)?;
    let action = confirm.as_deref().map_or(Action::Preview, Action::Confirm);
    manage_location(&app, &items[idx], action).await
}

pub type Outcome = Result<(String, Option<i64>), String>;
async fn sync(
    app: &tauri::AppHandle,
    item: &Location,
    storage: &HashMap<String, String>,
    plan: &mut SyncPlan,
) -> Outcome {
    plan.authorization_recheck = item.provider() == "baidu" && item.needs_verification;
    let mode = if plan.replica.is_some() {
        "push"
    } else {
        &item.mode
    };
    // Capture the upper sequence before networking. Edits during transfer
    // must stay pending even when the frozen snapshot uploads successfully.
    let db = crate::database(app)?;
    plan.cut = crate::sync_delta::Cut::capture(&db, &item.id, item.synced_ms).ok();
    if mode == "bidirectional" && plan.publishing.is_none() {
        let dir = crate::data_dir(app)?;
        plan.ancestor = plan
            .cut
            .as_ref()
            .and_then(|cut| crate::sync_merge::ancestor(&dir, cut));
    }
    if plan.publishing.is_none() {
        plan.base_state = item.synced_state.clone().or_else(|| {
            plan.ancestor
                .as_deref()
                .and_then(crate::sync_merge::origin_state)
        });
        if plan.replica.is_none() && item.synced_ms.is_some() {
            crate::sync_merge::resume(&crate::data_dir(app)?, &db, &item.id, plan)?;
        }
    }
    drop(db);
    let mut result = if let Some(mut dav) = item.dav.clone() {
        dav.mode = mode.into();
        crate::webdav::sync(app.clone(), storage, dav, plan).await
    } else if item.onedrive.is_some() {
        crate::onedrive::sync(app, storage, &item.id, mode, plan).await
    } else {
        crate::baidu_auth::sync(
            app.clone(),
            storage,
            mode.into(),
            item.token()?.to_owned(),
            plan,
        )
        .await
    };
    if plan.merged.is_some() {
        // The remote version was integrated, but a newer local version still needs publishing.
        return result;
    }
    if plan.replica.is_none()
        && result
            .as_ref()
            .is_err_and(|e| crate::sync_pair::blocks_replication(e))
    {
        // Keep the last common version for reconciliation, but don't let a
        // separate backup timer propagate it until this primary is verified.
        record_sync(&crate::data_dir(app)?, item, None, None).await?;
    }
    if let Ok((_, Some(time))) = &result {
        // Reopen after a restore to let the journal establish the new baseline.
        if let Ok(db) = crate::database(app) {
            if let Some(cut) = plan.cut.as_ref() {
                if cut.acknowledge(&db, *time).is_ok()
                    && plan.replica.is_none()
                    && mode == "bidirectional"
                {
                    if let Ok(dir) = crate::data_dir(app) {
                        // The cache is optional. Its absence must never break snapshot sync.
                        let _ = crate::sync_merge::remember(&dir, &db, cut, *time);
                    }
                }
            }
        }
    }
    if plan.archived && plan.replica_confirmation.is_none() && item.retention.automatic && mode != "pull" {
        if let (Ok((msg, Some(_))), Some(hash)) = (&mut result, plan.checkpoint.as_deref()) {
            let cleanup = manage_location(app, item, Action::Automatic(hash));
            match tokio::time::timeout(std::time::Duration::from_secs(10), cleanup).await {
                Ok(Ok(preview)) if preview.deleted > 0 => {
                    msg.push_str(&format!("，已清理 {} 份历史快照", preview.deleted))
                }
                Ok(Ok(_)) => (),
                _ => msg.push_str("，历史快照清理未完成，可稍后重新预览"),
            }
        }
    }
    result
}
// Re-read under CONFIG_LOCK so a token refreshed during the transfer is preserved.
async fn record_sync(
    dir: &Path,
    item: &Location,
    time: Option<i64>,
    state: Option<String>,
) -> Result<(), String> {
    if (time.is_none() && item.needs_verification)
        || (time.is_some()
            && item.synced_ms == time
            && item.synced_state == state
            && !item.needs_verification)
    {
        return Ok(());
    }
    let _config = CONFIG_LOCK.lock().await;
    let mut items = load(dir)?;
    let current = items
        .iter_mut()
        .find(|i| i.id == item.id)
        .ok_or("同步位置不存在")?;
    current.needs_verification = time.is_none();
    if time.is_some() {
        current.synced_ms = time;
        current.synced_state = state;
    }
    save(dir, &items)
}

const HOUR: i64 = 3_600_000;
const RETRY: i64 = 300_000;

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct BackupSchedule {
    #[serde(default)]
    last_ms: Option<i64>,
    #[serde(default)]
    retry_ms: Option<i64>,
    #[serde(default)]
    paused: bool,
}

impl BackupSchedule {
    fn due(self, synced: Option<i64>, time: i64, now: i64) -> Option<i64> {
        if self.paused { return None; }
        if let Some(retry) = self.retry_ms {
            return Some(retry.min(now.saturating_add(RETRY)));
        }
        if synced == Some(time) {
            return None;
        }
        Some(
            self.last_ms
                .map_or(now, |last| last.min(now).saturating_add(HOUR)),
        )
    }
    fn finish(&mut self, now: i64, failed: bool) {
        self.paused = false;
        if failed {
            self.retry_ms = Some(now.saturating_add(RETRY));
        } else {
            self.last_ms = Some(now);
            self.retry_ms = None;
        }
    }
}

#[derive(Clone, Copy)]
enum BackupRequest<'a> {
    Startup,
    Due,
    All,
    One(&'a str),
}

impl BackupRequest<'_> {
    fn runs(self, item: &Location, time: i64, now: i64) -> bool {
        match self {
            Self::Startup => false,
            Self::All => true,
            Self::One(id) => item.id == id,
            Self::Due => {
                item.enabled
                    && item
                        .backup
                        .due(item.synced_ms, time, now)
                        .is_some_and(|due| due <= now)
            }
        }
    }
}

async fn record_backup(dir: &Path, item: &Location) -> Result<(), String> {
    let _config = CONFIG_LOCK.lock().await;
    let mut locations = load(dir)?;
    let current = locations
        .iter_mut()
        .skip(1)
        .find(|i| i.id == item.id)
        .ok_or("从库已变化")?;
    current.synced_ms = item.synced_ms;
    current.synced_state = item.synced_state.clone();
    current.needs_verification = item.needs_verification;
    current.backup = item.backup;
    save(dir, &locations)
}

async fn backup_replicas(
    app: &tauri::AppHandle,
    dir: &Path,
    storage: &HashMap<String, String>,
    replicas: &[Location],
    time: i64,
    state: Option<&str>,
    request: BackupRequest<'_>,
    confirmation: Option<Conflict>,
    enabled: bool,
    report: &mut Report,
) -> Result<(), String> {
    for original in replicas {
        let mut item = original.clone();
        if request.runs(&item, time, chrono::Utc::now().timestamp_millis()) {
            if crate::collection_clock(&crate::database(app)?)? != time {
                report.pending = true;
                break;
            }
            let mut plan = SyncPlan::replica(time);
            plan.replica_state = state.map(str::to_owned);
            plan.base = item.synced_ms;
            plan.automatic = matches!(request, BackupRequest::Due);
            plan.replica_can_confirm = item.provider() == "baidu" && state.is_some();
            plan.replica_confirmation = confirmation;
            let result = sync(app, &item, storage, &mut plan).await;
            let failed = result.is_err();
            let pause = result.as_ref().is_err_and(|e| crate::sync_pair::blocks_replication(e) || e == REPLICA_UNCONFIRMED || e == "请重新授权百度网盘" || e == "百度网盘授权或接口调用失败，请重新授权" || e.starts_with("重新授权后未找到原网盘备份") || e.starts_with("从库内容或本机版本已变化"));
            if let Some(versions) = plan.replica_conflict {
                if matches!(request, BackupRequest::One(_)) && confirmation.is_none() {
                    report.replica_conflict = Some(ReplicaConflict { id: item.id.clone(), name: item.name.clone(), versions });
                }
            }
            let msg = match result {
                Ok((msg, Some(t))) => {
                    item.synced_ms = Some(t);
                    item.synced_state = plan.accepted;
                    item.needs_verification = false;
                    msg
                }
                Ok((_, None)) => "从库数据较新，已跳过，可设为主库后还原".into(),
                Err(e) if e == LOCAL_CHANGED => {
                    report.pending = true;
                    break;
                }
                Err(e) => format!("备份失败：{e}"),
            };
            item.backup
                .finish(chrono::Utc::now().timestamp_millis(), failed);
            if pause { item.backup.paused = true; item.backup.retry_ms = None; }
            record_backup(dir, &item).await?;
            report.replica_status.push(ReplicaStatus { id: item.id.clone(), paused: item.backup.paused, synced: item.synced_ms });
            report.messages.push(format!("{}：{msg}", item.name));
        }
        if enabled && item.enabled {
            let now = chrono::Utc::now().timestamp_millis();
            if let Some(due) = item.backup.due(item.synced_ms, time, now) {
                let next = if matches!(request, BackupRequest::Startup) {
                    due.max(now + 60_000)
                } else {
                    due
                };
                report.next_replica_ms =
                    Some(report.next_replica_ms.map_or(next, |other| other.min(next)));
            }
        }
    }
    Ok(())
}

// Timer retries never contact the primary. Only a version already accepted
// by the current primary is eligible for replication.
#[tauri::command]
pub async fn cloud_replicas(
    app: tauri::AppHandle,
    local_storage: HashMap<String, String>,
    primary_id: String,
    target: Option<String>,
    confirmation: Option<Conflict>,
) -> Result<Report, String> {
    let _guard = crate::CLOUD_SYNC_LOCK.lock().await;
    let dir = crate::data_dir(&app)?;
    let items = load(&dir)?;
    let (primary, replicas) = items.split_first().ok_or("请先配置主库")?;
    let mut report = Report::default();
    if primary.id != primary_id || (target.is_none() && !primary.enabled) {
        return Ok(report);
    }
    if primary.needs_verification {
        return Err("主库同步文件尚未通过校验，请先修复并重新同步主库".into());
    }
    if target
        .as_ref()
        .is_some_and(|id| !replicas.iter().any(|i| &i.id == id))
    {
        return Err("从库已变化，请重试".into());
    }
    if confirmation.is_some() && (primary.synced_state.is_none() || target.as_ref().is_none_or(|id| !replicas.iter().any(|i| &i.id == id && i.provider() == "baidu"))) {
        return Err("只能在已验证的主库上手动确认百度从库".into());
    }
    let time = crate::collection_clock(&crate::database(&app)?)?;
    if primary.synced_ms != Some(time) {
        if target.is_some() {
            return Err("本机有尚未同步到主库的修改，请先点「同步全部」".into());
        }
        report.pending = true;
        return Ok(report);
    }
    if let Some(expected) = primary.synced_state.as_ref() {
        let db = crate::database(&app)?;
        if crate::sync_delta::fingerprint(&db).map_err(|e| e.to_string())? != *expected {
            return Err("本机内容与主库上次确认的版本不一致，请先同步主库".into());
        }
    }
    let request = target
        .as_deref()
        .map_or(BackupRequest::Due, BackupRequest::One);
    backup_replicas(
        &app,
        &dir,
        &local_storage,
        replicas,
        time,
        primary.synced_state.as_deref(),
        request,
        confirmation,
        primary.enabled,
        &mut report,
    )
    .await?;
    report.pending |= crate::collection_clock(&crate::database(&app)?)? != time;
    Ok(report)
}

#[derive(Serialize)]
struct ReplicaConflict { id: String, name: String, versions: Conflict }
#[derive(Serialize)]
struct ReplicaStatus { id: String, paused: bool, synced: Option<i64> }

#[derive(Default, Serialize)]
pub struct Report {
    messages: Vec<String>,
    synced: Option<i64>,
    pending: bool,
    restored: bool,
    next_replica_ms: Option<i64>,
    conflict: Option<Conflict>,
    conflict_reason: Option<String>,
    replica_conflict: Option<ReplicaConflict>,
    replica_status: Vec<ReplicaStatus>,
}

#[tauri::command]
pub async fn cloud_sync(
    app: tauri::AppHandle,
    local_storage: HashMap<String, String>,
    automatic: bool,
    startup: bool,
    resolution: Option<Resolution>,
) -> Result<Report, String> {
    let _guard = crate::CLOUD_SYNC_LOCK.lock().await;
    let dir = crate::data_dir(&app)?;
    let items = load(&dir)?;
    let (primary, replicas) = items.split_first().ok_or("请先配置主库")?;
    let mut report = Report::default();
    if automatic && !primary.enabled {
        return Ok(report);
    }
    if resolution
        .as_ref()
        .is_some_and(|r| automatic || startup || r.id != primary.id)
    {
        return Err("主库已变化，请重新同步".into());
    }
    let started = crate::collection_clock(&crate::database(&app)?)?;
    let mut plan = SyncPlan {
        started: Some(started),
        base: primary.synced_ms,
        automatic,
        startup,
        resolution,
        ..Default::default()
    };
    let (msg, mut time) = match sync(&app, primary, &local_storage, &mut plan).await {
        Err(e) if e == LOCAL_CHANGED => {
            return Ok(Report {
                pending: true,
                ..report
            })
        }
        Err(e) => return Err(format!("{}：{e}", primary.name)),
        Ok(result) => result,
    };
    report.conflict = plan.conflict;
    report.conflict_reason = plan.conflict_reason;
    report.pending = plan.pending;
    if report.conflict.is_some() || report.pending {
        return Ok(report);
    }
    report.messages.push(format!("{}：{msg}", primary.name));
    if let Some((clock, hash)) = plan.merged {
        let remote = time.ok_or("合并缺少云端版本")?;
        report.restored = true;
        // Keep the previous common base until publication is confirmed.
        // A failed upload must retry reconciliation against the actual remote.
        let mut publish = SyncPlan {
            started: Some(clock),
            base: Some(remote),
            publishing: Some(hash),
            ..Default::default()
        };
        let mut current = primary.clone();
        current.synced_ms = Some(remote);
        match sync(&app, &current, &local_storage, &mut publish).await {
            Ok((msg, Some(sent))) if sent == clock => {
                report.messages.push(format!("{}：{msg}", primary.name));
                time = Some(sent);
                plan.accepted = publish.accepted;
            }
            other => {
                report.pending = true;
                let reason = match other {
                    Err(e) if e != LOCAL_CHANGED => e,
                    _ => "同步期间版本发生变化".into(),
                };
                report
                    .messages
                    .push(format!("合并结果已保存在本机，尚未上传。{reason}"));
                return Ok(report);
            }
        }
    }
    if let Some(time) = time {
        record_sync(&dir, primary, Some(time), plan.accepted.clone()).await?;
        if let Some(path) = plan.retry.as_deref() {
            crate::sync_merge::finish(&crate::database(&app)?, &primary.id, path)?;
        }
        report.synced = Some(time);
        // A conflict can replace the entire library without changing its clock.
        report.restored =
            time != started || plan.resolution.as_ref().is_some_and(|r| !r.keep_local);
        if let Ok(db) = crate::database(&app) {
            // Maintenance never changes the outcome of a completed transfer.
            let _ = crate::sync_journal::prune(&db, &primary.id, time);
        }
        crate::sync_cleanup::local(&dir);
        backup_replicas(
            &app,
            &dir,
            &local_storage,
            replicas,
            time,
            plan.accepted.as_deref(),
            if !automatic {
                BackupRequest::All
            } else if startup {
                BackupRequest::Startup
            } else {
                BackupRequest::Due
            },
            None,
            primary.enabled,
            &mut report,
        )
        .await?;
        // The live database may have changed after the immutable snapshot was made.
        report.pending |= crate::collection_clock(&crate::database(&app)?)? != time;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Bytes,
        extract::State,
        http::{Method, StatusCode, Uri},
        response::IntoResponse,
        routing::any,
        Router,
    };
    use std::sync::{Arc, Mutex};
    type Files = Arc<Mutex<HashMap<String, Bytes>>>;
    mod safety;
    #[test]
    fn archive_management_requires_a_writable_supported_location() {
        let mut items: Vec<Location> = serde_json::from_value(serde_json::json!([
            {"id":"a","name":"a","enabled":true,"mode":"pull","expires_at":0},
            {"id":"b","name":"b","enabled":true,"mode":"pull","expires_at":0},
            {"id":"c","name":"c","enabled":true,"mode":"push","expires_at":0,
              "dav":{"url":"https://example.org","username":"u","password":"p"}}
        ]))
        .unwrap();
        assert!(writable_archive_location(&items, "a").is_err());
        assert!(writable_archive_location(&items, "b").is_ok());
        assert!(writable_archive_location(&items, "c").is_err());
        assert!(writable_archive_location(&items, "absent").is_err());
        assert!(!items[0].retention.automatic);
        items[1].retention.automatic = true;
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &items).unwrap();
        assert_eq!(load(dir.path()).unwrap()[1].retention, items[1].retention);
    }

    #[test]
    fn replicas_throttle_independently_and_manual_backup_ignores_schedules() {
        let mut items: Vec<Location> = serde_json::from_value(serde_json::json!([
            {"id":"one","name":"a","enabled":true,"mode":"push","expires_at":0},
            {"id":"two","name":"b","enabled":true,"mode":"push","expires_at":0}
        ]))
        .unwrap();
        let now = 10 * HOUR;
        assert!(!BackupRequest::Startup.runs(&items[0], 1, now));
        assert!(BackupRequest::Due.runs(&items[0], 1, now));
        items[0].backup.finish(now, false);
        items[0].synced_ms = Some(1);
        items[1].backup.finish(now, true);
        assert!(!BackupRequest::Due.runs(&items[0], 2, now + RETRY));
        assert!(!BackupRequest::Due.runs(&items[1], 2, now + RETRY - 1));
        assert!(BackupRequest::Due.runs(&items[1], 2, now + RETRY));
        assert!(!BackupRequest::Due.runs(&items[0], 1, now + HOUR));
        assert!(BackupRequest::Due.runs(&items[0], 2, now + HOUR));
        assert!(BackupRequest::One("one").runs(&items[0], 1, now));
        assert!(!BackupRequest::One("one").runs(&items[1], 1, now));
        items[1].enabled = false;
        assert!(!BackupRequest::Due.runs(&items[1], 2, now + HOUR));
        assert!(BackupRequest::All.runs(&items[1], 2, now));
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &items).unwrap();
        assert_eq!(
            load(dir.path()).unwrap()[1].backup.retry_ms,
            Some(now + RETRY)
        );
    }

    #[test]
    fn baidu_token_rotation_retains_content_proof_but_requires_reverification() {
        let mut items: Vec<Location> = serde_json::from_value(serde_json::json!([{
            "id":"b","name":"Baidu","enabled":true,"mode":"push","token":"old","expires_at":1,
            "synced_ms":100,"synced_state":"old-confirmed-fingerprint","backup":{"paused":true}
        }])).unwrap();
        let edit = Edit { id: Some("b".into()), name: "Baidu".into(), enabled: true, mode: "push".into() };
        items[0].retention.automatic = true;
        upsert(&mut items, edit, None, None, Some("new".into()), 9999999999).unwrap();
        assert_eq!(items[0].synced_ms, Some(100));
        assert_eq!(items[0].synced_state.as_deref(), Some("old-confirmed-fingerprint"));
        assert!(items[0].needs_verification);
        assert!(!items[0].retention.automatic);
        assert!(!items[0].backup.paused);
    }
    #[test]
    fn paused_replica_does_not_retry_on_primary_changes_but_allows_manual_check() {
        let items: Vec<Location> = serde_json::from_value(serde_json::json!([{
            "id":"b","name":"Baidu","enabled":true,"mode":"push","expires_at":0,
            "backup":{"paused":true,"retry_ms":100}
        }])).unwrap();
        let mut item = items[0].clone();
        for time in [10, 20, 30] { assert!(!BackupRequest::Due.runs(&item, time, 100 + HOUR)); }
        assert!(BackupRequest::One("b").runs(&item, 30, 100 + HOUR));
        item.backup.finish(100 + HOUR, false);
        assert!(!item.backup.paused);
        assert!(BackupRequest::Due.runs(&item, 40, 100 + 2 * HOUR));
    }
    #[test]
    fn onedrive_is_distinct_from_legacy_accounts_and_keeps_secrets_private() {
        let mut items: Vec<Location> = serde_json::from_value(serde_json::json!([{
            "id":"baidu","name":"百度网盘","enabled":true,"mode":"pull",
            "dav":null,"token":"baidu-secret","expires_at":0
        }]))
        .unwrap();
        assert_eq!(items[0].summary()["provider"], "baidu");
        let edit = |id: Option<String>, name: &str| Edit {
            id,
            name: name.into(),
            enabled: true,
            mode: "push".into(),
        };
        let account = |root: &str| {
            Some(Account {
                client_id: "client".into(),
                root_id: root.into(),
                protected: "encrypted-secret".into(),
            })
        };
        upsert(
            &mut items,
            edit(None, "OneDrive"),
            None,
            account("folder"),
            None,
            0,
        )
        .unwrap();
        let id = Some(items[1].id.clone());
        assert!(upsert(
            &mut items,
            edit(None, "重复"),
            None,
            account("folder"),
            None,
            0
        )
        .is_err());
        assert!(upsert(
            &mut items,
            edit(id.clone(), "切换"),
            None,
            account("other"),
            None,
            0
        )
        .is_err());
        assert!(upsert(
            &mut items,
            edit(id.clone(), "切换"),
            None,
            None,
            Some("token".into()),
            0
        )
        .is_err());
        upsert(
            &mut items,
            edit(id, "微软"),
            None,
            account("folder"),
            None,
            0,
        )
        .unwrap();
        assert_eq!(items[1].summary()["provider"], "onedrive");
        assert_eq!(items[1].summary()["expired"], false);
        assert!(!items
            .iter()
            .any(|i| i.summary().to_string().contains("secret")));
    }
    async fn dav(
        State(state): State<Files>,
        method: Method,
        uri: Uri,
        headers: axum::http::HeaderMap,
        body: Bytes,
    ) -> axum::response::Response {
        let mut files = state.lock().unwrap();
        let tag = |data: &Bytes| format!("\"{}\"", crate::sync_delta::hash(data));
        match method {
            Method::PUT => {
                let current = files.get(uri.path()).map(tag);
                if headers
                    .get("if-match")
                    .is_some_and(|h| h.to_str().ok() != current.as_deref())
                    || (headers.contains_key("if-none-match") && current.is_some())
                {
                    return StatusCode::PRECONDITION_FAILED.into_response();
                }
                let etag = tag(&body);
                files.insert(uri.path().into(), body);
                (StatusCode::CREATED, [("etag", etag)]).into_response()
            }
            Method::GET | Method::HEAD => match files.get(uri.path()) {
                Some(data) => ([("etag", tag(data))], data.clone()).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            },
            _ => StatusCode::OK.into_response(),
        }
    }
    #[test]
    fn webdav_uses_verified_delta_or_downloads_snapshot_if_packet_is_missing() {
        use crate::sync_delta::{tests::open, Cut};
        tauri::async_runtime::block_on(async {
            let files = Files::default();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = Router::new().fallback(any(dav)).with_state(files.clone());
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let config = Config {
                url: format!("http://{addr}/"),
                username: "u".into(),
                password: "p".into(),
                mode: "bidirectional".into(),
                allow_invalid_cert: false,
            };
            let dir = tempfile::tempdir().unwrap();
            let db = open(dir.path());
            db.execute_batch("INSERT INTO items(title) VALUES('before')")
                .unwrap();
            let base = crate::collection_clock(&db).unwrap();
            let mut first = SyncPlan {
                cut: Some(Cut::capture(&db, "main", None).unwrap()),
                ..Default::default()
            };
            crate::webdav::sync_location(
                dir.path(),
                config.clone(),
                &mut first,
                || Ok(open(dir.path())),
                |_| Ok(()),
            )
            .await
            .unwrap();
            first.cut.unwrap().acknowledge(&db, base).unwrap();
            let old = files.lock().unwrap()["/app/pagehub/pagehub.db"].clone();
            db.execute_batch("UPDATE items SET liked=1").unwrap();
            let target = crate::collection_clock(&db).unwrap();
            let mut next = SyncPlan {
                base: Some(base),
                cut: Some(Cut::capture(&db, "main", Some(base)).unwrap()),
                ..Default::default()
            };
            let result = crate::webdav::sync_location(
                dir.path(),
                config.clone(),
                &mut next,
                || Ok(open(dir.path())),
                |_| Ok(()),
            )
            .await
            .unwrap();
            assert!(result.0.contains("已附加增量包"));
            for valid in [true, false] {
                let receiver = tempfile::tempdir().unwrap();
                fs::write(receiver.path().join("pagehub.sqlite3"), &old).unwrap();
                if !valid {
                    files
                        .lock()
                        .unwrap()
                        .retain(|name, _| !name.contains("pagehub.delta-"));
                }
                let mut backups = 0;
                let report = crate::webdav::sync_location(
                    receiver.path(),
                    config.clone(),
                    &mut SyncPlan {
                        base: Some(base),
                        startup: true,
                        ..Default::default()
                    },
                    || Ok(open(receiver.path())),
                    |p| {
                        assert!(p.is_none());
                        backups += 1;
                        Ok(())
                    },
                )
                .await
                .unwrap();
                assert_eq!(report.0.contains("增量还原"), valid, "{report:?}");
                assert_eq!(backups, 1);
                assert_eq!(report.1, Some(target));
                assert!(open(receiver.path())
                    .query_row("SELECT liked FROM items", [], |r| r.get::<_, bool>(0))
                    .unwrap());
            }
            server.abort();
        });
    }
    #[test]
    fn webdav_merge_checks_remote_again_before_publishing_and_preserves_both_devices() {
        use crate::sync_delta::{tests::open, Cut};
        tauri::async_runtime::block_on(async {
            let files = Files::default();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = Config {
                url: format!("http://{}/", listener.local_addr().unwrap()),
                username: "u".into(),
                password: "p".into(),
                mode: "bidirectional".into(),
                allow_invalid_cert: false,
            };
            let router = Router::new().fallback(any(dav)).with_state(files.clone());
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let a = tempfile::tempdir().unwrap();
            let b = tempfile::tempdir().unwrap();
            let writer = open(a.path());
            writer
                .execute_batch("INSERT INTO items(title) VALUES('before')")
                .unwrap();
            let base = crate::collection_clock(&writer).unwrap();
            let sync = async |dir: &Path, plan: &mut SyncPlan| {
                crate::webdav::sync_location(
                    dir,
                    config.clone(),
                    plan,
                    || Ok(open(dir)),
                    |_| Ok(()),
                )
                .await
            };
            sync(a.path(), &mut SyncPlan::default()).await.unwrap();
            let cut = Cut::capture(&writer, "main", None).unwrap();
            cut.acknowledge(&writer, base).unwrap();
            sync(b.path(), &mut SyncPlan::default()).await.unwrap();
            let receiver = open(b.path());
            let first = Cut::capture(&receiver, "main", None).unwrap();
            first.acknowledge(&receiver, base).unwrap();
            crate::sync_merge::remember(b.path(), &receiver, &first, base).unwrap();
            writer.execute_batch("UPDATE items SET liked=1").unwrap();
            let mut push = SyncPlan {
                base: Some(base),
                cut: Some(Cut::capture(&writer, "main", Some(base)).unwrap()),
                ..Default::default()
            };
            let remote = sync(a.path(), &mut push).await.unwrap().1.unwrap();
            receiver
                .execute_batch("UPDATE items SET title='on b'")
                .unwrap();
            let local = crate::collection_clock(&receiver).unwrap();
            let plan = || {
                let cut = Cut::capture(&receiver, "main", Some(base)).unwrap();
                SyncPlan {
                    base: Some(base),
                    started: Some(local),
                    ancestor: crate::sync_merge::ancestor(b.path(), &cut),
                    cut: Some(cut),
                    ..Default::default()
                }
            };
            let mut startup = plan();
            startup.startup = true;
            assert_eq!(sync(b.path(), &mut startup).await.unwrap().1, None);
            assert!(startup.pending && startup.conflict.is_none());
            let mut merge = plan();
            assert_eq!(sync(b.path(), &mut merge).await.unwrap().1, Some(remote));
            assert!(
                merge.staged_hash.is_some(),
                "expected the delta to be replayed on the common snapshot"
            );
            let (clock, hash) = merge.merged.unwrap();
            assert!(clock > local && clock > remote);
            let mut send = SyncPlan {
                started: Some(clock),
                base: Some(remote),
                publishing: Some(hash),
                ..Default::default()
            };
            let path = "/app/pagehub/pagehub.db";
            let original = files.lock().unwrap()[path].clone();
            // A third writer replaces the remote with a different DB at the same millisecond.
            let changed = b.path().join("third.db");
            fs::write(&changed, &original).unwrap();
            rusqlite::Connection::open(&changed)
                .unwrap()
                .execute_batch("INSERT INTO settings VALUES('test','changed')")
                .unwrap();
            let third = Bytes::from(fs::read(&changed).unwrap());
            files.lock().unwrap().insert(path.into(), third.clone());
            assert_eq!(
                sync(b.path(), &mut send).await.unwrap_err(),
                crate::sync_pair::INVALID
            );
            assert_eq!(files.lock().unwrap()[path], third);
            files.lock().unwrap().insert(path.into(), original);
            assert_eq!(sync(b.path(), &mut send).await.unwrap().1, Some(clock));
            sync(
                a.path(),
                &mut SyncPlan {
                    base: Some(remote),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            for dir in [a.path(), b.path()] {
                let db = open(dir);
                assert_eq!(crate::collection_clock(&db).unwrap(), clock);
                assert_eq!(
                    db.query_row("SELECT title FROM items WHERE liked=1", [], |r| r
                        .get::<_, String>(0))
                        .unwrap(),
                    "on b"
                );
                assert!(db.prepare("SELECT * FROM merge_origin").is_err());
            }
            server.abort();
        });
    }

    #[test]
    fn webdav_incremental_upload_then_replay_merge_and_manual_checkpoint() {
        use crate::sync_batch::tests::{accept, automatic};
        use crate::sync_delta::tests::open;
        tauri::async_runtime::block_on(async {
            let files = Files::default();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = Config {
                url: format!("http://{}/", listener.local_addr().unwrap()),
                username: "u".into(),
                password: "p".into(),
                mode: "bidirectional".into(),
                allow_invalid_cert: false,
            };
            let router = Router::new().fallback(any(dav)).with_state(files.clone());
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let a = tempfile::tempdir().unwrap();
            let b = tempfile::tempdir().unwrap();
            let writer = open(a.path());
            writer
                .execute_batch("INSERT INTO items(title) VALUES('before')")
                .unwrap();
            let sync = async |dir: &Path, plan: &mut SyncPlan| {
                crate::webdav::sync_location(
                    dir,
                    config.clone(),
                    plan,
                    || Ok(open(dir)),
                    |_| Ok(()),
                )
                .await
            };
            sync(a.path(), &mut SyncPlan::default()).await.unwrap();
            let base = accept(&writer, a.path());
            let mut current = base;
            let db_path = "/app/pagehub/pagehub.db";
            let clock_path = "/app/pagehub/pagehub.sync.json";
            let original = files.lock().unwrap()[db_path].clone();
            sync(b.path(), &mut SyncPlan::default()).await.unwrap();
            let second = open(b.path());
            assert_eq!(accept(&second, b.path()), base);
            for sql in [
                "UPDATE items SET liked=1",
                "INSERT INTO reader_notes(item_id,body) SELECT id,'note' FROM items",
            ] {
                writer.execute_batch(sql).unwrap();
                let report = sync(a.path(), &mut automatic(&writer, a.path(), current))
                    .await
                    .unwrap();
                assert!(report.0.contains("增量上传"), "{report:?}");
                current = accept(&writer, a.path());
                assert_eq!(files.lock().unwrap()[db_path], original);
            }
            let good = files.lock().unwrap()[clock_path].clone();
            let mut clock: serde_json::Value = serde_json::from_slice(&good).unwrap();
            assert_eq!(clock["updates"].as_array().unwrap().len(), 2);
            clock["updated_ms"] = serde_json::json!(1);
            files
                .lock()
                .unwrap()
                .insert(clock_path.into(), Bytes::from(clock.to_string()));
            assert!(sync(b.path(), &mut automatic(&second, b.path(), base))
                .await
                .is_err());
            assert_eq!(crate::collection_clock(&second).unwrap(), base);
            files.lock().unwrap().insert(clock_path.into(), good);
            let empty = tempfile::tempdir().unwrap();
            assert_eq!(
                sync(empty.path(), &mut SyncPlan::default())
                    .await
                    .unwrap()
                    .1,
                Some(current)
            );
            assert_eq!(
                crate::list_notes_in_db(&open(empty.path()), None).unwrap()[0].body,
                "note"
            );
            second
                .execute_batch("UPDATE items SET title='my own title'")
                .unwrap();
            let mut merge = automatic(&second, b.path(), base);
            sync(b.path(), &mut merge).await.unwrap();
            assert!(
                merge.merged.is_some() && merge.staged_hash.is_some(),
                "{:?}",
                merge.conflict_reason
            );
            assert_eq!(
                second
                    .query_row("SELECT title FROM items WHERE liked=1", [], |r| r
                        .get::<_, String>(0))
                    .unwrap(),
                "my own title"
            );
            let mut manual = automatic(&writer, a.path(), current);
            manual.automatic = false;
            sync(a.path(), &mut manual).await.unwrap();
            let remote = files.lock().unwrap();
            assert_ne!(remote[db_path], original);
            let reset: serde_json::Value = serde_json::from_slice(&remote[clock_path]).unwrap();
            assert_eq!(reset["version"], 2);
            assert_eq!(reset["updated_ms"], current);
            assert!(reset.get("updates").is_none());
            server.abort();
        });
    }

    #[test]
    fn replicas_can_restore_and_continue_without_original() {
        tauri::async_runtime::block_on(async {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let png = b"\x89PNG\r\n\x1a\n";
            let image =
                crate::image_store::save(&dir, "pic".into(), "image/png".into(), png).unwrap();
            let db = || rusqlite::Connection::open(dir.join("local.db")).map_err(|e| e.to_string());
            {
                let conn = db().unwrap();
                crate::initialize_database(&conn).unwrap();
                crate::image_store::insert(&conn, crate::identity::ID1, &image).unwrap();
                conn.execute(
                    "INSERT INTO settings VALUES ('ai_system_prompt','device-only-prompt')",
                    [],
                )
                .unwrap();
                conn.execute("UPDATE sync_clock SET updated_ms=100", [])
                    .unwrap();
            }
            let files = Files::default();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = Router::new().fallback(any(dav)).with_state(files.clone());
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let mut items = vec![];
            for name in ["original", "first", "second"] {
                let config = Config {
                    url: format!("http://{addr}/{name}/"),
                    username: "u".into(),
                    password: name.into(),
                    mode: "push".into(),
                    allow_invalid_cert: false,
                };
                upsert(
                    &mut items,
                    Edit {
                        id: None,
                        name: name.into(),
                        enabled: true,
                        mode: "push".into(),
                    },
                    Some(config.clone()),
                    None,
                    None,
                    0,
                )
                .unwrap();
                crate::webdav::sync_location(
                    &dir,
                    config,
                    &mut if name == "original" {
                        SyncPlan::default()
                    } else {
                        SyncPlan::replica(100)
                    },
                    db,
                    |_| Ok(()),
                )
                .await
                .unwrap();
                let map = files.lock().unwrap();
                let base = format!("/{name}/app/pagehub");
                assert_eq!(map[&format!("{base}/assets/{}", image.hash)].as_ref(), png);
                let clock: serde_json::Value =
                    serde_json::from_slice(&map[&format!("{base}/pagehub.sync.json")]).unwrap();
                assert_eq!(clock["updated_ms"], 100);
                let marker = b"device-only-prompt";
                assert!(!map[&format!("{base}/pagehub.db")]
                    .windows(marker.len())
                    .any(|w| w == marker));
                assert_eq!(
                    clock["database_size"],
                    map[&format!("{base}/pagehub.db")].len()
                );
            }
            let id = items[2].id.clone();
            change(&mut items, &id, false).unwrap();
            assert!(change(&mut items, &id, true).is_err());
            assert_eq!(items[2].name, "original");
            save(&dir, &items[..1]).unwrap();
            let primary = load(&dir).unwrap().remove(0);
            let mut config = primary.dav.unwrap();
            config.mode = primary.mode;
            assert_eq!(config.mode, "bidirectional");
            fs::remove_file(dir.join("assets").join(&image.hash[..2]).join(&image.hash)).unwrap();
            db().unwrap()
                .execute("UPDATE sync_clock SET updated_ms=0", [])
                .unwrap();
            let mut startup = SyncPlan {
                startup: true,
                ..Default::default()
            };
            let interrupted =
                crate::webdav::sync_location(&dir, config.clone(), &mut startup, db, |p| {
                    assert!(p.is_none());
                    db()?
                        .execute("UPDATE sync_clock SET updated_ms=1", [])
                        .unwrap();
                    Ok(())
                })
                .await;
            assert_eq!(interrupted.unwrap_err(), LOCAL_CHANGED);
            assert_eq!(crate::collection_clock(&db().unwrap()).unwrap(), 1);
            db().unwrap()
                .execute("UPDATE sync_clock SET updated_ms=0", [])
                .unwrap();
            crate::webdav::sync_location(&dir, config.clone(), &mut SyncPlan::default(), db, |p| {
                assert!(p.is_none());
                Ok(())
            })
            .await
            .unwrap();
            assert_eq!(
                db().unwrap()
                    .query_row("SELECT updated_ms FROM sync_clock", [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                100
            );
            assert_eq!(
                db().unwrap()
                    .query_row(
                        "SELECT value FROM settings WHERE key='ai_system_prompt'",
                        [],
                        |r| r.get::<_, String>(0)
                    )
                    .unwrap(),
                "device-only-prompt"
            );
            assert_eq!(
                crate::image_store::refs(&db().unwrap(), Some(crate::identity::ID1)).unwrap()[0]
                    .bytes(&dir)
                    .await
                    .unwrap(),
                png
            );
            db().unwrap()
                .execute("UPDATE sync_clock SET updated_ms=200", [])
                .unwrap();
            let mut check = SyncPlan {
                startup: true,
                base: Some(100),
                ..Default::default()
            };
            crate::webdav::sync_location(&dir, config.clone(), &mut check, db, |_| {
                panic!("startup upload")
            })
            .await
            .unwrap();
            assert!(check.pending);
            let mut conflict = SyncPlan {
                base: Some(50),
                ..Default::default()
            };
            crate::webdav::sync_location(&dir, config.clone(), &mut conflict, db, |_| {
                panic!("conflict overwrite")
            })
            .await
            .unwrap();
            assert_eq!(conflict.conflict.unwrap().remote, 100);
            let result = crate::webdav::sync_location(
                &dir,
                config,
                &mut SyncPlan {
                    base: Some(100),
                    ..Default::default()
                },
                db,
                |p| {
                    assert!(p.is_some());
                    db()?
                        .execute("UPDATE sync_clock SET updated_ms=201", [])
                        .unwrap();
                    Ok(())
                },
            )
            .await
            .unwrap();
            assert_eq!(result.1, Some(200));
            assert_eq!(crate::collection_clock(&db().unwrap()).unwrap(), 201);
            record_sync(&dir, &items[0], Some(200), None).await.unwrap();
            let recorded = load(&dir).unwrap().remove(0);
            assert_eq!(recorded.synced_ms, Some(200));
            record_sync(&dir, &recorded, None, None).await.unwrap();
            let blocked = load(&dir).unwrap().remove(0);
            assert_eq!(blocked.synced_ms, Some(200));
            assert!(blocked.needs_verification);
            record_sync(&dir, &blocked, Some(200), None).await.unwrap();
            assert!(!load(&dir).unwrap()[0].needs_verification);
            let clock: serde_json::Value = serde_json::from_slice(
                &files.lock().unwrap()["/second/app/pagehub/pagehub.sync.json"],
            )
            .unwrap();
            assert_eq!(clock["updated_ms"], 200);
            server.abort();
            fs::remove_dir_all(dir).unwrap();
        });
    }
}
