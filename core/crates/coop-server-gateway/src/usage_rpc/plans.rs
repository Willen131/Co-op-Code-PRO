use super::*;

fn percent(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| (0.0..=100.0).contains(n))
}
pub(super) fn parse(id: &str, body: &Value) -> Option<(&'static str, Vec<Value>)> {
    let mut windows = Vec::new();
    let label = match id {
        "opencode-go" => {
            for (key, kind, duration) in [
                ("rolling", "session", 300),
                ("weekly", "weekly", 10080),
                ("monthly", "monthly", 0),
            ] {
                let meter = &body["usage"][key];
                let value = percent(&meter["percent"])?;
                let used = match meter["status"].as_str()? {
                    "ok" => value,
                    "rate-limited" => 100.,
                    _ => return None,
                };
                let mut item =
                    json!({"id":key,"kind":kind,"label":"OpenCode Go","usedPercent":used});
                if duration > 0 {
                    item["windowDurationMins"] = json!(duration);
                }
                if let Some(reset) = meter["resetsAt"].as_str() {
                    item["resetsAt"] = json!(reset);
                }
                windows.push(item);
            }
            "OpenCode Go"
        }
        "glm-plan-cn" | "glm-plan-global" => {
            for limit in body
                .get("limits")
                .unwrap_or(&body["data"]["limits"])
                .as_array()?
            {
                let key = limit["type"].as_str()?;
                if !matches!(key, "TOKENS_LIMIT" | "TIME_LIMIT") {
                    continue;
                }
                if windows.iter().any(|w| w["id"] == key) {
                    return None;
                }
                let tokens = key == "TOKENS_LIMIT";
                let mut item = json!({"id":key,"kind":if tokens{"session"}else{"monthly"},
                    "label":if tokens{"GLM"}else{"MCP"},"usedPercent":percent(&limit["percentage"])?});
                if tokens {
                    item["windowDurationMins"] = json!(300);
                }
                windows.push(item);
            }
            "GLM"
        }
        "minimax-plan-cn" | "minimax-plan-global" => {
            if body.get("base_resp").is_some_and(|v| v["status_code"] != 0) {
                return None;
            }
            for entry in body["model_remains"].as_array()? {
                let label = entry["model_name"].as_str()?.trim();
                if label.is_empty() || label.len() > 100 {
                    continue;
                }
                for (period, kind, end) in [
                    ("interval", "session", "end_time"),
                    ("weekly", "weekly", "weekly_end_time"),
                ] {
                    let field = |suffix: &str| &entry[format!("current_{period}_{suffix}")];
                    let status = field("status").as_i64();
                    let Some(total) = field("total_count").as_f64().filter(|n| *n > 0.) else {
                        continue;
                    };
                    if status == Some(3) {
                        continue;
                    }
                    let remaining = if status == Some(2) {
                        0.
                    } else if let Some(v) = percent(field("remaining_percent")) {
                        v
                    } else if let Some(n) = field("usage_count")
                        .as_f64()
                        .filter(|n| *n >= 0. && *n <= total)
                    {
                        100. * n / total
                    } else {
                        continue;
                    };
                    let mut item = json!({"id":format!("{label}-{kind}"),"label":label,"kind":kind,"usedPercent":100.-remaining});
                    if let Some(time) = entry[end]
                        .as_i64()
                        .filter(|n| *n > 0 && *n < 253402300800000)
                    {
                        item["resetsAt"] = json!(format_unix_secs_rfc3339(time / 1000));
                    }
                    if kind == "weekly" {
                        item["windowDurationMins"] = json!(10080);
                    } else if let (Some(start), Some(end)) =
                        (entry["start_time"].as_i64(), entry["end_time"].as_i64())
                        && end.saturating_sub(start) >= 60000
                    {
                        item["windowDurationMins"] = json!(end.saturating_sub(start) / 60000);
                    }
                    windows.push(item);
                }
            }
            "MiniMax"
        }
        _ => return None,
    };
    Some((label, windows))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinguishes_remaining_and_consumed_quota() -> std::result::Result<(), String> {
        let (_,windows)=parse("minimax-plan-cn",&json!({"model_remains":[{"model_name":"test","current_interval_total_count":100,"current_interval_usage_count":20}]})).ok_or("invalid plan")?;
        assert_eq!(windows[0]["usedPercent"], 80.);
        let (_, windows) = parse(
            "glm-plan-global",
            &json!({"limits":[{"type":"TOKENS_LIMIT","percentage":20}]}),
        )
        .ok_or("invalid plan")?;
        assert_eq!(windows[0]["usedPercent"], 20.);
        Ok(())
    }
}
