use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use reqwest::header::HeaderMap;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::core::{
    IssueCreateRequest, IssueState, IssueSummary, ScmError, StandaloneIssueTracker,
};

pub const LINEAR_KIND: &str = "linear";
pub const LINEAR_HOST: &str = "linear.app";
pub const DEFAULT_LINEAR_API_URL: &str = "https://api.linear.app/graphql";
pub const LINEAR_API_URL_ENV: &str = "COOP_CODE_LINEAR_API_URL";

const DEFAULT_TIMEOUT_SECS: u64 = 30;
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

pub struct LinearIssueTracker;

impl StandaloneIssueTracker for LinearIssueTracker {
    fn kind(&self) -> &'static str {
        LINEAR_KIND
    }

    fn display_name(&self) -> &'static str {
        "Linear"
    }

    /// Returns `(workspace/team_key, identifier)` so colliding team keys across workspaces never mix.
    fn parse_issue_url(&self, url: &str) -> Option<(String, String)> {
        let parsed = parse_linear_issue_url(url)?;
        Some((format!("{}/{}", parsed.workspace, parsed.scope), parsed.key))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedLinearIssueUrl {
    pub host: String,
    pub workspace: String,
    pub scope: String,
    pub key: String,
}

pub fn parse_linear_issue_url(raw: &str) -> Option<ParsedLinearIssueUrl> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    if url.scheme() != "https" || !url.host_str()?.eq_ignore_ascii_case(LINEAR_HOST) {
        return None;
    }
    let parts: Vec<&str> = url.path().split('/').collect();
    if parts.len() < 4 || parts[2] != "issue" {
        return None;
    }
    let workspace = parts[1].trim();
    let key = parts[3].trim();
    if workspace.is_empty() || key.is_empty() {
        return None;
    }
    let re = Regex::new(r"^([A-Z][A-Z0-9_]*)-[1-9][0-9]*$").ok()?;
    let scope = re.captures(key)?.get(1)?.as_str().to_string();
    Some(ParsedLinearIssueUrl {
        host: LINEAR_HOST.to_string(),
        workspace: workspace.to_string(),
        scope,
        key: key.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearViewer {
    pub id: String,
    pub name: String,
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearTeamScope {
    pub id: String,
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearProbeResult {
    pub viewer: LinearViewer,
    pub workspace: String,
    pub teams: Vec<LinearTeamScope>,
}

pub fn resolve_linear_api_url(explicit: Option<&str>) -> String {
    if let Some(url) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return url.to_string();
    }
    std::env::var(LINEAR_API_URL_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_LINEAR_API_URL.to_string())
}

pub fn parse_reset_after_ms(headers: &HeaderMap, now_ms: u64) -> Option<u64> {
    let raw = headers
        .get("x-ratelimit-requests-reset")
        .or_else(|| headers.get("x-ratelimit-complexity-reset"))
        .and_then(|v| v.to_str().ok())?
        .trim();
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let reset_at = raw.parse::<u64>().ok()?;
    (reset_at > now_ms).then_some(reset_at - now_ms)
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn has_graphql_error_code(errors: &[Value], code: &str) -> bool {
    errors.iter().any(|err| {
        err.pointer("/extensions/code")
            .and_then(Value::as_str)
            .is_some_and(|c| c == code)
    })
}

pub fn map_linear_response_error(
    status: StatusCode,
    headers: &HeaderMap,
    payload: Option<&Value>,
    now_ms: u64,
) -> Option<ScmError> {
    let errors = payload
        .and_then(|v| v.get("errors"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::BAD_REQUEST && has_graphql_error_code(errors, "RATELIMITED"))
        || has_graphql_error_code(errors, "RATELIMITED")
    {
        return Some(ScmError::RateLimited {
            forge: LINEAR_KIND.to_string(),
            retry_after_ms: parse_reset_after_ms(headers, now_ms),
        });
    }
    if status == StatusCode::UNAUTHORIZED
        || status == StatusCode::FORBIDDEN
        || has_graphql_error_code(errors, "AUTHENTICATION_ERROR")
    {
        return Some(ScmError::AuthRequired {
            forge: LINEAR_KIND.to_string(),
            reason: "Linear rejected the API key.".to_string(),
        });
    }
    if !status.is_success() || !errors.is_empty() {
        let message = errors
            .first()
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("Linear returned HTTP {}", status.as_u16()));
        return Some(ScmError::Transport {
            forge: LINEAR_KIND.to_string(),
            detail: message,
        });
    }
    None
}

pub struct LinearClient {
    api_url: String,
    token: String,
    http: Client,
}

impl LinearClient {
    pub fn new(api_url: Option<String>, token: impl Into<String>) -> Result<Self, ScmError> {
        let http = Client::builder()
            .timeout(Duration::from_secs(DEFAULT_TIMEOUT_SECS))
            .build()
            .map_err(|err| ScmError::Transport {
                forge: LINEAR_KIND.to_string(),
                detail: err.to_string(),
            })?;
        Ok(Self {
            api_url: resolve_linear_api_url(api_url.as_deref()),
            token: token.into(),
            http,
        })
    }

    pub fn from_env(token: impl Into<String>) -> Result<Self, ScmError> {
        Self::new(None, token)
    }

    pub fn api_url(&self) -> &str {
        &self.api_url
    }

    pub async fn execute_graphql(
        &self,
        query: &str,
        variables: Value,
        token_override: Option<&str>,
    ) -> Result<Value, ScmError> {
        let auth = token_override.unwrap_or(&self.token).trim();
        if auth.is_empty() {
            return Err(ScmError::AuthRequired {
                forge: LINEAR_KIND.to_string(),
                reason: "missing Linear API key".to_string(),
            });
        }
        // Linear personal API keys are sent raw without a Bearer prefix.
        let mut resp = self
            .http
            .post(&self.api_url)
            .header("Authorization", auth)
            .header("Content-Type", "application/json")
            .json(&json!({ "query": query, "variables": variables }))
            .send()
            .await
            .map_err(|err| ScmError::Transport {
                forge: LINEAR_KIND.to_string(),
                detail: err.to_string(),
            })?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|err| ScmError::Transport {
            forge: LINEAR_KIND.to_string(),
            detail: err.to_string(),
        })? {
            if buf.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(ScmError::Transport {
                    forge: LINEAR_KIND.to_string(),
                    detail: "Linear GraphQL response exceeded 8 MiB cap".to_string(),
                });
            }
            buf.extend_from_slice(&chunk);
        }
        let payload = serde_json::from_slice::<Value>(&buf).ok();
        if let Some(err) = map_linear_response_error(status, &headers, payload.as_ref(), now_epoch_ms()) {
            return Err(err);
        }
        payload
            .and_then(|mut v| v.get_mut("data").map(Value::take))
            .ok_or_else(|| ScmError::Transport {
                forge: LINEAR_KIND.to_string(),
                detail: "Linear returned an unexpected body.".to_string(),
            })
    }
}

impl LinearClient {
    pub async fn probe_credential(&self, token: &str) -> Result<LinearProbeResult, ScmError> {
        const QUERY: &str = "query Probe { viewer { id name email } organization { urlKey } teams(first: 100) { nodes { id key name } } }";
        let data = self.execute_graphql(QUERY, json!({}), Some(token)).await?;
        let viewer = LinearViewer {
            id: ptr_str(&data, "/viewer/id"),
            name: ptr_str(&data, "/viewer/name"),
            email: data.pointer("/viewer/email").and_then(Value::as_str).map(ToOwned::to_owned),
        };
        let workspace = ptr_str(&data, "/organization/urlKey");
        if viewer.id.is_empty() || workspace.is_empty() {
            return Err(ScmError::Transport {
                forge: LINEAR_KIND.into(),
                detail: "Linear probe response missing viewer or organization.urlKey".into(),
            });
        }
        let teams = data.pointer("/teams/nodes").and_then(Value::as_array)
            .map(|nodes| nodes.iter().filter_map(|n| {
                let id = n.get("id").and_then(Value::as_str)?;
                let key = n.get("key").and_then(Value::as_str)?;
                let name = n.get("name").and_then(Value::as_str).unwrap_or(key);
                Some(LinearTeamScope { id: id.into(), key: key.into(), name: name.into() })
            }).collect()).unwrap_or_default();
        Ok(LinearProbeResult { viewer, workspace, teams })
    }

    pub async fn list_issues(
        &self,
        team_key: Option<&str>,
        first: usize,
        after: Option<&str>,
    ) -> Result<(Vec<IssueSummary>, Option<String>), ScmError> {
        const QUERY: &str = "query ListIssues($filter: IssueFilter, $first: Int!, $after: String) { issues(filter: $filter, first: $first, after: $after, orderBy: updatedAt) { nodes { identifier title description url state { type } labels { nodes { name } } } pageInfo { hasNextPage endCursor } } }";
        let filter = team_key.filter(|k| !k.trim().is_empty())
            .map(|k| json!({ "team": { "key": { "eq": k } } }))
            .unwrap_or_else(|| json!({}));
        let vars = json!({ "filter": filter, "first": first.clamp(1, 100), "after": after });
        let data = self.execute_graphql(QUERY, vars, None).await?;
        let items = data.pointer("/issues/nodes").and_then(Value::as_array)
            .map(|nodes| nodes.iter().filter_map(parse_linear_issue_node).collect())
            .unwrap_or_default();
        let next = if data.pointer("/issues/pageInfo/hasNextPage").and_then(Value::as_bool).unwrap_or(false) {
            data.pointer("/issues/pageInfo/endCursor").and_then(Value::as_str).map(ToOwned::to_owned)
        } else { None };
        Ok((items, next))
    }

    pub async fn get_issue(&self, identifier: &str) -> Result<Option<IssueSummary>, ScmError> {
        const QUERY: &str = "query GetIssue($id: String!) { issue(id: $id) { identifier title description url state { type } labels { nodes { name } } } }";
        let data = self.execute_graphql(QUERY, json!({ "id": identifier }), None).await?;
        Ok(data.get("issue").filter(|v| !v.is_null()).and_then(parse_linear_issue_node))
    }

    pub async fn create_issue(&self, req: &IssueCreateRequest) -> Result<IssueSummary, ScmError> {
        let team_id = req.team_id.as_deref().filter(|s| !s.trim().is_empty()).ok_or_else(|| {
            ScmError::InvalidInput { forge: LINEAR_KIND.into(), reason: "Linear create_issue requires team_id".into() }
        })?;
        const MUT: &str = "mutation CreateIssue($input: IssueCreateInput!) { issueCreate(input: $input) { success issue { identifier title description url state { type } labels { nodes { name } } } } }";
        let input = json!({ "teamId": team_id, "title": req.title, "description": req.body, "labelIds": req.labels });
        let data = self.execute_graphql(MUT, json!({ "input": input }), None).await?;
        if !data.pointer("/issueCreate/success").and_then(Value::as_bool).unwrap_or(false) {
            return Err(ScmError::Transport { forge: LINEAR_KIND.into(), detail: "issueCreate returned success=false".into() });
        }
        data.pointer("/issueCreate/issue").and_then(parse_linear_issue_node).ok_or_else(|| {
            ScmError::Transport { forge: LINEAR_KIND.into(), detail: "issueCreate missing issue payload".into() }
        })
    }

    pub async fn comment_on_issue(&self, issue_id: &str, body: &str) -> Result<(), ScmError> {
        const MUT: &str = "mutation Comment($input: CommentCreateInput!) { commentCreate(input: $input) { success } }";
        let data = self.execute_graphql(MUT, json!({ "input": { "issueId": issue_id, "body": body } }), None).await?;
        ensure_mutation_success(&data, "/commentCreate/success", "commentCreate")
    }

    pub async fn set_issue_state(&self, issue_id: &str, state_id: &str) -> Result<(), ScmError> {
        const MUT: &str = "mutation SetState($id: String!, $input: IssueUpdateInput!) { issueUpdate(id: $id, input: $input) { success } }";
        let data = self.execute_graphql(MUT, json!({ "id": issue_id, "input": { "stateId": state_id } }), None).await?;
        ensure_mutation_success(&data, "/issueUpdate/success", "issueUpdate")
    }
}

fn ensure_mutation_success(data: &Value, ptr: &str, name: &str) -> Result<(), ScmError> {
    if data.pointer(ptr).and_then(Value::as_bool).unwrap_or(false) { Ok(()) }
    else { Err(ScmError::Transport { forge: LINEAR_KIND.into(), detail: format!("{name} returned success=false") }) }
}

pub fn parse_linear_issue_node(node: &Value) -> Option<IssueSummary> {
    let identifier = node.get("identifier").and_then(Value::as_str)?.to_string();
    let state_type = node.pointer("/state/type").and_then(Value::as_str).unwrap_or("unstarted");
    let state = match state_type {
        "completed" | "canceled" | "duplicate" => IssueState::Closed,
        "started" => IssueState::InProgress,
        _ => IssueState::Open,
    };
    let labels = node.pointer("/labels/nodes").and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|l| l.get("name").and_then(Value::as_str).map(ToOwned::to_owned)).collect())
        .unwrap_or_default();
    Some(IssueSummary {
        tracker_kind: LINEAR_KIND.into(),
        identifier,
        title: node.get("title").and_then(Value::as_str).unwrap_or_default().into(),
        body: node.get("description").and_then(Value::as_str).unwrap_or_default().into(),
        state,
        web_url: node.get("url").and_then(Value::as_str).unwrap_or_default().into(),
        labels,
    })
}

fn ptr_str(value: &Value, ptr: &str) -> String {
    value.pointer(ptr).and_then(Value::as_str).unwrap_or_default().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn parses_issue_urls_keeping_workspace_slug() {
        let tracker = LinearIssueTracker;
        assert_eq!(
            tracker.parse_issue_url("https://linear.app/acme/issue/ENG-123/fix-login"),
            Some(("acme/ENG".into(), "ENG-123".into()))
        );
        assert_eq!(
            tracker.parse_issue_url("https://linear.app/beta/issue/ENG-123"),
            Some(("beta/ENG".into(), "ENG-123".into()))
        );
        assert_ne!(
            tracker.parse_issue_url("https://linear.app/acme/issue/ENG-123"),
            tracker.parse_issue_url("https://linear.app/beta/issue/ENG-123")
        );
        assert!(tracker.parse_issue_url("http://linear.app/acme/issue/ENG-123").is_none());
        assert!(tracker.parse_issue_url("https://linear.app/acme/issue/eng-0").is_none());
        assert!(tracker.parse_issue_url("https://example.com/acme/issue/ENG-1").is_none());
    }

    #[test]
    fn maps_http_429_and_400_ratelimited_graphql_error() -> Result<(), Box<dyn std::error::Error>> {
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-requests-reset", HeaderValue::from_static("10500"));
        assert_eq!(
            map_linear_response_error(StatusCode::TOO_MANY_REQUESTS, &headers, None, 10000),
            Some(ScmError::RateLimited {
                forge: "linear".into(),
                retry_after_ms: Some(500),
            })
        );
        let gql_rl = json!({
            "errors": [{ "message": "Rate limit exceeded", "extensions": { "code": "RATELIMITED" } }]
        });
        assert_eq!(
            map_linear_response_error(StatusCode::BAD_REQUEST, &headers, Some(&gql_rl), 10000),
            Some(ScmError::RateLimited {
                forge: "linear".into(),
                retry_after_ms: Some(500),
            })
        );
        let gql_auth = json!({
            "errors": [{ "message": "Auth failed", "extensions": { "code": "AUTHENTICATION_ERROR" } }]
        });
        assert!(matches!(
            map_linear_response_error(StatusCode::BAD_REQUEST, &HeaderMap::new(), Some(&gql_auth), 0),
            Some(ScmError::AuthRequired { .. })
        ));
        Ok(())
    }

    #[test]
    fn parses_linear_issue_states_and_api_url_override() {
        assert_eq!(resolve_linear_api_url(Some("https://mock.linear.local/graphql")), "https://mock.linear.local/graphql");
        let open = parse_linear_issue_node(&json!({
            "identifier": "ENG-9", "title": "T", "description": "D", "url": "u",
            "state": { "type": "unstarted" }, "labels": { "nodes": [{ "name": "p1" }] }
        }));
        assert_eq!(open.as_ref().map(|i| i.state), Some(IssueState::Open));
        let prog = parse_linear_issue_node(&json!({
            "identifier": "ENG-10", "title": "T", "state": { "type": "started" }
        }));
        assert_eq!(prog.as_ref().map(|i| i.state), Some(IssueState::InProgress));
        let closed = parse_linear_issue_node(&json!({
            "identifier": "ENG-11", "title": "T", "state": { "type": "canceled" }
        }));
        assert_eq!(closed.as_ref().map(|i| i.state), Some(IssueState::Closed));
    }
}
