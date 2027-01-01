//! Exercise the actual newline-delimited ACP transport without installing an agent.
use super::*;
use crate::provider_execution::{
    ProviderExecution,
    programs::Programs,
    tests::{TestResult, dispatch, fixture},
};
use acp::AcpProtocolGeneration::V1;
use std::{
    io::{BufRead, Write},
    process::Stdio,
    sync::Arc,
};

const DRIVER: &str = "antigravity";
const CARBON: &str = "gemini-4-carbon";
const NEON: &str = "gemini-4-neon";
const ORCHESTRATOR: &str = "gemini-pro-orchestrator";

fn scripted_acp_peer() -> TestResult {
    let mut lines = std::io::stdin().lock().lines();
    let mut out = std::io::stdout().lock();
    writeln!(out, "peer ready")?;
    out.flush()?;
    let script: Vec<Value> = serde_json::from_str(&lines.next().ok_or("script")??)?;
    assert!(!script.is_empty());
    for step in script {
        let request: Value = serde_json::from_str(&lines.next().ok_or("request")??)?;
        assert_eq!(request["method"], step["method"]);
        assert_eq!(request["params"], step["params"]);
        if let Some(options) = step.get("update") {
            let notification = json!({"jsonrpc":"2.0","method":"session/update",
                "params":{"sessionId":"s","update":{"sessionUpdate":"config_option_update",
                "configOptions":options}}});
            writeln!(out, "{notification}")?;
        }
        let response = json!({"jsonrpc":"2.0","id":request["id"],"result":step["result"]});
        writeln!(out, "{response}")?;
        out.flush()?;
    }
    assert!(lines.next().is_none(), "unexpected configuration request");
    Ok(())
}

fn step((method, params): Request, result: Value) -> Value {
    json!({"method":method,"params":params,"result":result})
}

fn option(key: &str, value: &str, result: Value) -> Value {
    step(
        acp::build_session_set_config_option_request("s", key, value),
        result,
    )
}

async fn replay(
    model: &str,
    level: Option<&str>,
    script: Vec<Value>,
    expect_error: bool,
) -> TestResult<Vec<Value>> {
    let (dir, sink) = fixture()?;
    let path = std::env::current_exe()?;
    let config = json!({"binaryPath":path});
    let meta = ProgramMeta {
        acp_cache: acp_models::Cache::new(&dir.0, "work", DRIVER, &config, &path),
        ..Default::default()
    };
    let program = Program {
        driver: DRIVER,
        path: path.clone(),
        args: vec![],
        environment: vec![],
        auth_method: None,
    };
    let service = ProviderExecution::configured(
        sink.clone(),
        None,
        None,
        Default::default(),
        None,
        Programs::from([(DRIVER.into(), program)]),
    )?;
    let mut commit = dispatch(&sink, "wire", DRIVER)?;
    let options: Vec<_> = level
        .into_iter()
        .map(|value| json!({"id":"thought_level","value":value}))
        .collect();
    let run = commit
        .events
        .iter_mut()
        .find(|row| row.event.event_type == "run.created")
        .ok_or("run")?;
    run.event.payload["modelSelection"] =
        json!({"instanceId":DRIVER,"model":model,"options":options});
    service.submit(&commit, &dir.0)?;
    let mut job = service.jobs.lock().drain().next().ok_or("job")?.1;
    let job = Arc::get_mut(&mut job).ok_or("shared job")?;
    job.access.read_only = true;

    let name = module_path!().split_once("::").ok_or("module")?.1;
    let mut child = tokio::process::Command::new(&path)
        .args([
            "--exact",
            &format!("{name}::mixed_agy_selects_base_then_target_levels_then_plan"),
            "--nocapture",
        ])
        .env("COOP_TEST_ACP_PEER", "1")
        .current_dir(&dir.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut pipe = Pipe {
        partial_frame: Frames::default(),
        opening_usage: usage::Opening::default(),
        stream: stream::Stream::default(),
        cancel_session: None,
        prompt_sent: false,
        compact_session: None,
        input: child.stdin.take().ok_or("stdin")?,
        output: BufReader::new(child.stdout.take().ok_or("stdout")?),
    };
    timeout(Duration::from_secs(15), async {
        // Skip libtest's banner before starting the JSON-RPC exchange.
        let mut line = String::new();
        while !line.ends_with("peer ready\n") {
            if pipe.output.read_line(&mut line).await? == 0 {
                return Err("missing peer".into());
            }
        }
        pipe.send(json!(script)).await?;
        let opened = pipe.call(2, ("session/new", json!({})), None).await?;
        let result = configure(&mut pipe, DRIVER, job, Some(&meta), "s", V1, opened).await;
        drop(pipe.input);
        assert!(child.wait().await?.success());
        if expect_error {
            let error = result.err().ok_or("expected ACP configuration error")?;
            assert!(
                matches!(
                    error.as_reason(),
                    Some(
                        "invalid ACP configuration response"
                            | "ACP provider rejected configuration"
                            | "ACP provider did not select requested model"
                            | "ACP provider did not apply requested thought level"
                            | "ACP provider rejected restricted mode"
                    )
                ),
                "{error}"
            );
        } else {
            assert!(result?);
        }
        TestResult::Ok(())
    })
    .await??;
    let mut models = [CARBON, NEON, ORCHESTRATOR, "gemini-4-carbon-high"]
        .map(|slug| json!({"slug":slug,"capabilities":{"optionDescriptors":[]}}));
    acp_models::hydrate(&dir.0, "work", DRIVER, &config, &mut models);
    Ok(models.into())
}

fn options(model: &str, mode: &str, current: &str, levels: &[&str]) -> Value {
    let mut options = vec![
        json!({"id":"model","currentValue":model,"options":[{"group":"models","options":[
            {"value":NEON},{"value":CARBON},{"value":ORCHESTRATOR}]}]}),
        json!({"id":"mode","currentValue":mode,"options":[{"value":"default"},{"value":"plan"}]}),
    ];
    if !levels.is_empty() {
        let choices: Vec<_> = levels.iter().map(|value| json!({"value":value})).collect();
        options.push(json!({"id":"thought_level","currentValue":current,"options":choices}));
    }
    json!(options)
}

fn open(mixed: bool) -> Result<Value> {
    let mut result = super::model_tests::agy_inventory()?;
    result["sessionId"] = json!("s");
    result["modes"] = json!({"availableModes":[{"id":"plan"},{"id":"read-only"}]});
    let mut request = step(("session/new", json!({})), result);
    if mixed {
        request["update"] = options(NEON, "default", "low", &["low", "medium", "high", "xhigh"]);
    }
    Ok(request)
}

#[tokio::test]
async fn mixed_agy_selects_base_then_target_levels_then_plan() -> TestResult {
    if std::env::var_os("COOP_TEST_ACP_PEER").is_some() {
        return scripted_acp_peer();
    }
    for (requested, level, applied) in [
        (CARBON, Some("xhigh"), "high"),
        ("Gemini 4 Carbon", Some("medium"), "medium"),
        ("gemini-4-carbon-low", None, "low"),
        ("gemini-4-carbon-high", Some("low"), "low"),
    ] {
        let snapshot = |level: &str, mode: &str| {
            json!({
                "models":{"currentModelId":format!("{CARBON}-{level}")},
                "configOptions":options(CARBON,mode,level,&["low","medium","high"])
            })
        };
        let script = vec![
            open(true)?,
            option("model", CARBON, snapshot("medium", "default")),
            option("thought_level", applied, snapshot(applied, "default")),
            option("mode", "plan", snapshot(applied, "plan")),
        ];
        let models = replay(requested, level, script, false).await?;
        let learned = &models[0]["capabilities"]["optionDescriptors"][0];
        assert_eq!(learned["currentValue"], applied);
        assert_eq!(learned["options"].as_array().map(Vec::len), Some(3));
        assert!(
            models[1..]
                .iter()
                .all(|m| m.get("capabilitiesProbed").is_none())
        );
    }
    Ok(())
}

#[tokio::test]
async fn orchestrator_skips_reasoning_and_persists_empty_choices() -> TestResult {
    let script = vec![
        open(true)?,
        option(
            "model",
            ORCHESTRATOR,
            json!({"models":{"currentModelId":ORCHESTRATOR},
            "configOptions":options(ORCHESTRATOR,"default","",&[])}),
        ),
        option("mode", "plan", json!({})),
    ];
    let models = replay(ORCHESTRATOR, Some("xhigh"), script, false).await?;
    assert_eq!(models[2]["capabilitiesProbed"], true);
    assert_eq!(models[2]["capabilities"]["optionDescriptors"], json!([]));
    Ok(())
}

#[tokio::test]
async fn legacy_switch_ignores_delayed_options_on_empty_acks() -> TestResult {
    let stale = options(NEON, "default", "xhigh", &["xhigh"]);
    let mut switch = step(
        acp::build_session_set_model_request(V1, "s", "gemini-4-carbon-high"),
        json!({}),
    );
    switch["update"] = stale.clone();
    let mut mode = step(
        acp::build_session_set_mode_request(V1, "s", "read-only"),
        Value::Null,
    );
    mode["update"] = stale;
    let models = replay(
        CARBON,
        Some("xhigh"),
        vec![open(false)?, switch, mode],
        false,
    )
    .await?;
    let learned = &models[0]["capabilities"]["optionDescriptors"][0];
    assert_eq!(learned["currentValue"], "high");
    assert_eq!(learned["options"].as_array().map(Vec::len), Some(3));
    Ok(())
}

#[tokio::test]
async fn current_base_applies_implicit_level_and_checks_tier_and_mode() -> TestResult {
    for invalid in ["", "tier", "mode"] {
        let tier = if invalid == "tier" { "medium" } else { "high" };
        let mut script = vec![
            open(true)?,
            option(
                "thought_level",
                "high",
                json!({
                    "models":{"currentModelId":format!("{NEON}-{tier}")},
                    "configOptions":options(NEON, "default", "high", &["low","high","xhigh"])
                }),
            ),
        ];
        if invalid != "tier" {
            let mode = if invalid == "mode" { "default" } else { "plan" };
            script.push(option("mode", "plan", json!({"modeId":mode})));
        }
        let models = replay("gemini-4-neon-high", None, script, !invalid.is_empty()).await?;
        assert_eq!(models[1]["capabilitiesProbed"] == true, invalid.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn rejected_switch_never_publishes_choices() -> TestResult {
    for result in [
        json!({"sessionId":"other"}),
        json!({"success":false}),
        json!({"models":{"currentModelId":"gemini-4-neon-low"},
            "configOptions":options(CARBON,"default","high",&["high"])}),
        json!({"models":{"currentModelId":"gemini-4-carbon-high"},
            "configOptions":options(NEON,"default","high",&["high"])}),
    ] {
        let script = vec![open(true)?, option("model", CARBON, result)];
        let models = replay(CARBON, Some("high"), script, true).await?;
        assert_eq!(models.len(), 4);
        assert!(models.iter().all(|m| m.get("capabilitiesProbed").is_none()));
    }
    Ok(())
}
