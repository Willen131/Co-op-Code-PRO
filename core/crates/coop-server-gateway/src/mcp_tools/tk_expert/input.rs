use super::{Value, invalid, json};
use coop_mcp::McpError;

pub(super) fn properties() -> Value {
    let text = |limit: usize| json!({"type":"string","minLength":1,"maxLength":limit});
    let list = |items: Value, max: usize| json!({"type":"array","items":items,"maxItems":max});
    let object = |properties: Value, required: &[&str]| json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
    let purpose = json!({"enum":["research","analysis"]});
    let query = object(
        json!({"delegate_run_id":text(256),"after_revision":{"type":"integer","minimum":0},
        "wait_ms":{"type":"integer","minimum":0,"maximum":60000}}),
        &["delegate_run_id"],
    );
    let task = object(
        json!({"objective":text(12000),"purpose":purpose,"display_title":text(64),
        "constraints":list(text(256),12),"output_contract":text(2000),"search_query":text(500),
        "official_urls":list(text(2048),5)}),
        &["objective"],
    );
    let routing = object(
        json!({"specialist":text(64),"effort":{"enum":["low","medium","high"]},
        "session_mode":{"enum":["fresh","retained"]},"delegate_session_id":text(256)}),
        &[],
    );
    let policy = object(
        json!({"access":{"enum":["read_only","workspace_write"]},
        "allowed_tools":list(json!({"enum":["read_file","git_diff","search_public","fetch_official","write_file"]}),5),
        "max_context_chars":{"type":"integer","minimum":2000,"maximum":64000},
        "max_tool_rounds":{"type":"integer","minimum":0,"maximum":8},
        "timeout_ms":{"type":"integer","minimum":1000,"maximum":600000}}),
        &[],
    );
    let lines = object(
        json!({"start":{"type":"integer","minimum":1},"end":{"type":"integer","minimum":1}}),
        &["start", "end"],
    );
    let reference = object(
        json!({"kind":{"enum":["file","image","git_diff","parent_history"]},
        "path":text(1024),"paths":list(text(1024),8),"lines":lines,"parent_history_mode":{"enum":["recent","summary"]}}),
        &["kind"],
    );
    json!({"task":task,"background":{"type":"boolean"},"routing":routing,"governance":policy,"status_query":query,
        "context_refs":list(reference,12),"purpose":purpose,"prompt":text(12000),
        "officialUrls":list(text(2048),5),"searchQuery":text(500)})
}

pub(super) struct Request {
    pub task: Value,
    pub legacy: bool,
    pub background: bool,
    pub retained: Option<String>,
    pub specialist: Option<String>,
    pub timeout: u64,
    pub policy: Value,
    pub effort: Option<String>,
    pub refs: Vec<Value>,
}

impl Request {
    pub fn parse(args: Value) -> Result<Self, McpError> {
        let legacy = [
            "task",
            "routing",
            "background",
            "governance",
            "context_refs",
        ]
        .iter()
        .all(|k| args.get(k).is_none());
        let task = if legacy {
            let mut task = json!({"purpose":args["purpose"],"objective":args["prompt"]});
            if let Some(query) = args.get("searchQuery") {
                task["search_query"] = query.clone();
            }
            if let Some(urls) = args.get("officialUrls") {
                task["official_urls"] = urls.clone();
            }
            task
        } else {
            args["task"].clone()
        };
        let routing = &args["routing"];
        let retained = routing["delegate_session_id"].as_str().map(str::to_owned);
        if (routing["session_mode"] == "retained" && retained.is_none())
            || (routing["session_mode"] == "fresh" && retained.is_some())
        {
            return Err(invalid(
                "Use delegate_session_id only to continue a retained session.",
            ));
        }
        if task["objective"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
            || (retained.is_none()
                && !matches!(task["purpose"].as_str(), Some("analysis" | "research")))
        {
            return Err(invalid(
                "Provide task.objective and task.purpose for a fresh call.",
            ));
        }
        let policy = args["governance"].clone();
        Ok(Self {
            legacy,
            task,
            background: args["background"] == true,
            specialist: routing["specialist"].as_str().map(|s| s.trim().to_owned()),
            retained,
            effort: routing["effort"].as_str().map(str::to_owned),
            timeout: policy["timeout_ms"].as_u64().unwrap_or(180000),
            policy,
            refs: args["context_refs"].as_array().cloned().unwrap_or_default(),
        })
    }
}
