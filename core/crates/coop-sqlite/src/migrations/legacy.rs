use super::Schema;
use crate::SqliteError;
use rusqlite::Connection;
use serde_json::{Value, json};

pub(super) fn upgrade(db: &Connection, version: i64) -> Result<(), SqliteError> {
    if version == 0 || version >= 54 || !db.table_exists("orchestration_events")? {
        return Ok(());
    }
    for line in include_str!("legacy.sql").lines() {
        let Some((prefix, sql)) = line.split_once(" */ ") else {
            return Err(SqliteError::from_sqlite_code(
                0,
                "invalid legacy migration statement",
            ));
        };
        let id = prefix
            .trim_start_matches("/* ")
            .parse::<i64>()
            .map_err(|e| SqliteError::from_sqlite_code(0, e.to_string()))?;
        if id <= version {
            continue;
        }
        if let Some(alter) = sql.strip_prefix("ALTER TABLE ")
            && let Some((table, column)) = alter.split_once(" ADD COLUMN ")
            && let Some((name, _)) = column.split_once(' ')
            && db.column_exists(table, name)?
        {
            continue;
        }
        db.execute_batch(sql)?;
    }
    Ok(())
}

fn normalize(raw: &str, timestamp: &str) -> Option<Value> {
    let link: Value = serde_json::from_str(raw).ok()?;
    let url = link["url"].as_str()?;
    let number = link["number"].as_u64()?;
    let mut repository = link["repository"].as_str()?.trim().to_lowercase();
    if repository.is_empty() || number == 0 || url.trim().is_empty() {
        return None;
    }
    let mut host = String::from("unknown");
    if let Some((_, address)) = url.split_once("://") {
        let mut parts = address.split('/');
        let authority = parts.next()?.rsplit('@').next()?.to_lowercase();
        host = authority.split(':').next()?.to_owned();
        let path = parts.collect::<Vec<_>>();
        if let Some(index) = path
            .iter()
            .position(|part| matches!(*part, "pulls" | "pullrequest"))
            && index >= 2
            && path.get(index + 1)?.parse::<u64>().ok()? == number
            && !matches!(host.as_str(), "git.cafe" | "staging.git.cafe")
        {
            let repo = path[..index].join("/").to_lowercase();
            if let Some(org) = host.strip_suffix(".visualstudio.com") {
                let repo = repo
                    .strip_prefix("defaultcollection/")
                    .map_or(repo.as_str(), |r| r);
                repository = format!("{org}/{repo}");
                host = "dev.azure.com".into();
            } else if path[index] == "pulls" || authority.contains(':') || host == "dev.azure.com" {
                host = authority;
                repository = repo;
            }
        }
    }
    Some(
        json!({"host":host,"repository":repository,"number":number,"url":url,
        "source":"manual","linkedAt":timestamp,"snapshot":null,"stack":null}),
    )
}

pub(super) fn links(db: &Connection, version: i64) -> rusqlite::Result<()> {
    if version < 50 {
        let mut stmt = db.prepare(
            "SELECT thread_id,linked_pull_request_json,updated_at
            FROM projection_threads WHERE linked_pull_request_json IS NOT NULL",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let time: String = row.get(2)?;
            if let Some(link) = normalize(&row.get::<_, String>(1)?, &time) {
                db.execute(
                    "INSERT OR IGNORE INTO projection_thread_pull_requests
                    (thread_id,host,repository,number,url,source,linked_at)
                    SELECT ?1,json_extract(?2,'$.host'),json_extract(?2,'$.repository'),
                    json_extract(?2,'$.number'),json_extract(?2,'$.url'),'manual',?3",
                    (id, link.to_string(), time),
                )?;
            }
        }
    }
    for (table, updated, filter) in [
        (
            "orchestration_v2_projection_threads",
            "updated_at",
            "thread_id>''",
        ),
        (
            "orchestration_events",
            "json_extract(payload_json,'$.updatedAt')",
            "application_event_version=2 AND aggregate_kind='thread' AND event_type LIKE 'thread.%'",
        ),
    ] {
        let mut stmt = db.prepare(&format!(
            "SELECT rowid,json_extract(payload_json,'$.linkedPullRequest'),{updated}
            FROM {table} WHERE {filter} AND json_valid(payload_json)
            AND json_type(payload_json,'$.pullRequests') IS NULL
            AND json_type(payload_json,'$.linkedPullRequest')='object'"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if let Some(link) = normalize(&row.get::<_, String>(1)?, &row.get::<_, String>(2)?) {
                db.execute(
                    &format!(
                        "UPDATE {table} SET payload_json=json_set(payload_json,
                    '$.pullRequests',json_array(json(?2))) WHERE rowid=?1"
                    ),
                    (row.get::<_, i64>(0)?, link.to_string()),
                )?;
            }
        }
    }
    Ok(())
}
