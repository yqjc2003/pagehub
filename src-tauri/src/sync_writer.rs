//! Short, create-only publication leases. Readers and archive/image transfers
//! don't require a lease. Allow extra time for an outstanding HTTP request.
use std::time::Duration;

pub const BUSY: &str = "其他设备正在发布云端版本，已停止本次写入，请稍后重试";
pub const WINDOW: Duration = Duration::from_secs(1200);
const TTL: i64 = 1800;

pub fn ticket() -> String {
    format!(
        "PageHub/1/{}/{}",
        chrono::Utc::now().timestamp(),
        uuid::Uuid::new_v4()
    )
}

pub fn expired(data: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(data) else {
        return false;
    };
    let Some((stamp, id)) = text
        .strip_prefix("PageHub/1/")
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    uuid::Uuid::parse_str(id).is_ok()
        && stamp
            .parse::<i64>()
            .is_ok_and(|t| t > 0 && chrono::Utc::now().timestamp().saturating_sub(t) > TTL)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_known_expired_tickets_can_be_reclaimed() {
        assert!(!expired(ticket().as_bytes()));
        assert!(!expired(b"PageHub/1/1234/unknown"));
        assert!(!expired(b"unrelated file"));
        assert!(expired(
            format!("PageHub/1/1234/{}", uuid::Uuid::new_v4()).as_bytes()
        ));
    }
}
