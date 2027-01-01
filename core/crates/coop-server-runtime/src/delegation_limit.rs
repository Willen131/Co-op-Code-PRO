use std::sync::LazyLock;

use coop_sqlite::SqliteError;
use rusqlite::Connection;

pub static MAX_ACTIVE_DELEGATED_TASKS_PER_THREAD: LazyLock<i64> = LazyLock::new(|| {
    let value = std::env::var("COOP_MAX_ACTIVE_DELEGATED_TASKS_PER_THREAD").ok();
    parse_limit(value.as_deref())
});

fn parse_limit(value: Option<&str>) -> i64 {
    value
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .unwrap_or(16)
        .clamp(1, 64)
}

/// Admission runs inside the receipt transaction. MCP uses the same check to explain a refusal.
pub fn delegation_limit_message(
    db: &Connection,
    thread_id: &str,
) -> Result<Option<String>, SqliteError> {
    let limit = *MAX_ACTIVE_DELEGATED_TASKS_PER_THREAD;
    let full: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents
         WHERE thread_id=?1 AND origin='app_owned' AND status IN ('pending','running','waiting')
         LIMIT 1 OFFSET ?2)",
        (thread_id, limit - 1),
        |row| row.get(0),
    )?;
    Ok(full.then(|| {
        format!(
            "Limit of {limit} active delegated tasks. Wait for completion or cancel a task first."
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::parse_limit;

    #[test]
    fn defaults_to_sixteen_and_clamps_numeric_overrides() {
        assert_eq!(parse_limit(None), 16);
        assert_eq!(parse_limit(Some("")), 16);
        assert_eq!(parse_limit(Some("invalid")), 16);
        assert_eq!(parse_limit(Some("-2")), 1);
        assert_eq!(parse_limit(Some("0")), 1);
        assert_eq!(parse_limit(Some(" 12 ")), 12);
        assert_eq!(parse_limit(Some("65")), 64);
    }
}
