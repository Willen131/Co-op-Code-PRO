//! OpenCode replaces the whole session ruleset on PATCH.
use super::*;

fn effect_key(version: OpenCodeGeneration) -> &'static str {
    match version {
        V1 => "action",
        V2 => "effect",
    }
}

fn rules_key(version: OpenCodeGeneration) -> &'static str {
    match version {
        V1 => "permission",
        V2 => "permissions",
    }
}

fn baseline(version: OpenCodeGeneration, effect: &str) -> Value {
    match version {
        V1 => json!({"permission":"*", "pattern":"*", "action":effect}),
        V2 => json!({"action":"*", "resource":"*", "effect":effect}),
    }
}

pub(in super::super) fn skill_question(version: OpenCodeGeneration) -> Value {
    match version {
        V1 => json!({"permission":"skill", "pattern":"*", "action":"ask"}),
        V2 => json!({"action":"skill", "resource":"*", "effect":"ask"}),
    }
}

// Only the built-in skill loader can request a one-time read. Explicit
// denials come last, so they continue to override the question on resume.
pub(in super::super) fn session_rules(
    version: OpenCodeGeneration,
    effect: &str,
    previous: &Value,
    ask_skill: bool,
) -> Value {
    let mut result = resume(version, effect, previous);
    if effect == "deny"
        && ask_skill
        && let Some(rules) = result.as_array_mut()
    {
        rules.insert(1, skill_question(version));
    }
    result
}

// Preserve grants when resuming an interactive session. On a mode change
// replace our wildcard baseline, but retain any separate deny rules.
pub(in super::super) fn resume(
    version: OpenCodeGeneration,
    effect: &str,
    previous: &Value,
) -> Value {
    let first = baseline(version, effect);
    let Some(rules) = previous.as_array() else {
        return Value::Array(vec![first]);
    };
    if effect == "ask" && rules.first() == Some(&first) {
        return previous.clone();
    }
    let old_default = baseline(version, "deny");
    let mut next = vec![first];
    for (index, rule) in rules.iter().enumerate() {
        if rule[effect_key(version)] == "deny" && !(index == 0 && rule == &old_default) {
            next.push(rule.clone());
        }
    }
    Value::Array(next)
}

fn extend(
    version: OpenCodeGeneration,
    current: &Value,
    action: &str,
    patterns: &[Value],
) -> Option<Value> {
    let rules = current.as_array()?;
    if rules.first()? != &baseline(version, "ask") || rules.len() > 256 {
        return None;
    }
    // The last matching rule wins. Never append an allow after a deny.
    let mut insert = rules
        .iter()
        .position(|r| r[effect_key(version)] == "deny")
        .unwrap_or(rules.len());
    let mut updated = rules.clone();
    for pattern in patterns {
        let rule = match version {
            V1 => json!({"permission":action, "pattern":pattern, "action":"allow"}),
            V2 => json!({"action":action, "resource":pattern, "effect":"allow"}),
        };
        if !updated.contains(&rule) {
            if updated.len() >= 256 {
                return None;
            }
            updated.insert(insert, rule);
            insert += 1;
        }
    }
    Some(Value::Array(updated))
}

pub(super) async fn update(
    server: &Server,
    version: OpenCodeGeneration,
    cwd: &str,
    session: &str,
    action: &str,
    patterns: &[Value],
) -> Result {
    let (get, patch) = match version {
        V1 => (
            server
                .http
                .get(format!(
                    "{}/session/{}",
                    server.origin,
                    rpc::percent_encode_segment(session)
                ))
                .query(&[("directory", cwd)]),
            v1_request(server, rpc::v1_routes::session_update(session, Some(cwd))),
        ),
        V2 => (
            server.request(routes::session_get(session)),
            server.request(routes::session_update(session)),
        ),
    };
    let timeout = Duration::from_secs(5);
    let current = session_data(read_json(get.timeout(timeout)).await?);
    if current["id"] != session {
        return Err("OpenCode session changed".into());
    }
    let key = rules_key(version);
    let rules = extend(version, &current[key], action, patterns)
        .ok_or("OpenCode session rules unavailable")?;
    if current[key] != rules {
        send(patch.timeout(timeout).json(&json!({(key):rules}))).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_skill_questions_never_revive_grants_or_override_denials() {
        for version in [V1, V2] {
            let deny = baseline(version, "deny");
            let mut denied_skill = skill_question(version);
            denied_skill[effect_key(version)] = json!("deny");
            let prior = json!([baseline(version, "allow"), denied_skill]);
            let rules = session_rules(version, "deny", &prior, true);
            assert_eq!(rules, json!([deny, skill_question(version), denied_skill]));
            assert_eq!(session_rules(version, "deny", &rules, true), rules);
            assert_eq!(
                session_rules(version, "deny", &rules, false),
                json!([deny, denied_skill])
            );
        }
    }

    #[test]
    fn scoped_grants_preserve_denials_and_survive_interactive_resume() -> Result {
        for (version, action, denied, allow) in [
            (
                V1,
                "bash",
                json!({"permission":"bash","pattern":"echo secret","action":"deny"}),
                json!({"permission":"bash","pattern":"echo *","action":"allow"}),
            ),
            (
                V2,
                "shell",
                json!({"action":"shell","resource":"echo secret","effect":"deny"}),
                json!({"action":"shell","resource":"echo *","effect":"allow"}),
            ),
        ] {
            let current = json!([baseline(version, "ask"), denied]);
            let patterns = [json!("echo *")];
            let next = extend(version, &current, action, &patterns).ok_or("missing grant")?;
            assert_eq!(next, json!([current[0], allow, denied]));
            assert_eq!(
                extend(version, &next, action, &patterns),
                Some(next.clone())
            );
            assert_eq!(resume(version, "ask", &next), next);
            let restricted = resume(version, "deny", &next);
            assert_eq!(restricted, json!([baseline(version, "deny"), denied]));
            assert!(extend(version, &restricted, action, &patterns).is_none());
            assert!(extend(version, &Value::Null, action, &patterns).is_none());
        }
        Ok(())
    }
}
