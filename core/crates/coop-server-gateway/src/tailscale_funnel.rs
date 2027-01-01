//! Manage the external MCP listener's public Tailscale HTTPS route.
//! Only 8443 and 10000, with an exclusive root proxy to the verified loopback listener.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use crate::GatewayError;
use crate::tailscale::{
    ServeRouteOwnership as Route, TAILSCALE_SERVE_TIMEOUT_MS, TAILSCALE_STATUS_TIMEOUT_MS,
    TailscaleCommandRunner, TailscaleController, TailscaleStderrDiagnostic as Diagnostic,
    TokioTailscaleRunner, sanitize_tailscale_stderr,
};

pub struct TailscaleFunnelController {
    runner: Arc<dyn TailscaleCommandRunner>,
    // The CLI's off command takes no target. Keep the local port for a fresh check before removal.
    targets: Mutex<BTreeMap<u16, u16>>,
}

fn failure(diagnostic: Diagnostic, reason: &str) -> GatewayError {
    GatewayError::Tailscale {
        diagnostic,
        reason: reason.into(),
    }
}

fn conflict() -> GatewayError {
    failure(
        Diagnostic::ServeConflict,
        "Funnel route ownership not verified",
    )
}

fn validate_port(port: u16) -> Result<(), GatewayError> {
    if matches!(port, 8443 | 10000) {
        Ok(())
    } else {
        Err(failure(
            Diagnostic::ServeConflict,
            "unsupported Funnel port",
        ))
    }
}

fn proxy(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

impl TailscaleFunnelController {
    pub fn system() -> Self {
        Self::new(Arc::new(TokioTailscaleRunner::default_binary()))
    }

    pub fn new(runner: Arc<dyn TailscaleCommandRunner>) -> Self {
        Self {
            runner,
            targets: Mutex::default(),
        }
    }

    async fn command(&self, args: &[&str], timeout_ms: u64) -> Result<String, GatewayError> {
        let out = self
            .runner
            .run(args, Duration::from_millis(timeout_ms))
            .await?;
        if out.status_code != 0 {
            return Err(failure(
                sanitize_tailscale_stderr(&out.stderr),
                "Tailscale Funnel command failed",
            ));
        }
        Ok(out.stdout)
    }

    async fn inspect(&self, public_port: u16, local_port: u16) -> Result<Route, GatewayError> {
        validate_port(public_port)?;
        if matches!(local_port, 0 | 443) {
            return Err(failure(
                Diagnostic::ServeConflict,
                "invalid MCP listener port",
            ));
        }
        let status = TailscaleController::new(self.runner.clone())
            .status()
            .await?;
        if !status.running {
            return Err(failure(Diagnostic::NotRunning, "Tailscale is offline"));
        }
        let host = status.dns_name.ok_or_else(|| {
            failure(
                Diagnostic::HttpsNotEnabled,
                "Tailscale DNS name unavailable",
            )
        })?;
        let raw = self
            .command(&["serve", "status", "--json"], TAILSCALE_STATUS_TIMEOUT_MS)
            .await?;
        let config: Value = serde_json::from_str(&raw).map_err(|_| invalid_config())?;
        if config.is_null() {
            return Ok(Route::None);
        }
        classify(&config, &host, public_port, local_port)
    }

    pub async fn ownership(
        &self,
        public_port: u16,
        local_port: u16,
    ) -> Result<Route, GatewayError> {
        let mut targets = self.targets.lock().await;
        targets.remove(&public_port);
        let route = self.inspect(public_port, local_port).await?;
        if route == Route::Ours {
            targets.insert(public_port, local_port);
        }
        Ok(route)
    }

    pub async fn enable_funnel(
        &self,
        public_port: u16,
        local_port: u16,
    ) -> Result<(), GatewayError> {
        let mut targets = self.targets.lock().await;
        targets.remove(&public_port);
        match self.inspect(public_port, local_port).await? {
            Route::Ours => {}
            Route::Other | Route::Public => return Err(conflict()),
            Route::None => {
                let https = format!("--https={public_port}");
                self.command(
                    &["funnel", "--bg", &https, &proxy(local_port)],
                    TAILSCALE_SERVE_TIMEOUT_MS,
                )
                .await?;
            }
        }
        targets.insert(public_port, local_port);
        Ok(())
    }

    /// Call ownership or enable_funnel on this controller before disabling a route.
    pub async fn disable_funnel(&self, public_port: u16) -> Result<(), GatewayError> {
        validate_port(public_port)?;
        let mut targets = self.targets.lock().await;
        let local_port = targets.remove(&public_port).ok_or_else(conflict)?;
        match self.inspect(public_port, local_port).await? {
            Route::None => {}
            Route::Other | Route::Public => return Err(conflict()),
            Route::Ours => {
                let https = format!("--https={public_port}");
                self.command(
                    &["funnel", &https, "--set-path=/", "off"],
                    TAILSCALE_SERVE_TIMEOUT_MS,
                )
                .await?;
            }
        }
        Ok(())
    }
}

fn invalid_config() -> GatewayError {
    failure(
        Diagnostic::UnknownError,
        "invalid Tailscale serve configuration",
    )
}

fn section<'a>(config: &'a Value, key: &str) -> Result<&'a Map<String, Value>, GatewayError> {
    static EMPTY: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);
    match config.as_object().ok_or_else(invalid_config)?.get(key) {
        None | Some(Value::Null) => Ok(&EMPTY),
        Some(value) => value.as_object().ok_or_else(invalid_config),
    }
}

fn classify(
    config: &Value,
    host: &str,
    public_port: u16,
    local_port: u16,
) -> Result<Route, GatewayError> {
    for key in ["Foreground", "Services"] {
        for child in section(config, key)?.values() {
            if classify(child, host, public_port, local_port)? != Route::None {
                return Ok(Route::Other);
            }
        }
    }

    let address = format!("{host}:{public_port}");
    let suffix = format!(":{public_port}");
    let mut public = false;
    for (key, allowed) in section(config, "AllowFunnel")? {
        if key.ends_with(&suffix) && allowed.as_bool().ok_or_else(invalid_config)? {
            if public || !key.eq_ignore_ascii_case(&address) {
                return Ok(Route::Other);
            }
            public = true;
        }
    }

    let tcp = section(config, "TCP")?.get(&public_port.to_string());
    let mut sites = section(config, "Web")?
        .iter()
        .filter(|(key, _)| key.ends_with(&suffix));
    let Some((key, site)) = sites.next() else {
        return Ok(if public || tcp.is_some() {
            Route::Other
        } else {
            Route::None
        });
    };
    if !public
        || !key.eq_ignore_ascii_case(&address)
        || sites.next().is_some()
        || tcp.is_some_and(|entry| entry != &json!({"HTTPS": true}))
        || site.get("Handlers") != Some(&json!({"/": {"Proxy": proxy(local_port)}}))
    {
        return Ok(Route::Other);
    }
    Ok(Route::Ours)
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;

    use parking_lot::Mutex as Lock;

    use super::*;
    use crate::tailscale::TailscaleCommandOutput;

    #[derive(Default)]
    struct FakeRunner {
        config: Lock<String>,
        calls: Lock<Vec<Vec<String>>>,
        stderr: Option<&'static str>,
    }

    impl FakeRunner {
        fn set_config(&self, config: Value) {
            *self.config.lock() = config.to_string();
        }
    }

    impl TailscaleCommandRunner for FakeRunner {
        fn run<'a>(
            &'a self,
            args: &'a [&'a str],
            timeout: Duration,
        ) -> Pin<Box<dyn Future<Output = Result<TailscaleCommandOutput, GatewayError>> + Send + 'a>>
        {
            Box::pin(async move {
                self.calls
                    .lock()
                    .push(args.iter().map(|s| s.to_string()).collect());
                let (stdout, timeout_ms) = match args {
                    ["status", "--json"] => (
                        r#"{"BackendState":"Running","Self":{"DNSName":"PC.tail.ts.net."}}"#.into(),
                        TAILSCALE_STATUS_TIMEOUT_MS,
                    ),
                    ["serve", "status", "--json"] => {
                        (self.config.lock().clone(), TAILSCALE_STATUS_TIMEOUT_MS)
                    }
                    _ => (String::new(), TAILSCALE_SERVE_TIMEOUT_MS),
                };
                assert_eq!(timeout, Duration::from_millis(timeout_ms));
                let (status_code, stderr) = match (args.first(), self.stderr) {
                    (Some(&"funnel"), Some(reason)) => (1, reason.into()),
                    _ => (0, String::new()),
                };
                Ok(TailscaleCommandOutput {
                    status_code,
                    stdout,
                    stderr,
                })
            })
        }
    }

    fn owned(port: u16) -> Value {
        let address = format!("pc.tail.ts.net:{port}");
        json!({
            "AllowFunnel": { (address.clone()): true },
            "TCP": { (port.to_string()): {"HTTPS": true} },
            "Web": { (address): {"Handlers": {"/": {"Proxy": "http://127.0.0.1:3774"}}} }
        })
    }

    #[tokio::test]
    async fn unsupported_ports_never_reach_the_cli() {
        let runner = Arc::new(FakeRunner::default());
        let controller = TailscaleFunnelController::new(runner.clone());
        for port in [0, 80, 443, 8444, 9999, u16::MAX] {
            assert!(controller.ownership(port, 3774).await.is_err());
            assert!(controller.enable_funnel(port, 3774).await.is_err());
            assert!(controller.disable_funnel(port).await.is_err());
        }
        for port in [0, 443] {
            assert!(controller.enable_funnel(8443, port).await.is_err());
        }
        assert!(controller.disable_funnel(8443).await.is_err());
        assert!(runner.calls.lock().is_empty());
    }

    #[tokio::test]
    async fn changes_only_the_requested_root_and_preserves_mobile_serve() -> Result<(), GatewayError>
    {
        for port in [8443, 10000] {
            let runner = Arc::new(FakeRunner::default());
            let controller = TailscaleFunnelController::new(runner.clone());
            runner.set_config(json!({
                "TCP": {"443": {"HTTPS": true}},
                "Web": {"pc.tail.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:3773"}}}},
                "Foreground": {"other": {"TCP": {"8080": {}}}}
            }));
            assert_eq!(controller.ownership(port, 3774).await?, Route::None);
            controller.enable_funnel(port, 3774).await?;
            runner.set_config(owned(port));
            controller.enable_funnel(port, 3774).await?;
            assert_eq!(controller.ownership(port, 3774).await?, Route::Ours);
            controller.disable_funnel(port).await?;

            let https = format!("--https={port}");
            let calls = runner.calls.lock();
            let mutations: Vec<_> = calls.iter().filter(|args| args[0] == "funnel").collect();
            assert_eq!(mutations.len(), 2);
            assert_eq!(
                mutations[0].as_slice(),
                ["funnel", "--bg", &https, "http://127.0.0.1:3774"]
            );
            assert_eq!(
                mutations[1].as_slice(),
                ["funnel", &https, "--set-path=/", "off"]
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn refuses_private_shared_foreground_and_unrelated_routes() -> Result<(), GatewayError> {
        let runner = Arc::new(FakeRunner::default());
        let controller = TailscaleFunnelController::new(runner.clone());
        let address = "pc.tail.ts.net:8443";
        let mut private = owned(8443);
        private["AllowFunnel"][address] = json!(false);
        let mut shared = owned(8443);
        shared["Web"][address]["Handlers"]["/other"] = json!({"Text": "another app"});
        let mut other_host = owned(8443);
        other_host["Web"]["other.tail.ts.net:8443"] = json!({});
        let mut different_funnel = owned(8443);
        different_funnel["AllowFunnel"] = json!({"other.tail.ts.net:8443": true});
        let mut forward = owned(8443);
        forward["TCP"]["8443"]["TCPForward"] = json!("127.0.0.1:3774");
        let mut foreground = owned(8443);
        foreground["Foreground"] = json!({"other": {"TCP": {"8443": {"HTTPS": true}}}});
        let mut configs = vec![
            private,
            shared,
            other_host,
            different_funnel,
            forward,
            foreground,
            json!({"TCP": {"8443": {"HTTPS": true}}}),
            json!({"AllowFunnel": {"pc.tail.ts.net:8443": true}}),
            json!({"Services": {"svc:other": owned(8443)}}),
            json!({"Foreground": {"session": owned(8443)}}),
        ];
        for target in [
            "http://127.0.0.1:3773",
            "http://127.0.0.1:3774/other",
            "http://127.0.0.1:3774@other.invalid",
            "http://localhost:3774",
            "https://127.0.0.1:3774",
        ] {
            let mut config = owned(8443);
            config["Web"][address]["Handlers"]["/"]["Proxy"] = json!(target);
            configs.push(config);
        }
        for config in configs {
            runner.set_config(config);
            assert_eq!(controller.ownership(8443, 3774).await?, Route::Other);
            assert!(controller.enable_funnel(8443, 3774).await.is_err());
            assert!(controller.disable_funnel(8443).await.is_err());
        }
        assert!(runner.calls.lock().iter().all(|args| args[0] != "funnel"));
        Ok(())
    }

    #[tokio::test]
    async fn rechecks_the_verified_target_before_removal() -> Result<(), GatewayError> {
        let runner = Arc::new(FakeRunner::default());
        let controller = TailscaleFunnelController::new(runner.clone());
        runner.set_config(owned(8443));
        assert_eq!(controller.ownership(8443, 3774).await?, Route::Ours);
        let mut replaced = owned(8443);
        replaced["Web"]["pc.tail.ts.net:8443"]["Handlers"]["/"]["Proxy"] =
            json!("http://127.0.0.1:3775");
        runner.set_config(replaced);
        assert!(controller.disable_funnel(8443).await.is_err());
        runner.set_config(owned(8443));
        assert!(controller.disable_funnel(8443).await.is_err());
        assert!(runner.calls.lock().iter().all(|args| args[0] != "funnel"));
        Ok(())
    }

    #[tokio::test]
    async fn invalid_status_never_permits_a_write() {
        let runner = Arc::new(FakeRunner::default());
        let controller = TailscaleFunnelController::new(runner.clone());
        for raw in [
            "",
            "[]",
            r#"{"Foreground":{"x":null}}"#,
            r#"{"Web":[]}"#,
            r#"{"TCP":"unknown"}"#,
            r#"{"AllowFunnel":{"pc.tail.ts.net:8443":"yes"}}"#,
        ] {
            *runner.config.lock() = raw.into();
            assert!(controller.enable_funnel(8443, 3774).await.is_err());
        }
        assert!(runner.calls.lock().iter().all(|args| args[0] != "funnel"));
    }

    #[tokio::test]
    async fn diagnostics_never_include_raw_command_output() {
        let runner = Arc::new(FakeRunner {
            stderr: Some("permission denied tskey-test-secret"),
            ..Default::default()
        });
        runner.set_config(Value::Null);
        let controller = TailscaleFunnelController::new(runner);
        assert!(matches!(
            controller.enable_funnel(10000, 3774).await,
            Err(GatewayError::Tailscale {
                diagnostic: Diagnostic::PermissionDenied, reason
            }) if !reason.contains("tskey")
        ));
    }
}
