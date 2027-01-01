use super::*;

fn text(data: &Value, key: &str) -> bool {
    data[key].as_str().is_some_and(|s| !s.trim().is_empty())
}

fn number(data: &Value) -> bool {
    data["number"]
        .as_u64()
        .is_some_and(|n| (1..=9_007_199_254_740_991).contains(&n))
}

fn source(data: &Value) -> bool {
    text(data, "url")
        && matches!(
            data["source"].as_str(),
            Some("agent" | "manual" | "created" | "stack" | "stack-dismissed")
        )
        && (data.get("repositoryWebUrl").is_none() || text(data, "repositoryWebUrl"))
}

fn state(data: &Value) -> bool {
    matches!(data["state"].as_str(), Some("open" | "closed" | "merged"))
}

fn snapshot(s: &Value) -> bool {
    let iso = |key: &str| {
        s[key]
            .as_str()
            .is_some_and(|v| v.contains('T') && crate::auth::time::db_expiry(v).is_some())
    };
    let author = &s["author"];
    state(s)
        && ["title", "headBranch", "baseBranch"]
            .iter()
            .all(|k| text(s, k))
        && s["isDraft"].is_boolean()
        && iso("syncedAt")
        && (s.get("updatedAt") == Some(&Value::Null) || iso("updatedAt"))
        && ["closedAt", "mergedAt"]
            .iter()
            .all(|k| s[k].is_null() || s[k].is_string())
        && ["additions", "deletions", "changedFiles"]
            .iter()
            .all(|k| s.get(*k).is_none_or(Value::is_u64))
        && (s["checksState"].is_null()
            || matches!(
                s["checksState"].as_str(),
                Some("passing" | "failing" | "pending")
            ))
        && (s["reviewDecision"].is_null()
            || matches!(
                s["reviewDecision"].as_str(),
                Some("approved" | "changes-requested" | "review-required")
            ))
        && (s.get("mergeability").is_none()
            || matches!(
                s["mergeability"].as_str(),
                Some("mergeable" | "conflicting" | "unknown")
            ))
        && s.get("rebaseRequired").is_none_or(Value::is_boolean)
        && (author.is_null()
            || (text(author, "login")
                && author.get("isBot").is_none_or(Value::is_boolean)
                && ["name", "avatarUrl"]
                    .iter()
                    .all(|k| author.get(*k).is_some_and(|v| v.is_null() || v.is_string()))))
}

impl ShellStore {
    pub(crate) fn dispatch_agent_link(
        &self,
        payload: &Value,
        caller: Value,
    ) -> Result<Value, GatewayError> {
        let _serial = self.mutations.lock();
        let mut cmd = decode(payload, &format_unix_secs_rfc3339(unix_now_secs()))?;
        let tid = cmd.thread_id.clone();
        let previous = self.sqlite.read(|db| {
            Ok(db.query_row("SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND deleted_at IS NULL",
                [&tid],|r|r.get::<_,String>(0))?)
        }).map_err(|_|bad("cannot read link state"))?;
        let before: Value =
            serde_json::from_str(&previous).map_err(|_| bad("invalid link state"))?;
        cmd.command.fields.insert("_agent".into(), caller);
        let result = self
            .sink
            .decide_and_commit(cmd)
            .map_err(|e| bad(e.to_string()))?;
        if !result.events.is_empty() {
            self.publish_thread_commit(&result, tid, false);
            self.after_commit(&result);
        }
        Ok(before)
    }
}

fn stack(data: &Value) -> bool {
    data.is_null()
        || (data["kind"] == "native"
            && number(data)
            && ["id", "url", "base"].iter().all(|k| text(data, k))
            && data["layers"].as_array().is_some_and(|layers| {
                layers
                    .iter()
                    .all(|v| number(v) && text(v, "headBranch") && state(v))
            }))
}

fn discovery(data: &Value) -> bool {
    let expected = &data["expected"];
    let linked = |v: &Value| {
        number(v)
            && ["projectId", "repository", "url"]
                .iter()
                .all(|k| text(v, k))
    };
    text(data, "projectId")
        && data["snapshotSequence"].as_i64().is_some_and(|n| n >= 0)
        && text(expected, "workspaceRoot")
        && ["branch", "worktreePath"]
            .iter()
            .all(|k| expected.get(*k) == Some(&Value::Null) || text(expected, k))
        && ["linkedPullRequest", "branchPullRequest"]
            .iter()
            .all(|k| expected.get(*k).is_some_and(|v| v.is_null() || linked(v)))
        && data
            .get("branchPullRequest")
            .is_some_and(|v| v.is_null() || linked(v))
        && data.get("linkedPullRequest").is_none_or(linked)
}

pub(super) fn decode(payload: &Value, now: &str) -> Result<CommandEnvelope, GatewayError> {
    let kind = required_str(payload, "type")?;
    let mut fields = serde_json::Map::new();
    let mut copy = |keys: &[&str]| {
        for &key in keys {
            if let Some(value) = payload.get(key) {
                let value = match value.as_str() {
                    Some(s) if matches!(key, "host" | "repository") => {
                        json!(s.trim().to_lowercase())
                    }
                    Some(s) => json!(s.trim()),
                    None => value.clone(),
                };
                fields.insert(key.to_owned(), value);
            }
        }
    };
    let valid = match kind.as_str() {
        "thread.issue.link" | "thread.issue.unlink" => {
            copy(&["tracker", "host", "scope", "key"]);
            let tracker = required_str(payload, "tracker")?;
            tracker.len() <= 64
                && tracker.starts_with(|c: char| c.is_ascii_lowercase())
                && tracker
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && ["host", "scope", "key"].iter().all(|k| text(payload, k))
                && (kind.ends_with(".unlink") || {
                    let keys = ["projectId", "url", "displayKey", "title", "source"];
                    copy(&keys);
                    keys.iter().all(|k| text(payload, k))
                        && matches!(payload["source"].as_str(), Some("agent" | "manual"))
                })
        }
        "thread.pull-request.sync" => {
            copy(&[
                "projectId",
                "snapshotSequence",
                "expected",
                "branchPullRequest",
                "linkedPullRequest",
            ]);
            discovery(payload)
        }
        _ => {
            copy(&["host", "repository", "number"]);
            text(payload, "host")
                && text(payload, "repository")
                && number(payload)
                && match kind.as_str() {
                    "thread.pull-request.link" => {
                        copy(&["url", "source", "repositoryWebUrl"]);
                        source(payload)
                    }
                    "thread.pull-request.unlink" => true,
                    "thread.pull-request-link.sync" => {
                        copy(&["snapshot", "stack"]);
                        snapshot(&payload["snapshot"]) && payload.get("stack").is_some_and(stack)
                    }
                    "thread.pull-request.watch" => {
                        copy(&["watching", "checksPending", "until", "link"]);
                        payload["watching"].is_boolean()
                            && payload.get("checksPending").is_none_or(Value::is_boolean)
                            && payload
                                .get("until")
                                .is_none_or(|v| v == "merged" || v == "checks")
                            && payload.get("link").is_none_or(source)
                    }
                    _ => false,
                }
        }
    };
    if !valid {
        return Err(bad(format!("invalid fields for {kind}")));
    }
    Ok(CommandEnvelope {
        command_id: required_str(payload, "commandId")?,
        thread_id: required_str(payload, "threadId")?,
        command: OrchestrationCommand {
            command_type: kind,
            fields,
        },
        occurred_at: now.into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })
}
