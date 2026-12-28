//! Decision rules for synchronizing one local database with one cloud database.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

pub const LOCAL_CHANGED: &str = "同步期间本地数据发生变化，请重试";
pub const REPLICA_UNCONFIRMED: &str = "从库未经确认或已被其他设备修改，已停止覆盖及自动重试。请点「立即备份」核对旧快照，或设为主库核对并合并数据。";
static EDITING: AtomicBool = AtomicBool::new(false);

#[tauri::command]
pub fn cloud_editing(editing: bool) {
    EDITING.store(editing, Ordering::SeqCst);
}

pub fn check_idle() -> Result<(), String> {
    if EDITING.load(Ordering::SeqCst) {return Err(LOCAL_CHANGED.into())}
    Ok(())
}

pub fn check_restore(observer: &rusqlite::Connection, version: i64) -> Result<(), String> {
    check_idle()?;
    if crate::database_version(observer).map_err(|e| e.to_string())? != version
    {
        return Err(LOCAL_CHANGED.into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub struct Conflict {
    #[serde(default)]
    pub proof: Option<[u8;32]>,
    pub local: i64,
    pub remote: i64,
    pub base: Option<i64>,
}

#[derive(Deserialize)]
pub struct Resolution {
    pub id: String,
    pub versions: Conflict,
    pub keep_local: bool,
}

#[derive(Default)]
pub struct SyncPlan {
    pub replica_state: Option<String>,
    pub replica_can_confirm: bool,
    pub replica_confirmation: Option<Conflict>,
    pub replica_conflict: Option<Conflict>,
    pub same_content: bool,
    pub authorization_recheck: bool,
    pub base_state: Option<String>,
    pub accepted: Option<String>,
    pub retry: Option<std::path::PathBuf>,
    pub retry_result: Option<(i64,String)>,
    pub proof: Option<[u8;32]>,
    pub mismatch: bool,
    pub cut: Option<crate::sync_delta::Cut>,
    pub ancestor: Option<std::path::PathBuf>,
    pub merged: Option<(i64,String)>,
    pub publishing: Option<String>,
    pub staged_hash: Option<String>,
    pub checkpoint: Option<String>,
    pub archived: bool,
    pub conflict_reason: Option<String>,
    pub replica: Option<i64>,
    pub started: Option<i64>,
    pub base: Option<i64>,
    pub startup: bool,
    pub automatic: bool,
    pub resolution: Option<Resolution>,
    pub conflict: Option<Conflict>,
    pub pending: bool,
}

impl SyncPlan {
    pub fn can_skip(&self, db:&rusqlite::Connection, record:&serde_json::Value) -> bool {
        self.resolution.is_none() && self.retry.is_none() &&
            crate::sync_pair::state(record).is_some_and(|state|
                crate::sync_delta::fingerprint(db).is_ok_and(|v|v==state))
    }

    pub fn inspect(&mut self, db:&rusqlite::Connection, local:i64, remote:i64, state:String) -> Result<(),String> {
        let ours=crate::sync_delta::fingerprint(db).map_err(|e|e.to_string())?;
        let proof=ring::digest::digest(&ring::digest::SHA256,format!("{ours}:{state}").as_bytes());
        self.proof=Some(proof.as_ref().try_into().unwrap());
        if self.resolution.as_ref().is_some_and(|r| r.versions.proof!=self.proof) {
            return Err("同步内容已变化，请重新检查后再选择".into());
        }
        // A lost response may have hidden a successful publication. Edits
        // made after that publication now have a confirmed cloud base.
        if self.retry_result.as_ref().is_some_and(|(t,s)| *t==remote && *s==state) {
            self.base=Some(remote);
            self.base_state=Some(state.clone());
        }
        self.same_content = ours == state;
        self.mismatch=if local==remote {ours!=state} else {
            self.base_state.as_ref().is_some_and(|base|
                (self.base==Some(remote) && *base!=state) || (self.base==Some(local) && *base!=ours))
        };
        self.accepted=Some(state);
        Ok(())
    }

    pub fn upload_state(&mut self, path:&std::path::Path)->Result<String,String>{
        let state=crate::sync_pair::file_state(path)?;
        if self.replica_state.as_ref().is_some_and(|expected| *expected!=state) {
            return Err(LOCAL_CHANGED.into());
        }
        self.accepted=Some(state.clone());
        Ok(state)
    }
    pub fn replica(time: i64) -> Self {
        Self {
            replica: Some(time),
            ..Self::default()
        }
    }

    // Two different machines can make edits in the same millisecond.
    pub fn both_changed(&self, local: i64, remote: i64, mode: &str) -> bool {
        self.replica.is_none() && mode == "bidirectional"
            && !(local==remote && self.proof.is_some() && !self.mismatch)
            && self.base.is_some_and(|base| local > base && remote > base)
    }

    pub fn delta_base(&self, mode:&str, local:i64) -> Option<i64> {
        if mode=="push" || self.replica.is_some() || self.resolution.is_some() || self.publishing.is_some() || self.retry.is_some() {
            return None;
        }
        self.base.filter(|base| *base==local || (mode=="bidirectional" && self.ancestor.is_some() && !self.startup && *base<local))
    }

    pub fn compact(&self, batch:Option<&crate::sync_batch::Batch>) -> bool {
        batch.is_some_and(|b|!self.startup && (self.replica.is_some() || !self.automatic || b.due()))
    }

    pub fn verify_publish(&self, path:&std::path::Path) -> Result<(),String> {
        if let Some(expected)=&self.publishing {
            if crate::sync_merge::file_hash(path)?!=*expected {return Err(LOCAL_CHANGED.into())}
        }
        Ok(())
    }

    pub fn decision(
        &mut self,
        local: i64,
        remote: Option<i64>,
        mode: &str,
        legacy: bool,
    ) -> Result<Option<SyncDecision>, String> {
        if self
            .replica
            .or(self.started)
            .is_some_and(|time| time != local)
        {
            return Err(LOCAL_CHANGED.into());
        }
        if self.publishing.is_some() && (self.base!=remote || remote.is_none_or(|t| t>=local)) {
            return Err(LOCAL_CHANGED.into());
        }
        let mut action = decide(local, remote, remote.is_some())?;
        if self.authorization_recheck && remote.is_none() {
            return Err("重新授权后未找到原网盘备份，请确认原账号或添加新的备份位置".into());
        }
        if self.authorization_recheck && self.replica.is_none() && !self.same_content &&
            !(self.base == remote && self.base_state.is_some() && self.base_state == self.accepted) {
            let versions = Conflict { proof: self.proof, local, remote: remote.unwrap(), base: self.base };
            if !self.resolution.as_ref().is_some_and(|r| r.versions == versions && self.proof.is_some()) {
                self.conflict = Some(versions);
                self.conflict_reason = Some("重新授权后无法验证原网盘版本，请核对账号和两端资料".into());
                return Ok(None);
            }
            action = if self.resolution.as_ref().unwrap().keep_local { SyncDecision::Upload } else { SyncDecision::Download };
        }
        if let Some(choice) = self.replica_confirmation {
            // Only a fresh, user-confirmed Baidu replica check may archive and
            // replace an unconfirmed older/equal cloud backup. Never restore it.
            if self.replica.is_none() || !self.replica_can_confirm || self.automatic || mode != "push"
                || remote != Some(choice.remote) || choice.local != local || choice.base != self.base
                || choice.remote > local || self.proof.is_none() || choice.proof != self.proof {
                return Err("从库内容或本机版本已变化，请重新核对后再确认".into());
            }
            return Ok(Some(SyncDecision::Upload));
        }
        if let Some(remote_time) = remote.filter(|&t| self.replica.is_some() && t <= local) {
            // Timestamp alone is not proof. Identical logical content or the
            // exact last acknowledged remote version is sufficient.
            let known = self.base==remote && self.base_state.is_some() && self.base_state==self.accepted;
            let identical = self.proof.is_some() && self.same_content;
            if !identical && (self.mismatch || (remote_time != local && !known)) {
                if self.replica_can_confirm && self.proof.is_some() {
                    self.replica_conflict = Some(Conflict { proof: self.proof, local, remote: remote_time, base: self.base });
                }
                return Err(REPLICA_UNCONFIRMED.into());
            }
        }
        // A first sync between two populated libraries has no common ancestor.
        // A replica, by contrast, is a one-way backup and never restores locally.
        if let Some(remote) = remote.filter(|&t| self.replica.is_none() && (t != local || self.mismatch || self.both_changed(local,t,mode))) {
            let versions = Conflict {
                proof:self.proof,
                local,
                remote,
                base: self.base,
            };
            let diverged = self.mismatch || match self.base {
                Some(base) => (local != base && remote != base) || remote < base || local < base,
                None => local != 0 && remote != 0,
            };
            if diverged && allow_mode(action, mode)?.is_some() {
                match &self.resolution {
                    Some(choice) if choice.versions == versions => {
                        action = if choice.keep_local {
                            SyncDecision::Upload
                        } else {
                            SyncDecision::Download
                        };
                    }
                    None if self.both_changed(local,remote,mode) && self.ancestor.is_some() && !legacy => {
                        if self.startup {
                            self.pending = true;
                            return Ok(None);
                        }
                        self.conflict = Some(versions);
                        return Ok(Some(SyncDecision::Merge));
                    }
                    _ => {
                        if self.mismatch {
                            self.conflict_reason=Some("更新时间相同但资料库内容不同".into());
                        }
                        self.conflict = Some(versions);
                        return Ok(None);
                    }
                }
            }
        }
        if self.resolution.as_ref().is_some_and(|r| {
            Some(r.versions.remote) != remote
                || r.versions.local != local
                || r.versions.base != self.base
        }) {
            return Err("同步版本已变化，请重新检查后再选择".into());
        }
        let action = allow_mode(upgrade_snapshot(action, legacy, mode), mode)?;
        if self.startup && action == Some(SyncDecision::Upload) {
            self.pending = true;
            return Ok(None);
        }
        Ok(action)
    }
}

pub fn dated_archive_path(path: &str, updated_ms: i64, suffix: &str) -> Result<String, String> {
    let (stem, extension) = path.rsplit_once('.').ok_or("备份文件名无效")?;
    let modified = chrono::DateTime::from_timestamp_millis(updated_ms).ok_or("备份更新时间无效")?;
    let date = modified.with_timezone(&chrono::Local).format("%Y%m%d_%H%M%S").to_string();
    Ok(format!("{stem}_{date}{suffix}.{extension}"))
}

pub fn snapshot_clock(time: i64, size: u64, digest: ring::digest::Digest) -> serde_json::Value {
    let hash = digest
        .as_ref().iter().map(|v| format!("{v:02x}")).collect::<String>();
    serde_json::json!({"version":2,"updated_ms":time,"database_size":size,"database_sha256":hash})
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncDecision { Upload, Download, Merge, Unchanged }

/// Timestamps are UTC milliseconds. A missing cloud file is distinct from a
/// missing timestamp on an existing file: the latter must stop synchronization.
pub(crate) fn decide(local: i64, remote: Option<i64>, cloud_file_exists: bool) -> Result<SyncDecision, &'static str> {
    if local < 0 { return Err("本地更新时间无效"); }
    match (cloud_file_exists, remote) {
        (false, None) => Ok(SyncDecision::Upload),
        (false, Some(_)) => Err("云端时间记录与数据库文件不一致"),
        (true, None) => Err("云端数据库缺少更新时间"),
        (true, Some(value)) if value < 0 => Err("云端更新时间无效"),
        (true, Some(value)) if local > value => Ok(SyncDecision::Upload),
        (true, Some(value)) if local < value => Ok(SyncDecision::Download),
        (true, Some(_)) => Ok(SyncDecision::Unchanged),
    }
}

/// Republish equal legacy snapshots without advancing the collection clock.
pub fn upgrade_snapshot(decision: SyncDecision, legacy: bool, mode: &str) -> SyncDecision {
    if legacy && mode != "pull" && decision == SyncDecision::Unchanged {
        SyncDecision::Upload
    } else {
        decision
    }
}

/// Restrict synchronization to the configured direction. A blocked direction never overwrites either side.
pub(crate) fn allow_mode(decision: SyncDecision, mode: &str) -> Result<Option<SyncDecision>, &'static str> {
    if !matches!(mode, "pull" | "push" | "bidirectional") { return Err("同步方向无效"); }
    if (mode == "pull" && decision == SyncDecision::Upload) || (mode == "push" && decision == SyncDecision::Download) { Ok(None) } else { Ok(Some(decision)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_checks_only_and_only_restores_an_unchanged_library() {
        let plan = || SyncPlan {
            startup: true,
            base: Some(10),
            ..Default::default()
        };
        for remote in [None, Some(10)] {
            let mut check = plan();
            assert_eq!(check.decision(20, remote, "bidirectional", false), Ok(None));
            assert!(check.pending);
        }
        assert_eq!(
            plan().decision(10, Some(20), "bidirectional", false),
            Ok(Some(SyncDecision::Download))
        );
        assert_eq!(plan().decision(10, Some(20), "push", false), Ok(None));
        assert_eq!(
            plan().decision(10, Some(10), "bidirectional", false),
            Ok(Some(SyncDecision::Unchanged))
        );
        let mut legacy = plan();
        assert_eq!(
            legacy.decision(10, Some(10), "bidirectional", true),
            Ok(None)
        );
        assert!(legacy.pending);
    }

    #[test]
    fn conflict_requires_a_choice_bound_to_the_observed_versions() {
        for base in [None, Some(10)] {
            let mut plan = SyncPlan {
                base,
                ..Default::default()
            };
            assert_eq!(
                plan.decision(20, Some(30), "bidirectional", false),
                Ok(None)
            );
            let versions = plan.conflict.take().unwrap();
            plan.resolution = Some(Resolution {
                id: "primary".into(),
                versions,
                keep_local: true,
            });
            assert_eq!(
                plan.decision(20, Some(30), "bidirectional", false),
                Ok(Some(SyncDecision::Upload))
            );
            assert_eq!(
                plan.decision(20, Some(31), "bidirectional", false),
                Ok(None)
            );
            assert_eq!(plan.conflict.unwrap().remote, 31);
            assert!(plan.decision(20, None, "bidirectional", false).is_err());
        }
        let mut plan = SyncPlan {
            base: Some(10),
            ..Default::default()
        };
        assert_eq!(
            plan.decision(30, Some(20), "bidirectional", false),
            Ok(None)
        );
        assert!(plan.conflict.is_some());
    }

    #[test]
    fn checks_the_live_version_before_deciding_and_keeps_replicas_one_way() {
        let mut plan = SyncPlan {
            started: Some(20),
            base: Some(20),
            ..Default::default()
        };
        assert_eq!(
            plan.decision(21, Some(22), "bidirectional", false),
            Err(LOCAL_CHANGED.into())
        );
        let mut replica=SyncPlan::replica(21);
        assert!(replica.decision(21, Some(20), "push", false).is_err());
        replica.base=Some(20);
        replica.base_state=Some("confirmed".into());
        replica.accepted=Some("other".into());
        assert!(replica.decision(21, Some(20), "push", false).is_err());
        replica.accepted=replica.base_state.clone();
        assert!(replica.decision(21, Some(19), "push", false).is_err());
        assert_eq!(replica.decision(21, Some(20), "push", false),Ok(Some(SyncDecision::Upload)));
        assert_eq!(
            SyncPlan::replica(21).decision(21, Some(22), "push", false),
            Ok(None)
        );
        assert_eq!(
            SyncPlan::replica(21).decision(22, Some(20), "push", false),
            Err(LOCAL_CHANGED.into())
        );
    }
    #[test]
    fn unconfirmed_baidu_replica_requires_fresh_manual_proof_and_never_downloads() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        crate::initialize_database(&db).unwrap();
        let local_state = crate::sync_delta::fingerprint(&db).unwrap();
        let setup = |remote: i64, state: String| {
            let mut plan=SyncPlan::replica(20);
            plan.replica_can_confirm=true;
            plan.inspect(&db, 20, remote, state).unwrap();
            plan
        };
        let mut same = setup(10, local_state.clone());
        assert_eq!(same.decision(20,Some(10),"push",false),Ok(Some(SyncDecision::Upload)));
        let mut unknown = setup(10, "other-state".into());
        assert_eq!(unknown.decision(20,Some(10),"push",false),Err(REPLICA_UNCONFIRMED.into()));
        let choice=unknown.replica_conflict.unwrap();
        assert!(choice.proof.is_some());
        for remote in [11, 30] {
            let mut changed=setup(remote,"other-state".into());
            changed.replica_confirmation=Some(choice);
            assert!(changed.decision(20,Some(remote),"push",false).is_err());
        }
        let mut changed=setup(10,"new-state".into());
        changed.replica_confirmation=Some(choice);
        assert!(changed.decision(20,Some(10),"push",false).is_err());
        let mut automatic=setup(10,"other-state".into());
        automatic.replica_confirmation=Some(choice);
        automatic.automatic=true;
        assert!(automatic.decision(20,Some(10),"push",false).is_err());
        let mut non_baidu=setup(10,"other-state".into());
        non_baidu.replica_confirmation=Some(choice);
        non_baidu.replica_can_confirm=false;
        assert!(non_baidu.decision(20,Some(10),"push",false).is_err());
        unknown.replica_confirmation=Some(choice);
        assert_eq!(unknown.decision(20,Some(10),"push",false),Ok(Some(SyncDecision::Upload)));
        let mut newer=setup(30,"other-state".into());
        assert_eq!(newer.decision(20,Some(30),"push",false),Ok(None));
        assert!(newer.replica_conflict.is_none());
    }
    #[test]
    fn token_rotation_never_restores_an_unverified_new_account() {
        let db=rusqlite::Connection::open_in_memory().unwrap();
        crate::initialize_database(&db).unwrap();
        let local=crate::sync_delta::fingerprint(&db).unwrap();
        let mut plan=SyncPlan { base:Some(20), base_state:Some(local), authorization_recheck:true, ..Default::default() };
        plan.inspect(&db,20,30,"different-account".into()).unwrap();
        assert_eq!(plan.decision(20,Some(30),"bidirectional",false),Ok(None));
        assert!(plan.conflict.is_some());
        assert!(plan.decision(20,None,"bidirectional",false).is_err());
        let mut replica=SyncPlan { authorization_recheck:true, ..SyncPlan::replica(20) };
        assert!(replica.decision(20,None,"push",false).is_err());
    }
    #[test]
    fn chooses_newer_side() {
        assert_eq!(decide(2, Some(1), true), Ok(SyncDecision::Upload));
        assert_eq!(decide(1, Some(2), true), Ok(SyncDecision::Download));
        assert_eq!(decide(2, Some(2), true), Ok(SyncDecision::Unchanged));
        assert_eq!(decide(2, None, false), Ok(SyncDecision::Upload));
    }
    #[test]
    fn restricts_sync_direction() {
        assert_eq!(allow_mode(SyncDecision::Upload, "pull"), Ok(None));
        assert_eq!(allow_mode(SyncDecision::Download, "push"), Ok(None));
        assert_eq!(allow_mode(SyncDecision::Upload, "push"), Ok(Some(SyncDecision::Upload)));
        assert_eq!(allow_mode(SyncDecision::Download, "pull"), Ok(Some(SyncDecision::Download)));
        assert!(allow_mode(SyncDecision::Upload, "unknown").is_err());
    }
    #[test]
    fn rejects_inconsistent_metadata() {
        assert!(decide(1, None, true).is_err());
        assert!(decide(1, Some(2), false).is_err());
        assert!(decide(-1, Some(2), true).is_err());
        assert!(decide(1, Some(-2), true).is_err());
    }
}
