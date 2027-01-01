use super::*;
use crate::provider_execution::native::{permission, questions};
use coop_provider_claude::control::{InteractiveTool, interactive_tool, question_keys, tool_name};

pub(super) fn execution_error(
    label: &str,
    err: coop_provider_claude::ClaudeProviderError,
) -> ProviderExecError {
    match err {
        coop_provider_claude::ClaudeProviderError::WithStderr { source, stderr } => {
            ProviderExecError::failed(format!("{label}: {source}")).with_stderr(&stderr)
        }
        err => ProviderExecError::failed(format!("{label}: {err}")),
    }
}

fn exit_plan_prompt(input: &Value, read_only: bool) -> String {
    let mut prompt = String::from("Allow Claude to exit plan mode (ExitPlanMode)?");
    if read_only {
        prompt.push_str(" This turn will remain read-only.");
    }
    if let Some(plan) = ["plan", "planContent", "planFilePath"]
        .iter()
        .filter_map(|key| input[*key].as_str())
        .find(|s| !s.trim().is_empty())
    {
        // Leave room for the heading and truncation notice in the 8192-byte approval prompt.
        let end = plan.floor_char_boundary(8000);
        prompt.push_str("\n\n");
        prompt.push_str(&plan[..end]);
        if end < plan.len() {
            prompt.push_str("\n[Plan preview truncated]");
        }
    }
    prompt
}

fn prepare_questions(raw: &Value) -> Option<(Vec<String>, Vec<Value>)> {
    let keys = question_keys(raw.as_array()?)?;
    // Only malformed input is denied here. Cancellation and persistence failures
    // from a live question must still propagate to the turn.
    let mut prompts = questions::normalize_questions(raw).ok()?;
    for (prompt, key) in prompts.iter_mut().zip(&keys) {
        prompt["question"] = json!(key);
        if prompt["multiSelect"] == true && prompt["allowCustomAnswer"] != false {
            prompt["allowCustomAnswer"] = json!(true);
            if prompt.get("allowCustomAnswerWithOptions").is_none() {
                prompt["allowCustomAnswerWithOptions"] = json!(true);
            }
        }
    }
    Some((keys, prompts))
}

pub(super) async fn respond(
    job: &Job,
    state: &mut Turn<'_>,
    session: &mut ClaudeSession,
    request: &Value,
) -> Outcome<()> {
    let read_only =
        job.access.read_only || job.access.interaction == coop_primitives::InteractionMode::Plan;
    let tool = tool_name(request).map_err(|_| "invalid Claude tool name")?;
    let interactive = interactive_tool(tool);
    if read_only && interactive.is_none() && request.get("decision").is_some() {
        return Ok(());
    }
    let id = request["requestId"]
        .as_str()
        .ok_or("missing Claude request")?;
    let allow = if !state.has_started()
        || *job.cancel.borrow()
        || (job.access.tagged_read_only && interactive == Some(InteractiveTool::ExitPlanMode))
    {
        false
    } else if interactive == Some(InteractiveTool::ExitPlanMode) {
        let prompt = exit_plan_prompt(&request["input"], read_only);
        permission::ask(job, state, DRIVER_KIND, &prompt).await?
    } else if interactive == Some(InteractiveTool::AskUserQuestion) {
        let raw = &request["input"]["questions"];
        if let Some((keys, prompts)) = prepare_questions(raw)
            && let Some(a) = questions::ask_normalized(job, state, prompts).await?
        {
            let mut answers = json!({});
            for (key, values) in keys.into_iter().zip(a.ordered) {
                answers[key] = json!(values.join(", "));
            }
            return session
                .answer_questions(id, answers)
                .await
                .map_err(|_| "Claude answer failed".into());
        }
        false
    } else if read_only {
        false
    } else if job.access.mode == coop_primitives::RuntimeMode::FullAccess {
        state.mark_meaningful_progress();
        true
    } else {
        let detail = request["input"]["command"]
            .as_str()
            .or_else(|| request["input"]["file_path"].as_str())
            .unwrap_or_default();
        let prompt = format!("Claude tool approval: {tool} {detail}");
        permission::ask(job, state, DRIVER_KIND, &prompt).await?
    };
    session
        .approve(id, allow)
        .await
        .map_err(|_| "Claude control request failed".into())
}

#[derive(Default)]
pub(super) struct Transcript {
    active: Option<usize>,
    bytes: usize,
    last_flush: Option<std::time::Instant>,
    tasks: super::tasks::Tasks,
}

impl Transcript {
    pub(super) async fn finish(&mut self, state: &mut Turn<'_>) -> Outcome<()> {
        state.end_output();
        self.active = None;
        state.finish_active_messages().await?;
        state.complete_reasoning(None).await
    }

    pub(super) async fn message(
        &mut self,
        state: &mut Turn<'_>,
        message: &Value,
        streaming: bool,
    ) -> Outcome<()> {
        const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
        let id = message["id"].as_str().ok_or("missing Claude message id")?;
        let text = message["text"]
            .as_str()
            .ok_or("missing Claude message text")?;
        self.bytes = self.bytes.saturating_add(text.len());
        if self.bytes > MAX_TEXT_BYTES {
            return Err("Claude output limit exceeded".into());
        }
        let idx = if let Some(index) = self.active
            && let Some((last, body)) = state.messages.get_mut(index)
            && last == id
        {
            body.push_str(text);
            index
        } else {
            state.messages.push((id.into(), text.into()));
            state.messages.len() - 1
        };
        self.active = Some(idx);
        if streaming {
            state.partial_if_due(idx, &mut self.last_flush).await
        } else {
            state.observe_output();
            state.flush_partial_if_due(idx, &mut self.last_flush).await
        }
    }

    pub(super) async fn activity(
        &mut self,
        state: &mut Turn<'_>,
        item: &Value,
        extra: &Map<String, Value>,
    ) -> Outcome<()> {
        use crate::provider_execution::events::{ToolSpec, ToolStatus};
        let parent = extra.get("parent_tool_use_id").and_then(Value::as_str);
        let streaming = extra.get("streaming").and_then(Value::as_bool) == Some(true);
        let result = match item["type"].as_str() {
            Some("input_json_delta") => {
                if item["partial_json"].as_str().is_some_and(|s| !s.is_empty()) {
                    if streaming
                        && parent.is_none()
                        && let Some(id) = item["id"].as_str()
                    {
                        state.tool_input_frame(id);
                    }
                    state.mark_meaningful_progress();
                }
                return Ok(());
            }
            Some("thinking" | "reasoning") => {
                let key = extra
                    .get("messageId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .unwrap_or("claude-thinking");
                let part = extra
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|i| i.to_string());
                let text = item["text"]
                    .as_str()
                    .or_else(|| item["thinking"].as_str())
                    .unwrap_or_default();
                self.active = None;
                return state
                    .reasoning_frame(key, text, part.as_deref(), streaming)
                    .await;
            }
            Some("tool_result") => true,
            Some("tool_use" | "tool_input") => false,
            _ => return Ok(()),
        };
        let field = if result { "tool_use_id" } else { "id" };
        let Some(key) = item[field].as_str().filter(|id| !id.is_empty()) else {
            tracing::warn!(field, "Claude tool event missing call id");
            return Ok(());
        };
        let status = if !result {
            if parent.is_none() {
                self.active = None;
            }
            ToolStatus::Running
        } else if item["is_error"] == true {
            ToolStatus::Failed
        } else {
            ToolStatus::Completed
        };
        let name = item["name"].as_str().or_else(|| item["toolName"].as_str());
        let output = item.get("content").or_else(|| item.get("output"));
        let spec = ToolSpec::dynamic(status, name, item.get("input"), output);
        if let Some(parent) = parent {
            return state.upsert_child_tool(parent, key, spec).await;
        }
        if matches!(name, Some("Agent" | "Task")) {
            state.compaction.ledger.has_subagents = true;
        }
        if streaming && item["type"] == "tool_use" {
            // The opening block precedes input_json_delta. Execution starts when
            // the block closes (tool_input), or on an unstreamed complete tool_use.
            return state.upsert_generating_tool(key, spec).await;
        }
        state.upsert_tool_item(key, spec).await?;
        let steps = if result {
            self.tasks.result(key, item)
        } else {
            self.tasks
                .update(name.unwrap_or_default(), key, &item["input"])
        };
        if let Some(steps) = steps {
            self.active = None;
            state.upsert_todo_plan("claude", steps, None, None).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderExecution;
    use crate::provider_execution::tests::{TestResult, fixture};
    use coop_contracts::OrchestrationCommand;
    use coop_orchestrator::CommandEnvelope;

    // A real stdin/stdout peer. It only sends the final result after verifying each reply.
    const PEER: &str = r##"
use std::io::{self, BufRead};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    let mode = &args.windows(2).find(|p| p[0]=="--permission-mode").ok_or("mode")?[1];
    let mut lines = io::stdin().lock().lines();
    let mut receive = || lines.next().unwrap_or_else(|| Err(io::ErrorKind::UnexpectedEof.into()));
    assert!(receive()?.contains("initialize"));
    println!("{}", r#"{"type":"control_response","response":{"subtype":"success","request_id":"init","response":{}}}"#);
    assert!(receive()?.contains("\"user\""));
    println!(r#"{{"type":"system","subtype":"init","session_id":"native-{mode}"}}"#);
    let mut request = |id: &str, tool: &str, input: &str, expected: &str| -> io::Result<String> {
        println!(r#"{{"type":"control_request","request_id":"{id}","request":{{"subtype":"can_use_tool","tool_name":"{tool}","input":{input},"decision":{{"behavior":"allow"}},"permission_suggestions":[{{"type":"addRules","behavior":"allow","destination":"session","rules":[{{"toolName":"{tool}"}}]}}]}}}}"#);
        let reply = receive()?;
        assert!(reply.contains(&format!(r#""request_id":"{id}""#)));
        assert!(reply.contains(&format!(r#""behavior":"{expected}""#)));
        assert!(!reply.contains("updatedPermissions"));
        Ok(reply)
    };
    if args.windows(2).any(|p| p[0]=="--model" && p[1]=="tagged") {
        assert_eq!(mode, "plan");
        request("exit","ExitPlanMode",r#"{"plan":"Edit x"}"#,"deny")?;
        request("shell","Bash",r#"{"command":"echo test"}"#,"deny")?;
        println!(r#"{{"type":"result","subtype":"success","session_id":"native-{mode}","result":"ok"}}"#);
        return Ok(());
    }
    let questions = r#"{"questions":[{"question":"Which?"}]}"#;
    let answer = request("q1","AskUserQuestion",questions,"allow")?;
    assert!(answer.contains(r#""answers":{"Which?":"One"}"#));
    request("q2","AskUserQuestion",questions,"deny")?;
    request("bad","AskUserQuestion",r#"{"questions":[{"question":"Broken","options":[{"value":42}]}]}"#,"deny")?;
    let repeated = r#"{"questions":[{"question":"Which?","multiSelect":true,"options":[{"label":"One"}]},{"question":"Which?"}]}"#;
    let reply = request("q3","AskUserQuestion",repeated,"allow")?;
    assert!(reply.contains(r#""Which?":"One, custom answer""#));
    assert!(reply.contains(r#""Which? (2)":"Two""#));
    assert!(reply.contains(r#""question":"Which? (2)""#));
    let plan = r#"{"plan":"Review changes"}"#;
    request("exit1","ExitPlanMode",plan,"deny")?;
    let approved = request("exit2","exit_plan_mode",plan,"allow")?;
    assert!(approved.contains(r#""updatedInput":{"plan":"Review changes"}"#));
    let expected = if mode == "bypassPermissions" { "allow" } else { "deny" };
    request("write","Write",r#"{"file_path":"test.rs"}"#,expected)?;
    println!(r#"{{"type":"result","subtype":"success","session_id":"native-{mode}","result":"ok"}}"#);
    Ok(())
}
"##;

    #[tokio::test]
    async fn claude_interactive_tools_require_fresh_replies_and_keep_the_turn_ceiling() -> TestResult
    {
        let (dir, sink) = fixture()?;
        let peer =
            std::path::absolute(&dir.0)?.join(format!("claude{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(dir.0.join("peer.rs"), PEER)?;
        let compiled =
            std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .current_dir(&dir.0)
                .arg("peer.rs")
                .arg("-o")
                .arg(&peer)
                .status()?;
        assert!(compiled.success());
        let service = ProviderExecution::start_with_claude(
            sink.clone(),
            None,
            Some(peer),
            Default::default(),
        )?;
        for (thread, mode, interaction) in [
            ("plan", "full-access", "plan"),
            ("full", "full-access", "default"),
            ("single", "approval-required", "default"),
            ("tagged", "approval-required", "plan"),
        ] {
            let dispatch = |id: &str, kind: &str, fields: Value| {
                sink.decide_and_commit(CommandEnvelope {
                    command_id: format!("{thread}-{id}"),
                    thread_id: thread.into(),
                    command: OrchestrationCommand {
                        command_type: kind.into(),
                        fields: fields.as_object().cloned().unwrap_or_default(),
                    },
                    occurred_at: "2026-12-01T02:02:03.000Z".into(),
                    existing_receipt: None,
                    max_runtime_mode_ceiling: None,
                    parent_read_only: false,
                })
            };
            dispatch(
                "new",
                "thread.create",
                json!({"projectId":"p","title":"test",
                "providerInstanceId":DRIVER_KIND,"runtimeMode":mode,"interactionMode":interaction}),
            )?;
            let commit = dispatch(
                "run",
                "message.dispatch",
                json!({
                    "messageId":format!("msg-{thread}"),"text":"test","attachments":[],
                    "modelSelection":{"instanceId":DRIVER_KIND,"model":thread},
                    "dispatchMode":{"type":"start_immediately"}
                }),
            )?;
            if thread == "tagged" {
                sink.kernel().submit_write(|db| {
                    db.execute(
                        "UPDATE orchestration_v2_projection_threads SET
                         payload_json=json_set(payload_json,'$.tags',json_array('read-only'))
                         WHERE thread_id='tagged'",
                        [],
                    )?;
                    Ok(())
                })?;
            }
            let mut events = sink.subscribe_thread(thread);
            service.submit(&commit, &dir.0)?;
            timeout(Duration::from_secs(20), async {
                let mut replies = vec!["answer", "dismiss", "repeated", "cancel", "accept"];
                if thread == "single" {
                    replies.push("decline");
                } else if thread == "tagged" {
                    replies.clear();
                }
                for reply in replies {
                    let item = loop {
                        let event = events.recv().await?;
                        let payload = &event.event.payload;
                        if event.event.event_type == "turn-item.updated"
                            && payload["status"] == "waiting"
                        {
                            break payload.clone();
                        }
                        if event.event.event_type == "run.updated"
                            && matches!(
                                payload["status"].as_str(),
                                Some(
                                    "failed"
                                        | "completed"
                                        | "interrupted"
                                        | "cancelled"
                                        | "rolled_back"
                                )
                            )
                        {
                            return Err(format!("premature Claude result: {payload}").into());
                        }
                    };
                    let mut fields = json!({"requestId":item["requestId"]});
                    let mut kind = "runtime-request.respond";
                    if matches!(reply, "answer" | "dismiss" | "repeated") {
                        assert_eq!(item["type"], "user_input_request");
                        if reply == "repeated" {
                            let prompts = &item["questions"];
                            assert_eq!(prompts[0]["id"], "q0");
                            assert_eq!(prompts[1]["id"], "q1");
                            assert_eq!(prompts[0]["allowCustomAnswerWithOptions"], true);
                            assert_eq!(prompts[1]["question"], "Which? (2)");
                            fields["answers"] = json!({"q0":["One","custom answer"],"q1":"Two"});
                        } else if reply == "dismiss" {
                            kind = "thread.user-input.dismiss";
                        } else {
                            fields["answers"] = json!({"q0":"One"});
                        }
                    } else {
                        assert_eq!(item["type"], "approval_request");
                        let choices = item["options"].as_array().ok_or("missing options")?;
                        let decisions: Vec<_> = choices
                            .iter()
                            .filter_map(|o| o["decision"].as_str())
                            .collect();
                        assert_eq!(decisions, ["cancel", "decline", "accept"]);
                        let prompt = item["prompt"].as_str().ok_or("missing prompt")?;
                        assert!(prompt.contains(if reply == "decline" {
                            "test.rs"
                        } else {
                            "Review changes"
                        }));
                        fields["decision"] = json!(reply);
                    }
                    dispatch(reply, kind, fields)?;
                }
                service.drain().await?;
                TestResult::Ok(())
            })
            .await??;
            let status: String = sink.kernel().read(|db| {
                Ok(db.query_row(
                    "SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1",
                    [thread],
                    |r| r.get(0),
                )?)
            })?;
            assert_eq!(status, "completed", "{thread}");
        }
        service.shutdown().await;
        Ok(())
    }
}
