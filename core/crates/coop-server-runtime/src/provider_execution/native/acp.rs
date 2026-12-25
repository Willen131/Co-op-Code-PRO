//! ACP session lifecycle for native ACP-family providers.
use super::*;

pub(super) fn managed_auth<'a>(methods: &'a [Value], configured: Option<&str>) -> Result<&'a str> {
    methods
        .iter()
        .find_map(|method| {
            let id = method["id"].as_str().filter(|s| !s.trim().is_empty())?;
            (configured.is_none_or(|v| v == id)
                && (method.get("type").is_none() || method["type"] == "agent"))
                .then_some(id)
        })
        .ok_or("no compatible agent-managed ACP authentication method")
}

pub(super) fn restricted_mode(result: &Value, read_only: bool) -> Result<&'static str> {
    let modes = result["modes"]["availableModes"].as_array();
    let config = result["configOptions"]
        .as_array()
        .and_then(|opts| opts.iter().find(|o| o["id"] == "mode"));
    let candidates = if read_only {
        &["read-only", "readonly", "plan"][..]
    } else {
        &["approval-required", "ask", "manual"][..]
    };
    candidates
        .iter()
        .copied()
        .find(|id| {
            modes.is_some_and(|m| m.iter().any(|v| v["id"] == *id))
                || config.is_some_and(|c| {
                    c["options"]
                        .as_array()
                        .is_some_and(|opts| opts.iter().any(|v| v["value"] == *id))
                })
        })
        .ok_or("ACP provider did not advertise a compatible restricted mode")
}

pub(super) async fn run_acp(
    pipe: &mut Pipe,
    program: &Program,
    job: &Job,
    state: &mut Turn<'_>,
) -> Result {
    let mut text = String::new();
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
            (
                "initialize",
                acp::build_negotiating_initialize_request(&info, None, None),
            ),
            None,
            &mut text,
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
    let session_meta = match program.driver {
        "antigravity" => {
            let mcp_ctx = tools.as_ref().map(|_| acp::AntigravityMcpSessionContext {
                read_only: job.access.read_only,
                mounted_profile_tier: Some(if job.access.read_only {
                    "readonly_leaf".into()
                } else {
                    "smart_tiered".into()
                }),
            });
            acp::antigravity_session_meta(init.agent_capabilities.as_ref(), "", mcp_ctx.as_ref())
        }
        "fx" => Some(acp::fx_session_meta()),
        _ => None,
    };
    let open = if let Some(previous) = &job.resume {
        acp::build_session_load_or_resume_request(
            init.generation,
            previous,
            &job.cwd,
            &servers,
            session_meta.as_ref(),
            init.generation == acp::AcpProtocolGeneration::V1
                && init
                    .agent_capabilities
                    .as_ref()
                    .is_some_and(|c| c["loadSession"] == true),
        )
    } else {
        acp::build_session_new_request(init.generation, &job.cwd, &servers, session_meta.as_ref())
    };
    let result = match pipe.call(2, open.clone(), None, &mut text).await {
        Err(AUTH_REQUIRED) => {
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
                    &mut text,
                )
                .await?;
            if auth["authenticated"] == false
                || auth["success"] == false
                || !auth["error"].is_null()
            {
                return Err(AUTH_REQUIRED);
            }
            pipe.call(6, open, None, &mut text).await?
        }
        result => result?,
    };
    let id = result["sessionId"]
        .as_str()
        .or(job.resume.as_deref())
        .filter(|s| !s.is_empty())
        .ok_or("missing ACP session")?;
    if job.resume.as_deref().is_some_and(|old| old != id) {
        return Err("ACP session changed");
    }
    let selected = model(job)?;
    if program.driver == "fx"
        && let Some(opts) = result["configOptions"].as_array()
    {
        let avail: Vec<String> = opts
            .iter()
            .filter_map(|o| o["id"].as_str().map(str::to_owned))
            .collect();
        if let Ok(reqs) = acp::build_fx_config_requests(
            id,
            &avail,
            (selected != "default").then_some(selected),
            option(job),
        ) {
            for (i, req) in reqs.into_iter().enumerate() {
                pipe.call(30 + i as u32, req, None, &mut text).await?;
            }
        }
    } else {
        if selected != "default" && result["models"]["currentModelId"] != selected {
            pipe.call(
                3,
                if matches!(program.driver, "fx" | "kiro") {
                    acp::build_session_set_config_option_request(id, "model", selected)
                } else {
                    acp::build_session_set_model_request(init.generation, id, selected)
                },
                None,
                &mut text,
            )
            .await?;
        }
        if let Some((opt_id, opt_val)) = option_pair(job) {
            let key = match (program.driver, opt_id) {
                ("kiro", "effort") => Some(acp::KIRO_EFFORT_CONFIG_ID),
                ("kiro", "agent") => Some(acp::KIRO_AGENT_CONFIG_ID),
                ("fx", "effort") => Some(acp::FX_EFFORT_CONFIG_ID),
                ("grok", "reasoningEffort") => Some("reasoningEffort"),
                ("antigravity", "effort") => Some("effort"),
                _ => None,
            };
            if let Some(config_key) = key {
                pipe.call(
                    7,
                    acp::build_session_set_config_option_request(id, config_key, opt_val),
                    None,
                    &mut text,
                )
                .await?;
            }
        }
    }
    if !full(job) {
        if program.driver == "kiro" {
            pipe.call(
                8,
                acp::build_session_set_config_option_request(
                    id,
                    acp::KIRO_AUTOPILOT_CONFIG_ID,
                    "off",
                ),
                None,
                &mut text,
            )
            .await?;
        }
        if job.access.read_only || !matches!(program.driver, "grok" | "kiro") {
            let mode = restricted_mode(&result, job.access.read_only)?;
            let request = if result["modes"]["availableModes"].is_array() {
                acp::build_session_set_mode_request(init.generation, id, mode)
            } else {
                acp::build_session_set_config_option_request(id, "mode", mode)
            };
            let applied = pipe.call(9, request, None, &mut text).await?;
            if applied["modeId"].as_str().is_some_and(|m| m != mode)
                || applied["configOptions"].as_array().is_some_and(|opts| {
                    opts.iter()
                        .any(|v| v["id"] == "mode" && v["currentValue"] != mode)
                })
            {
                return Err("ACP provider rejected restricted mode");
            }
        }
    }
    running(job, state, id.to_owned()).await?;
    if job.compact() && program.driver == "kiro" {
        if !acp::kiro_compact_supported(init.agent_capabilities.as_ref()) {
            return Err("Kiro does not advertise compaction");
        }
        let data = pipe
            .call(4, acp::build_kiro_compact_request(id), None, &mut text)
            .await?;
        if data["success"] != true {
            return Err("Kiro could not compact the conversation");
        }
        state.compaction.finish("kiro", &data);
        return Ok(());
    }
    if job.requested_compaction() && program.driver != "kiro" {
        pipe.require_compact(id).await?;
    }
    let blocks = acp::build_acp_prompt_blocks(
        &job.text,
        &job.resolved_attachments,
        acp::acp_supports_image_prompts(
            init.agent_capabilities.as_ref(),
            program.driver == "grok",
        ),
    )
    .unwrap_or_else(|_| vec![json!({"type":"text","text":job.text})]);
    let prompt = acp::build_session_prompt_request(id, blocks, None);
    let result = pipe
        .call(
            4,
            prompt,
            Some(Prompt {
                job,
                state,
                driver: program.driver,
                generation: init.generation,
                last_flush: None,
            }),
            &mut text,
        )
        .await?;
    match result["stopReason"].as_str() {
        Some("end_turn") => {}
        Some("cancelled") => return Err("interrupted"),
        _ => return Err("ACP prompt ended without completion"),
    }
    if !text.is_empty() {
        if state.messages.is_empty() {
            state
                .messages
                .push((format!("acp:{}", job.attempt["id"]), text));
        } else {
            state.messages[0].1 = text;
        }
    }
    Ok(())
}
