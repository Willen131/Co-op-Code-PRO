use super::*;

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|v| v.is_finite())
}

fn amounts(id: &str, v: &Value) -> Option<Value> {
    let spend = matches!(id, "openai" | "anthropic" | "xai");
    let mut totals = BTreeMap::<String, f64>::new();
    let mut add = |currency: &str, value: f64| -> Option<()> {
        if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_alphabetic()) {
            return None;
        }
        let entry = totals.entry(currency.to_ascii_uppercase()).or_default();
        *entry += value;
        entry.is_finite().then_some(())
    };
    match id {
        "openrouter" => add(
            "USD",
            number(&v["data"]["total_credits"])? - number(&v["data"]["total_usage"])?,
        )?,
        "deepseek" => {
            for row in v["balance_infos"].as_array()? {
                add(row["currency"].as_str()?, number(&row["total_balance"])?)?;
            }
        }
        "novita" => add("USD", number(&v["cashBalance"])? / 10000.)?,
        "kimi-cn" | "kimi-global" if v["code"] == 0 && v["status"] == true => add(
            if id == "kimi-cn" { "CNY" } else { "USD" },
            number(&v["data"]["available_balance"])?,
        )?,
        "minimax-cn" | "minimax-global"
            if v.get("base_resp").is_none_or(|r| r["status_code"] == 0) =>
        {
            add(
                if id == "minimax-cn" { "CNY" } else { "USD" },
                number(&v["available_amount"])?,
            )?
        }
        "vercel-ai-gateway" | "aimlapi" => {
            return Some(json!([{"kind":"credits","amount":number(&v["balance"])?}]));
        }
        "openai" if v["has_more"] == false => {
            for row in v["data"].as_array()? {
                for result in row["results"].as_array()? {
                    let a = &result["amount"];
                    add(a["currency"].as_str()?, number(&a["value"])?)?;
                }
            }
        }
        "anthropic" if v["has_more"] == false => {
            for row in v["data"].as_array()? {
                let a = &row["cost"];
                add(a["currency"].as_str()?, number(&a["amount"])? / 100.)?;
            }
        }
        "xai" if v["limitReached"] != true => {
            for entry in v["timeSeries"].as_array()? {
                for point in entry["dataPoints"].as_array()? {
                    add("USD", number(&point["values"][0])?)?;
                }
            }
        }
        _ => return None,
    }
    if totals.is_empty() {
        if !spend {
            return None;
        }
        totals.insert("USD".into(), 0.);
    }
    Some(Value::Array(totals.into_iter().map(|(currency,amount)|json!({"currency":currency,"amount":amount,"kind":if spend{"spend7d"}else{"balance"}})).collect()))
}

pub(super) async fn read(
    id: &str,
    key: &[u8],
    settings: &Value,
    snapshot: &mut Value,
) -> &'static str {
    let Ok(secret) = std::str::from_utf8(key) else {
        return "invalidCredentials";
    };
    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(12))
        .build()
    else {
        return "unavailable";
    };
    let now = unix_now_secs();
    let start = (now / 86400 - 6) * 86400;
    let req=match id{
        "openai"=>client.get(format!("https://api.openai.com/v1/organization/costs?bucket_width=1d&limit=7&start_time={start}")),
        "anthropic"=>client.get("https://api.anthropic.com/v1/organizations/analytics/cost")
            .query(&[("starting_at",format_unix_secs_rfc3339(start)),("ending_at",format_unix_secs_rfc3339(now)),("time_bucket_width","1d".into()),("limit","7".into())])
            .header("anthropic-version","2026-10-21").header("anthropic-beta","analytics-usage-cost-2026-08-24"),
        "deepseek"=>client.get("https://api.deepseek.com/user/balance"),
        "openrouter"=>client.get("https://openrouter.ai/api/v1/credits"),
        "kimi-cn"=>client.get("https://api.moonshot.cn/v1/users/me/balance"),
        "kimi-global"=>client.get("https://api.moonshot.ai/v1/users/me/balance"),
        "minimax-cn"=>client.get("https://api.minimaxi.com/account/query_balance"),
        "minimax-global"=>client.get("https://api.minimax.io/account/query_balance"),
        "vercel-ai-gateway"=>client.get("https://ai-gateway.vercel.sh/v1/credits").header("ai-gateway-protocol-version","0.0.1").header("ai-gateway-auth-method","api-key"),
        "aimlapi"=>client.get("https://api.aimlapi.com/v1/billing/balance"),
        "novita"=>client.get("https://api.novita.ai/openapi/v1/billing/balance/detail"),
        "xai"=>{
            let Some(team)=settings["xaiTeamId"].as_str().filter(|s|s.len()<=80&&!s.is_empty()&&s.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_')) else{return "missingTeam"};
            let time=|t|format_unix_secs_rfc3339(t).trim_end_matches('Z').replace('T'," ");
            client.post(format!("https://management-api.x.ai/v1/billing/teams/{team}/usage")).json(&json!({"analyticsRequest":{
                "timeRange":{"startTime":time(start),"endTime":time(now),"timezone":"Etc/GMT"},"timeUnit":"TIME_UNIT_DAY",
                "values":[{"name":"usd","aggregation":"AGGREGATION_SUM"}],"groupBy":[],"filters":[]}}))
        }
        "minimax-plan-cn"=>client.get("https://www.minimaxi.com/v1/token_plan/remains"),
        "minimax-plan-global"=>client.get("https://www.minimax.io/v1/token_plan/remains"),
        "opencode-go"=>client.get("https://opencode.ai/inference/go/v1/usage"),
        "glm-plan-cn"=>client.get("https://open.bigmodel.cn/api/monitor/usage/quota/limit"),
        "glm-plan-global"=>client.get("https://api.z.ai/api/monitor/usage/quota/limit"),
        _=>return "unsupported"
    };
    let req = if id == "anthropic" {
        req.header("x-api-key", secret)
    } else if id.starts_with("glm-plan-") {
        req.header("Authorization", secret)
    } else {
        req.bearer_auth(secret)
    };
    let Ok(mut response) = req.send().await else {
        return "unavailable";
    };
    match response.status().as_u16() {
        401 | 403 => return "invalidCredentials",
        429 => return "rateLimited",
        200..=299 => {}
        _ => return "unavailable",
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(None) => break,
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= 2 * 1024 * 1024 => {
                bytes.extend_from_slice(&chunk)
            }
            _ => return "invalidResponse",
        }
    }
    let Ok(document) = serde_json::from_slice::<Value>(&bytes) else {
        return "invalidResponse";
    };
    if PLANS.contains(&id) {
        let Some((label, windows)) = plans::parse(id, &document) else {
            return "invalidResponse";
        };
        if windows.is_empty() {
            return "noLimits";
        }
        snapshot["accounts"] = json!([{"id":id,"label":label,"checkedAt":format_unix_secs_rfc3339(now),"windows":windows,"status":"ok"}]);
        return "ok";
    }
    let Some(data) = amounts(id, &document) else {
        return "invalidResponse";
    };
    snapshot["amounts"] = data;
    "ok"
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalizes_billing_units_and_rejects_truncated_costs() {
        assert_eq!(
            amounts(
                "anthropic",
                &json!({"has_more":false,"data":[{"cost":{"currency":"USD","amount":"134"}}]})
            ),
            Some(json!([{"currency":"USD","amount":1.34,"kind":"spend7d"}]))
        );
        assert!(amounts("openai", &json!({"has_more":true,"data":[]})).is_none());
        assert_eq!(
            amounts(
                "openrouter",
                &json!({"data":{"total_credits":18.5,"total_usage":8}})
            ),
            Some(json!([{"currency":"USD","amount":10.5,"kind":"balance"}]))
        );
        assert!(
            amounts(
                "deepseek",
                &json!({"balance_infos":[{"currency":"CNY","total_balance":"NaN"}]})
            )
            .is_none()
        );
    }
}
