//! ACP session lifecycle for native ACP-family providers.
use super::*;
use crate::provider_execution::plan_context;
use coop_primitives::model_id::diagnostic_id;
use std::borrow::Cow;

pub(super) const PROMPT_RPC: u32 = 4;

pub(super) fn failure(state: &mut Turn<'_>, frame: &Value, fallback: &str) -> ProviderExecError {
    let detail = extract_json_error(frame).unwrap_or_else(|| fallback.to_owned());
    let error = ProviderExecError::failed(detail);
    state.record_failure(frame, error.as_reason().unwrap_or(fallback));
    error
}

pub(super) fn managed_auth<'a>(methods: &'a [Value], configured: Option<&str>) -> Result<&'a str> {
    methods
        .iter()
        .find_map(|method| {
            let id = method["id"].as_str().filter(|s| !s.trim().is_empty())?;
            (configured.is_none_or(|v| v == id)
                && (method.get("type").is_none() || method["type"] == "agent"))
                .then_some(id)
        })
        .ok_or_else(|| "no compatible agent-managed ACP authentication method".into())
}

fn config_choices<'a>(result: &'a Value, key: &str) -> Option<&'a [Value]> {
    result["configOptions"]
        .as_array()
        .and_then(|opts| opts.iter().find(|o| o["id"] == key))
        .and_then(|c| c["options"].as_array())
        .filter(|opts| !opts.is_empty())
        .map(Vec::as_slice)
}

fn choice_value(choice: &Value) -> Option<&str> {
    choice["value"].as_str().or_else(|| choice["id"].as_str())
}

fn flat_choices(choices: &[Value]) -> impl Iterator<Item = &Value> {
    choices.iter().flat_map(|choice| {
        choice["options"]
            .as_array()
            .map_or(std::slice::from_ref(choice), Vec::as_slice)
    })
}

fn validate_config_request(result: &Value, (method, params): &(&str, Value)) -> Result {
    if *method != acp::methods::SESSION_SET_CONFIG_OPTION {
        return Ok(());
    }
    let key = params["configId"].as_str().ok_or("missing ACP configId")?;
    let requested = params["value"].as_str().ok_or("missing ACP config value")?;
    let Some(choices) = config_choices(result, key) else {
        return Ok(());
    };
    if flat_choices(choices)
        .filter_map(choice_value)
        .any(|v| v == requested)
    {
        return Ok(());
    }
    let allowed = flat_choices(choices)
        .filter_map(choice_value)
        .take(32)
        .map(diagnostic_id)
        .collect::<Vec<_>>()
        .join(", ");
    Err(ProviderExecError::failed(format!(
        "Invalid ACP config {} value {}. Allowed values: {allowed}",
        diagnostic_id(key),
        diagnostic_id(requested)
    )))
}

const READ_ONLY_MODES: &[&str] = &["read-only", "readonly", "plan"];

// Empty ACKs are valid. Every explicit mode in a reply or live update must
// agree, even when the provider sends both ACP v1 and v2 representations.
pub(super) fn check_mode(data: &Value, expected: Option<&str>) -> Result {
    let allowed = |value: &Value| {
        value.as_str().is_some_and(|mode| match expected {
            Some(requested) => mode == requested,
            None => READ_ONLY_MODES.contains(&mode),
        })
    };
    let direct = [
        data.get("modeId"),
        data.get("currentModeId"),
        data["modes"].get("currentModeId"),
    ];
    if direct.into_iter().flatten().any(|value| !allowed(value))
        || (data["sessionUpdate"] == "current_mode_update" && !allowed(&data["currentModeId"]))
        || data["configOptions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|option| option["id"] == "mode" && !allowed(&option["currentValue"]))
    {
        return Err("ACP provider rejected restricted mode".into());
    }
    Ok(())
}

pub(super) fn restricted_mode(result: &Value, read_only: bool) -> Result<Option<&'static str>> {
    let modes = result["modes"]["availableModes"]
        .as_array()
        .filter(|m| !m.is_empty());
    let config = config_choices(result, "mode");
    if modes.is_none() && config.is_none() {
        return if read_only {
            Err("ACP provider did not advertise a compatible read-only mode".into())
        } else {
            Ok(None)
        };
    }
    let candidates = if read_only {
        READ_ONLY_MODES
    } else {
        &["approval-required", "ask", "manual", "default"][..]
    };
    candidates
        .iter()
        .copied()
        .find(|id| {
            modes.is_some_and(|m| m.iter().any(|v| v["id"] == *id))
                || config.is_some_and(|opts| {
                    flat_choices(opts)
                        .filter_map(choice_value)
                        .any(|v| v == *id)
                })
        })
        .map(Some)
        .ok_or_else(|| "ACP provider did not advertise a compatible restricted mode".into())
}

fn option_requests<'a>(
    id: &str,
    driver: &str,
    options: impl Iterator<Item = (&'a str, &'a str)>,
    read_only: bool,
) -> impl Iterator<Item = (&'static str, Value)> {
    options.filter_map(move |(key, value)| {
        let config_id = match (driver, key) {
            ("kiro", "effort") => acp::KIRO_EFFORT_CONFIG_ID,
            // An agent option selects a mode, even in a one-off model override.
            ("kiro", "agent") if !read_only => acp::KIRO_AGENT_CONFIG_ID,
            ("grok", "reasoningEffort")
            | ("antigravity", "effort" | "thought_level")
            | ("acpRegistry", "thought_level") => key,
            _ => return None,
        };
        Some(acp::build_session_set_config_option_request(
            id, config_id, value,
        ))
    })
}

#[path = "acp/negotiation.rs"]
mod negotiation;

fn acp_prompt<'a>(text: &'a str, section: &str, meta: Option<&Value>) -> Cow<'a, str> {
    if section.is_empty()
        || meta.is_some_and(|m| m.pointer("/antigravity/systemPrompt/append").is_some())
    {
        return Cow::Borrowed(text);
    }
    let mut prompt = text.to_owned();
    plan_context::append_section(&mut prompt, section);
    Cow::Owned(prompt)
}

pub(super) async fn run_acp(
    pipe: &mut Pipe,
    program: &Program,
    job: &Job,
    state: &mut Turn<'_>,
    meta: Option<&crate::provider_execution::programs::ProgramMeta>,
) -> Result {
    *state.acp_instance_home() = crate::skill_roots::program_home(program, meta);
    let info = if program.driver == "antigravity" {
        acp::antigravity_client_info(None, env!("CARGO_PKG_VERSION"))
    } else {
        acp::AcpClientInfo {
            name: "coop-code".into(),
            title: None,
            version: env!("CARGO_PKG_VERSION").into(),
        }
    };
    let hello = pipe
        .call(
            1,
            ("initialize", acp::build_turn_initialize_request(&info)),
            None,
        )
        .await?;
    let init = acp::negotiate_initialize_response(&hello).map_err(|_| "unsupported ACP version")?;
    let tools = if !job.access.read_only {
        TurnTools::open(job).await?
    } else {
        None
    };
    let mut servers = Vec::new();
    if let Some(tools) = &tools {
        let http_ok = init
            .agent_capabilities
            .as_ref()
            .is_some_and(|v| v["mcpCapabilities"]["http"] == true)
            || acp::prefers_http_mcp_transport(&program.path.to_string_lossy(), &program.args);
        if http_ok {
            servers.push(acp::AcpMcpServerConfig::Http {
                transport_type: "http".into(),
                name: "coop-code".into(),
                url: tools.session.endpoint.clone(),
                headers: vec![acp::AcpNameValue {
                    name: "Authorization".into(),
                    value: format!("Bearer {}", tools.session.raw_token),
                }],
            });
        } else if let Ok(entrypoint) = std::env::var(acp::COOP_CODE_ACP_MCP_ENTRYPOINT_ENV) {
            let node = std::env::var(acp::COOP_CODE_ACP_MCP_NODE_ENV)
                .unwrap_or_else(|_| "node".to_owned());
            let (_, stdio_cfg) = acp::build_acp_mcp_bridge_env(
                &job.thread,
                &tools.session.endpoint,
                &format!("Bearer {}", tools.session.raw_token),
                &node,
                Some(&entrypoint),
            );
            servers.push(stdio_cfg);
        }
    }
    let mounted = tools.as_ref().filter(|_| !servers.is_empty());
    let section = plan_context::instructions(
        job,
        mounted.is_some_and(|t| {
            t.definitions()
                .iter()
                .any(|tool| tool["name"] == "task_plan")
        }),
    );
    let session_meta = match program.driver {
        "antigravity" => {
            let mcp_ctx = mounted.map(|_| acp::AntigravityMcpSessionContext {
                read_only: job.access.read_only,
                mounted_profile_tier: Some(if job.access.read_only {
                    "readonly_leaf".into()
                } else {
                    "smart_tiered".into()
                }),
            });
            acp::antigravity_session_meta(
                init.agent_capabilities.as_ref(),
                section,
                mcp_ctx.as_ref(),
            )
        }
        "fx" => Some(acp::fx_session_meta()),
        _ => None,
    };
    let current = plan_context::provider_prompt(job);
    let prompt_text = acp_prompt(&current, section, session_meta.as_ref());
    let open = if let Some(previous) = &job.resume {
        // The resume builder takes a replay cursor, not session metadata.
        let (method, mut params) = acp::build_session_load_or_resume_request(
            init.generation,
            previous,
            &job.cwd,
            &servers,
            None,
            init.generation == acp::AcpProtocolGeneration::V1
                && init
                    .agent_capabilities
                    .as_ref()
                    .is_some_and(|c| c["loadSession"] == true),
        );
        if let Some(meta) = session_meta {
            params["_meta"] = meta;
        }
        (method, params)
    } else {
        acp::build_session_new_request(init.generation, &job.cwd, &servers, session_meta.as_ref())
    };
    let result = match pipe.call(2, open.clone(), None).await {
        Err(ref err) if err.is_auth_required() => {
            pipe.opening_usage = usage::Opening::default();
            let preferred = program
                .auth_method
                .as_deref()
                .or((program.driver == "antigravity")
                    .then_some(acp::ANTIGRAVITY_DEFAULT_AUTH_METHOD));
            let method = managed_auth(&init.auth_methods, preferred)?;
            let auth = pipe
                .call(
                    5,
                    (
                        acp::build_auth_request_method(init.generation),
                        json!({"methodId":method}),
                    ),
                    None,
                )
                .await?;
            if auth["authenticated"] == false
                || auth["success"] == false
                || !auth["error"].is_null()
            {
                let detail = extract_json_error(&auth["error"])
                    .or_else(|| extract_json_error(&auth))
                    .unwrap_or_default();
                let error = ProviderExecError::failed(if detail.is_empty() {
                    AUTH_REQUIRED.to_owned()
                } else {
                    format!("{AUTH_REQUIRED}: {detail}")
                });
                state.record_failure(&auth, error.as_reason().unwrap_or(AUTH_REQUIRED));
                return Err(error);
            }
            pipe.call(6, open, None).await?
        }
        result => result?,
    };
    let id = result["sessionId"]
        .as_str()
        .or(job.resume.as_deref())
        .filter(|s| !s.is_empty())
        .ok_or("missing ACP session")?
        .to_owned();
    let id = id.as_str();
    if job.resume.as_deref().is_some_and(|old| old != id) {
        return Err("ACP session changed".into());
    }
    pipe.cancel_session = Some(id.to_owned());
    if result["usage"].is_object()
        || crate::provider_registry::model_context_window(&result).is_some()
    {
        pipe.opening_usage.push(id, &result, 0)?;
    }
    negotiation::configure(pipe, program.driver, job, meta, id, init.generation, result).await?;
    pipe.opening_usage.admit(id, &mut state.compaction);
    running(job, state, id.to_owned()).await?;
    if state.compaction.has_usage() {
        usage::publish(state).await?;
    }
    if job.compact() && program.driver == "kiro" {
        if !acp::kiro_compact_supported(init.agent_capabilities.as_ref()) {
            return Err("Kiro does not advertise compaction".into());
        }
        state.compaction_started();
        let data = pipe
            .call(PROMPT_RPC, acp::build_kiro_compact_request(id), None)
            .await;
        state.compaction_finished();
        let data = data?;
        if data["success"] != true {
            return Err(failure(
                state,
                &data,
                "Kiro could not compact the conversation",
            ));
        }
        pipe.opening_usage
            .finish_kiro(id, &mut state.compaction, &data);
        if state.compaction.has_usage() {
            usage::publish(state).await?;
        }
        return Ok(());
    }
    if job.requested_compaction() && program.driver != "kiro" {
        pipe.require_compact(id, state).await?;
    }
    state.compaction.reset_breakdown();
    let blocks = acp::build_acp_prompt_blocks(
        &prompt_text,
        &job.resolved_attachments,
        acp::acp_supports_image_prompts(init.agent_capabilities.as_ref(), program.driver == "grok"),
    )
    .unwrap_or_else(|_| vec![json!({"type":"text","text":prompt_text})]);
    let prompt = acp::build_session_prompt_request(id, blocks, None);
    let result = pipe
        .call(
            PROMPT_RPC,
            prompt,
            Some(Prompt {
                job,
                state,
                driver: program.driver,
                generation: init.generation,
                prompt_steer: program.driver == "antigravity"
                    && acp::antigravity_steers_with_prompt(hello["agentInfo"]["version"].as_str()),
            }),
        )
        .await;
    pipe.stream.finish_timing(state);
    let result = result?;
    if !result["error"].is_null() {
        return Err(failure(state, &result, "ACP prompt failed"));
    }
    match result["stopReason"].as_str() {
        Some("end_turn" | "stop_sequence" | "max_turn_requests") => {}
        // V2 agents can finish with just idle. The shared terminal guard
        // checks for useful output before committing a successful turn.
        None if result["sessionUpdate"] == "state_update" && result["state"] == "idle" => {}
        Some("max_tokens") => {
            let note = "\n\n[Output truncated: provider reached max_tokens limit.]";
            if let Some((_, text)) = state.messages.last_mut()
                && !text.is_empty()
                && !text.ends_with(note)
            {
                append(text, note)?;
                state.complete_message(state.messages.len() - 1).await?;
            }
        }
        Some("cancelled") => {
            pipe.cancel_session = None;
            return Err(if *job.cancel.borrow() {
                ProviderExecError::Interrupted
            } else {
                failure(state, &result, "ACP provider cancelled the prompt")
            });
        }
        other => {
            return Err(failure(
                state,
                &result,
                &format!(
                    "ACP prompt ended without completion (stopReason: {})",
                    other.unwrap_or("missing")
                ),
            ));
        }
    }
    state.finish_active_messages().await?;
    state.complete_reasoning(None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use acp::AcpProtocolGeneration::{V1, V2};

    #[test]
    fn antigravity_delivers_checklist_once_and_keeps_reminder_out_of_system_prompt() {
        for supported in [true, false] {
            let caps = json!({"_meta":{"antigravity":{"systemPrompt":{"append":supported}}}});
            let meta = acp::antigravity_session_meta(Some(&caps), "static checklist", None);
            let prompt = acp_prompt(
                "/audit user\n\n[Active plan]",
                "static checklist",
                meta.as_ref(),
            );
            assert_eq!(prompt.contains("static checklist"), !supported);
            assert!(prompt.starts_with("/audit user\n\n[Active plan]"));
            assert_eq!(
                prompt.matches("static checklist").count(),
                usize::from(!supported)
            );
            let system = meta
                .as_ref()
                .and_then(|m| m.pointer("/antigravity/systemPrompt/append"));
            assert_eq!(
                system.and_then(Value::as_str),
                supported.then_some("static checklist")
            );
        }
    }

    #[test]
    fn validates_only_the_matching_nonempty_choice_list() -> Result {
        let request = acp::build_session_set_config_option_request("s", "effort", "high");
        for result in [
            json!({}),
            json!({"configOptions":[{"id":"mode","options":[{"id":"ask"}]}]}),
            json!({"configOptions":[{"id":"effort","options":[]}]}),
            json!({"configOptions":[{"id":"effort","options":[{"value":"high"}]}]}),
            json!({"configOptions":[{"id":"effort","options":[{"id":"high"}]}]}),
        ] {
            validate_config_request(&result, &request)?;
        }
        let result = json!({"configOptions":[
            {"id":"mode","options":[{"value":"high"}]},
            {"id":"effort","options":[{"value":"low"},{"id":"medium"}]}
        ]});
        let error = validate_config_request(&result, &request)
            .err()
            .ok_or("expected invalid effort")?;
        for detail in ["effort", "high", "low", "medium"] {
            assert!(error.to_string().contains(detail));
        }
        let malformed = json!({"configOptions":[{"id":"effort","options":[{"value":42}]}]});
        assert!(validate_config_request(&malformed, &request).is_err());
        Ok(())
    }

    #[test]
    fn registry_forwards_thought_level_without_driver_specific_keys() {
        let options = [("effort", "low"), ("thought_level", "deep")];
        let requests =
            option_requests("s", "acpRegistry", options.into_iter(), false).collect::<Vec<_>>();
        assert_eq!(
            requests,
            [acp::build_session_set_config_option_request(
                "s",
                "thought_level",
                "deep"
            )]
        );
    }

    #[test]
    fn kiro_read_only_skips_the_agent_mode_override_but_keeps_effort() {
        let options = [("agent", "custom"), ("effort", "high")];
        let requests = option_requests("s", "kiro", options.into_iter(), true).collect::<Vec<_>>();
        assert_eq!(
            requests,
            [acp::build_session_set_config_option_request(
                "s",
                "effortLevel",
                "high"
            )]
        );
    }

    #[test]
    fn maps_both_driver_options_to_their_wire_keys() {
        for (driver, first, first_key, second_key) in [
            ("kiro", "agent", "mode", "effortLevel"),
            ("antigravity", "thought_level", "thought_level", "effort"),
        ] {
            let options = [(first, "custom"), ("effort", "high")];
            let requests =
                option_requests("s", driver, options.into_iter(), false).collect::<Vec<_>>();
            assert_eq!(
                requests,
                [
                    acp::build_session_set_config_option_request("s", first_key, "custom"),
                    acp::build_session_set_config_option_request("s", second_key, "high"),
                ]
            );
        }
    }

    #[test]
    fn restricted_mode_rejects_contradictory_replies_and_live_changes() -> Result {
        check_mode(&json!({}), Some("plan"))?;
        check_mode(&json!({"modes":{"currentModeId":"plan"}}), Some("plan"))?;
        check_mode(
            &json!({"sessionUpdate":"current_mode_update","currentModeId":"readonly"}),
            None,
        )?;
        for data in [
            json!({"modeId":"plan","modes":{"currentModeId":"auto"}}),
            json!({"sessionUpdate":"current_mode_update","currentModeId":"full-access"}),
            json!({"configOptions":[{"id":"mode","currentValue":"plan"},{"id":"mode","currentValue":"agent"}]}),
            json!({"modeId":null}),
        ] {
            assert!(check_mode(&data, Some("plan")).is_err());
            assert!(check_mode(&data, None).is_err());
        }
        Ok(())
    }

    #[test]
    fn checks_v2_model_mode_and_kiro_autopilot_on_the_wire() -> Result {
        let result = json!({"configOptions":[
            {"id":"model","options":[{"id":"m1"}]},
            {"id":"mode","options":[{"id":"plan"}]},
            {"id":"autopilot","options":[{"value":"on"}]}
        ]});
        assert_eq!(restricted_mode(&result, true)?, Some("plan"));
        for request in [
            acp::build_session_set_model_request(V2, "s", "m2"),
            acp::build_session_set_mode_request(V2, "s", "ask"),
            acp::build_session_set_config_option_request("s", "autopilot", "off"),
        ] {
            assert!(validate_config_request(&result, &request).is_err());
        }
        validate_config_request(
            &result,
            &acp::build_session_set_model_request(V1, "s", "m2"),
        )?;
        validate_config_request(
            &result,
            &acp::build_session_set_mode_request(V1, "s", "ask"),
        )
    }
}
