//! Whole-file restores must exclude every SQLite writer, including other processes.
use crate::sync_decision::{check_restore, LOCAL_CHANGED};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, ErrorCode, TransactionBehavior,
};

fn restore_error(error: rusqlite::Error) -> String {
    match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => LOCAL_CHANGED.into(),
        _ => format!("数据库还原失败：{error}"),
    }
}

// Use the original observer as destination: data_version is connection-local.
// The backup API requires autocommit on the destination. EXCLUSIVE locking_mode
// keeps the file lock across COMMIT until this short-lived connection closes.
fn lock_destination(db: &mut Connection, version: i64) -> Result<(), String> {
    let mode: String = db
        .query_row("PRAGMA main.locking_mode=EXCLUSIVE", [], |r| r.get(0))
        .map_err(restore_error)?;
    if mode != "exclusive" {
        return Err("无法锁定本地数据库，已取消还原".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Exclusive)
        .map_err(restore_error)?;
    check_restore(&tx, version)?;
    tx.commit().map_err(restore_error)?;
    check_restore(db, version)
}

// Call only after staging and a successful safety backup. The version was
// sampled before that backup, so any intervening commit invalidates both.
pub fn replace(db: &mut Connection, version: i64, staged: &Connection) -> Result<(), String> {
    lock_destination(db, version)?;
    let copy = Backup::new(staged, db).map_err(restore_error)?;
    match copy.step(-1).map_err(restore_error)? {
        StepResult::Done => Ok(()),
        _ => Err(LOCAL_CHANGED.into()),
    }
}

pub fn cloud(mut observer: Connection, version: i64, staged: &Connection) -> Result<(), String> {
    crate::local_backup::preserve_ai(staged, &observer)?;
    replace(&mut observer, version, staged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync_delta::tests::open;
    use std::time::Duration;

    #[test]
    fn other_connection_cannot_commit_between_final_check_and_backup() {
        let dir = tempfile::tempdir().unwrap();
        let mut observer = open(dir.path());
        let writer = Connection::open(dir.path().join("pagehub.sqlite3")).unwrap();
        writer.busy_timeout(Duration::ZERO).unwrap();
        let version = crate::database_version(&observer).unwrap();
        lock_destination(&mut observer, version).unwrap();
        assert!(observer.is_autocommit());
        let insert = || writer.execute("INSERT INTO items(title) VALUES('saved')", []);
        assert_eq!(
            insert().unwrap_err().sqlite_error_code(),
            Some(ErrorCode::DatabaseBusy)
        );
        drop(observer);
        assert_eq!(insert().unwrap(), 1);
    }
}
