use super::*;

impl GitHubClient {
    async fn api_json(
        &self,
        host: &str,
        method: Method,
        path: &str,
        body: Option<&Value>,
        interactive: bool,
    ) -> Result<Value, ScmError> {
        let url = format!("{}{path}", github_api_base_url(host));
        let (status, bytes) = self
            .request_bytes(
                host,
                method,
                &url,
                "application/vnd.github+json",
                body,
                interactive,
            )
            .await?;
        if !status.is_success() {
            return Err(ScmError::Transport {
                forge: "github".to_string(),
                detail: format!("HTTP {}", status.as_u16()),
            });
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|e| ScmError::Transport {
            forge: "github".to_string(),
            detail: transport_safe_scm_error_value(&e.to_string()),
        })
    }

    pub async fn list_pull_requests(
        &self,
        repo: &RemoteRepositoryRef,
        state: &str,
        interactive: bool,
    ) -> Result<Vec<PullRequestSummary>, ScmError> {
        let path = format!(
            "/repos/{}/{}/pulls?state={state}&per_page=99",
            repo.owner, repo.repo
        );
        let val = self
            .api_json(&repo.host, Method::GET, &path, None, interactive)
            .await?;
        Ok(val
            .as_array()
            .map(|a| a.iter().filter_map(parse_pr_json).collect())
            .unwrap_or_default())
    }

    pub async fn get_pull_request(
        &self,
        repo: &RemoteRepositoryRef,
        number: u64,
        interactive: bool,
    ) -> Result<PullRequestSummary, ScmError> {
        let val = self
            .api_json(
                &repo.host,
                Method::GET,
                &format!("/repos/{}/{}/pulls/{number}", repo.owner, repo.repo),
                None,
                interactive,
            )
            .await?;
        parse_pr_json(&val).ok_or_else(|| ScmError::Transport {
            forge: "github".to_string(),
            detail: "invalid PR response".to_string(),
        })
    }

    pub async fn create_pull_request(
        &self,
        repo: &RemoteRepositoryRef,
        req: &PullRequestCreateRequest,
    ) -> Result<PullRequestSummary, ScmError> {
        let body = json!({ "title": req.title, "body": req.body, "head": req.head_branch, "base": req.base_branch, "draft": req.draft });
        let val = self
            .api_json(
                &repo.host,
                Method::POST,
                &format!("/repos/{}/{}/pulls", repo.owner, repo.repo),
                Some(&body),
                true,
            )
            .await?;
        parse_pr_json(&val).ok_or_else(|| ScmError::Transport {
            forge: "github".to_string(),
            detail: "invalid PR response".to_string(),
        })
    }

    pub async fn update_pull_request(
        &self,
        repo: &RemoteRepositoryRef,
        number: u64,
        patch: &Value,
    ) -> Result<PullRequestSummary, ScmError> {
        let val = self
            .api_json(
                &repo.host,
                Method::PATCH,
                &format!("/repos/{}/{}/pulls/{number}", repo.owner, repo.repo),
                Some(patch),
                true,
            )
            .await?;
        parse_pr_json(&val).ok_or_else(|| ScmError::Transport {
            forge: "github".to_string(),
            detail: "invalid PR response".to_string(),
        })
    }

    pub async fn merge_pull_request(
        &self,
        repo: &RemoteRepositoryRef,
        req: &PullRequestMergeRequest,
    ) -> Result<bool, ScmError> {
        let mut body = json!({ "merge_method": req.method });
        if let Some(sha) = &req.expected_head_sha {
            body["sha"] = json!(sha);
        }
        if let Some(title) = &req.commit_title {
            body["commit_title"] = json!(title);
        }
        let val = self
            .api_json(
                &repo.host,
                Method::PUT,
                &format!(
                    "/repos/{}/{}/pulls/{}/merge",
                    repo.owner, repo.repo, req.number
                ),
                Some(&body),
                true,
            )
            .await?;
        Ok(val.get("merged").and_then(Value::as_bool).unwrap_or(false))
    }

    pub async fn submit_review(
        &self,
        repo: &RemoteRepositoryRef,
        number: u64,
        event: &str,
        body: &str,
        commit_id: Option<&str>,
    ) -> Result<(), ScmError> {
        let mut payload = json!({ "event": event, "body": body });
        if let Some(sha) = commit_id {
            payload["commit_id"] = json!(sha);
        }
        self.api_json(
            &repo.host,
            Method::POST,
            &format!("/repos/{}/{}/pulls/{number}/reviews", repo.owner, repo.repo),
            Some(&payload),
            true,
        )
        .await?;
        Ok(())
    }

    pub async fn create_pr_comment(
        &self,
        repo: &RemoteRepositoryRef,
        number: u64,
        body: &str,
    ) -> Result<(), ScmError> {
        self.api_json(
            &repo.host,
            Method::POST,
            &format!(
                "/repos/{}/{}/issues/{number}/comments",
                repo.owner, repo.repo
            ),
            Some(&json!({ "body": body })),
            true,
        )
        .await?;
        Ok(())
    }

    pub async fn list_check_runs(
        &self,
        repo: &RemoteRepositoryRef,
        git_ref: &str,
        interactive: bool,
    ) -> Result<Vec<CiCheckRun>, ScmError> {
        let val = self
            .api_json(
                &repo.host,
                Method::GET,
                &format!(
                    "/repos/{}/{}/commits/{git_ref}/check-runs?per_page=99",
                    repo.owner, repo.repo
                ),
                None,
                interactive,
            )
            .await?;
        Ok(val
            .get("check_runs")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(parse_check_run_json).collect())
            .unwrap_or_default())
    }

    pub async fn rerun_workflow_run(
        &self,
        repo: &RemoteRepositoryRef,
        run_id: u64,
    ) -> Result<(), ScmError> {
        self.api_json(
            &repo.host,
            Method::POST,
            &format!(
                "/repos/{}/{}/actions/runs/{run_id}/rerun",
                repo.owner, repo.repo
            ),
            None,
            true,
        )
        .await?;
        Ok(())
    }

    pub async fn list_issues(
        &self,
        repo: &RemoteRepositoryRef,
        state: &str,
        interactive: bool,
    ) -> Result<Vec<IssueSummary>, ScmError> {
        let val = self
            .api_json(
                &repo.host,
                Method::GET,
                &format!(
                    "/repos/{}/{}/issues?state={state}&per_page=99",
                    repo.owner, repo.repo
                ),
                None,
                interactive,
            )
            .await?;
        Ok(val
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|v| v.get("pull_request").is_none())
                    .filter_map(parse_issue_json)
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn get_issue(
        &self,
        repo: &RemoteRepositoryRef,
        number: u64,
        interactive: bool,
    ) -> Result<IssueSummary, ScmError> {
        let val = self
            .api_json(
                &repo.host,
                Method::GET,
                &format!("/repos/{}/{}/issues/{number}", repo.owner, repo.repo),
                None,
                interactive,
            )
            .await?;
        parse_issue_json(&val).ok_or_else(|| ScmError::Transport {
            forge: "github".to_string(),
            detail: "invalid issue response".to_string(),
        })
    }

    pub async fn create_issue(
        &self,
        repo: &RemoteRepositoryRef,
        req: &IssueCreateRequest,
    ) -> Result<IssueSummary, ScmError> {
        let body = json!({ "title": req.title, "body": req.body, "labels": req.labels });
        let val = self
            .api_json(
                &repo.host,
                Method::POST,
                &format!("/repos/{}/{}/issues", repo.owner, repo.repo),
                Some(&body),
                true,
            )
            .await?;
        parse_issue_json(&val).ok_or_else(|| ScmError::Transport {
            forge: "github".to_string(),
            detail: "invalid issue response".to_string(),
        })
    }

    pub async fn update_issue(
        &self,
        repo: &RemoteRepositoryRef,
        number: u64,
        patch: &Value,
    ) -> Result<IssueSummary, ScmError> {
        let val = self
            .api_json(
                &repo.host,
                Method::PATCH,
                &format!("/repos/{}/{}/issues/{number}", repo.owner, repo.repo),
                Some(patch),
                true,
            )
            .await?;
        parse_issue_json(&val).ok_or_else(|| ScmError::Transport {
            forge: "github".to_string(),
            detail: "invalid issue response".to_string(),
        })
    }

    pub async fn is_repository_starred(
        &self,
        repo: &RemoteRepositoryRef,
        interactive: bool,
    ) -> Result<bool, ScmError> {
        let url = format!(
            "{}/user/starred/{}/{}",
            github_api_base_url(&repo.host),
            repo.owner,
            repo.repo
        );
        match self
            .request_bytes(
                &repo.host,
                Method::GET,
                &url,
                "application/vnd.github+json",
                None,
                interactive,
            )
            .await
        {
            Ok((status, _)) => Ok(status == StatusCode::NO_CONTENT || status.is_success()),
            Err(ScmError::NotFound { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn star_repository(&self, repo: &RemoteRepositoryRef) -> Result<(), ScmError> {
        let url = format!(
            "{}/user/starred/{}/{}",
            github_api_base_url(&repo.host),
            repo.owner,
            repo.repo
        );
        let (status, _) = self
            .request_bytes(
                &repo.host,
                Method::PUT,
                &url,
                "application/vnd.github+json",
                None,
                true,
            )
            .await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(ScmError::Transport {
                forge: "github".to_string(),
                detail: format!("HTTP {}", status.as_u16()),
            })
        }
    }

    pub async fn fetch_media(
        &self,
        host: &str,
        url: &str,
        interactive: bool,
    ) -> Result<Vec<u8>, ScmError> {
        let (status, bytes) = self
            .request_bytes(host, Method::GET, url, "*/*", None, interactive)
            .await?;
        if status.is_success() {
            Ok(bytes)
        } else {
            Err(ScmError::Transport {
                forge: "github".to_string(),
                detail: format!("HTTP {}", status.as_u16()),
            })
        }
    }
}

pub fn parse_pr_json(v: &Value) -> Option<PullRequestSummary> {
    let state = if v.get("merged_at").is_some_and(|m| !m.is_null())
        || v.get("merged").and_then(Value::as_bool) == Some(true)
    {
        PullRequestState::Merged
    } else if v.get("state").and_then(Value::as_str) == Some("closed") {
        PullRequestState::Closed
    } else if v.get("draft").and_then(Value::as_bool) == Some(true) {
        PullRequestState::Draft
    } else {
        PullRequestState::Open
    };
    Some(PullRequestSummary {
        forge_kind: "github".to_string(),
        number: v.get("number")?.as_u64()?,
        title: v
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        body: v
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        state,
        head_branch: v
            .pointer("/head/ref")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        base_branch: v
            .pointer("/base/ref")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        head_sha: v
            .pointer("/head/sha")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        web_url: v
            .get("html_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        author: v
            .pointer("/user/login")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        checks: Vec::new(),
    })
}

pub fn parse_issue_json(v: &Value) -> Option<IssueSummary> {
    let number = v.get("number")?.as_u64()?;
    let state = if v.get("state").and_then(Value::as_str) == Some("closed") {
        IssueState::Closed
    } else {
        IssueState::Open
    };
    let labels = v
        .get("labels")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|l| {
                    l.get("name")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    Some(IssueSummary {
        tracker_kind: "github".to_string(),
        identifier: format!("#{number}"),
        title: v
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        body: v
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        state,
        web_url: v
            .get("html_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        labels,
    })
}

pub fn parse_check_run_json(v: &Value) -> Option<CiCheckRun> {
    Some(CiCheckRun {
        id: v.get("id")?.as_u64()?.to_string(),
        name: v
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        status: v
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        conclusion: v
            .get("conclusion")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        details_url: v
            .get("details_url")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        required: false,
    })
}
