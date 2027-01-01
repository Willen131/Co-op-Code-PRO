//! Tailscale CLI port-443 non-Funnel serve controller (`status --json`, `serve status --json` ownership, sanitized diagnostics)
//! Refuses Funnel (`AllowFunnel` -> `Public`), drains subprocess output under timeouts, and strips `tskey-*` secrets from diagnostics

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::GatewayError;

pub const TAILSCALE_STATUS_TIMEOUT_MS: u64 = 3_500;
pub const TAILSCALE_SERVE_TIMEOUT_MS: u64 = 10_000;

#[cfg(test)]
#[test]
fn mobile_serve_respects_other_owners_and_any_public_443() -> Result<(), GatewayError> {
    for (raw, expected) in [
        (
            r#"{"AllowFunnel":{"other.tail.ts.net:443":true}}"#,
            ServeRouteOwnership::Public,
        ),
        (
            r#"{"TCP":{"443":{"TCPForward":"elsewhere:80"}}}"#,
            ServeRouteOwnership::Other,
        ),
        (
            r#"{"Web":{"other.tail.ts.net:8443":{}}}"#,
            ServeRouteOwnership::None,
        ),
        (
            r#"{"Foreground":{"a":{"TCP":{"8443":{}}}}}"#,
            ServeRouteOwnership::None,
        ),
    ] {
        assert_eq!(
            parse_mobile_serve_route(raw, "pc.tail.ts.net", 4200)?,
            expected
        );
    }
    assert!(parse_mobile_serve_route("[]", "pc.tail.ts.net", 4200).is_err());
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TailscaleStderrDiagnostic {
    NotInstalled,
    NotRunning,
    PermissionDenied,
    HttpsNotEnabled,
    ServeConflict,
    UnknownError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleStatus {
    pub running: bool,
    pub dns_name: Option<String>,
    pub tailnet_ipv4s: Vec<String>,
    pub https_capable: bool,
    pub magic_dns_enabled: bool,
    pub login_name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServeRouteOwnership {
    None,
    Ours,
    Other,
    Public,
}

#[derive(Debug, Clone)]
pub struct TailscaleCommandOutput {
    pub status_code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait TailscaleCommandRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        args: &'a [&'a str],
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<TailscaleCommandOutput, GatewayError>> + Send + 'a>>;
}

#[derive(Debug, Default)]
pub struct TokioTailscaleRunner {
    binary: String,
}

impl TokioTailscaleRunner {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
        }
    }

    pub fn default_binary() -> Self {
        let bin = if cfg!(windows) {
            "tailscale.exe"
        } else {
            "tailscale"
        };
        Self::new(bin)
    }
}

impl TailscaleCommandRunner for TokioTailscaleRunner {
    fn run<'a>(
        &'a self,
        args: &'a [&'a str],
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<TailscaleCommandOutput, GatewayError>> + Send + 'a>>
    {
        Box::pin(async move {
            let mut cmd = coop_process_guard::silent_tokio_command(&self.binary);
            cmd.args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);
            let fut = cmd.output();
            let output = tokio::time::timeout(timeout, fut)
                .await
                .map_err(|_| GatewayError::Tailscale {
                    diagnostic: TailscaleStderrDiagnostic::NotRunning,
                    reason: String::from("tailscale command timed out"),
                })?
                .map_err(|err| {
                    let diag = if err.kind() == std::io::ErrorKind::NotFound {
                        TailscaleStderrDiagnostic::NotInstalled
                    } else {
                        TailscaleStderrDiagnostic::UnknownError
                    };
                    GatewayError::Tailscale {
                        diagnostic: diag,
                        reason: format!("spawn tailscale failed: {err}"),
                    }
                })?;
            Ok(TailscaleCommandOutput {
                status_code: output.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        })
    }
}

pub fn sanitize_tailscale_stderr(stderr: &str) -> TailscaleStderrDiagnostic {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("not found") || lower.contains("no such file") {
        TailscaleStderrDiagnostic::NotInstalled
    } else if lower.contains("not running")
        || lower.contains("not logged in")
        || lower.contains("failed to connect to local tailscaled")
    {
        TailscaleStderrDiagnostic::NotRunning
    } else if lower.contains("access denied")
        || lower.contains("permission denied")
        || lower.contains("must be run as")
    {
        TailscaleStderrDiagnostic::PermissionDenied
    } else if lower.contains("https")
        && (lower.contains("not enabled") || lower.contains("magicdns"))
    {
        TailscaleStderrDiagnostic::HttpsNotEnabled
    } else if lower.contains("conflict") || lower.contains("already") {
        TailscaleStderrDiagnostic::ServeConflict
    } else {
        TailscaleStderrDiagnostic::UnknownError
    }
}

pub fn parse_tailscale_status(raw_json: &str) -> Result<TailscaleStatus, GatewayError> {
    let val: Value = serde_json::from_str(raw_json).map_err(|e| GatewayError::Tailscale {
        diagnostic: TailscaleStderrDiagnostic::UnknownError,
        reason: format!("parse tailscale status json: {e}"),
    })?;
    let running = val
        .get("BackendState")
        .and_then(Value::as_str)
        .is_some_and(|s| s == "Running");
    let self_obj = val.get("Self");
    let dns_name = self_obj
        .and_then(|s| s.get("DNSName"))
        .and_then(Value::as_str)
        .map(|s| s.trim_end_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let tailnet_ipv4s = self_obj
        .and_then(|s| s.get("TailscaleIPs"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|ip| ip.starts_with("100."))
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let https_capable = self_obj
        .and_then(|s| s.get("CapMap"))
        .and_then(|c| c.get("https"))
        .is_some();
    let magic_dns_enabled = val
        .get("CurrentTailnet")
        .and_then(|t| t.get("MagicDNSEnabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let user_id = self_obj
        .and_then(|s| s.get("UserID"))
        .and_then(Value::as_i64)
        .map(|id| id.to_string());
    let login_name = user_id.and_then(|uid| {
        val.get("User")
            .and_then(|u| u.get(&uid))
            .and_then(|u| u.get("LoginName"))
            .and_then(Value::as_str)
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty())
    });
    Ok(TailscaleStatus {
        running,
        dns_name,
        tailnet_ipv4s,
        https_capable,
        magic_dns_enabled,
        login_name,
    })
}

/// Inspects `tailscale serve status --json` to classify port-443 ownership and reject Funnel.
pub fn parse_mobile_serve_route(
    raw_json: &str,
    dns_host: &str,
    target_port: u16,
) -> Result<ServeRouteOwnership, GatewayError> {
    let val: Value = serde_json::from_str(raw_json).map_err(|e| GatewayError::Tailscale {
        diagnostic: TailscaleStderrDiagnostic::UnknownError,
        reason: format!("parse tailscale serve status json: {e}"),
    })?;
    let host_port = format!(
        "{}:443",
        dns_host.trim_end_matches('.').to_ascii_lowercase()
    );
    if val.is_null() {
        return Ok(ServeRouteOwnership::None);
    }
    let invalid = || GatewayError::Tailscale {
        diagnostic: TailscaleStderrDiagnostic::UnknownError,
        reason: "invalid serve configuration".into(),
    };
    if !val.is_object() {
        return Err(invalid());
    }
    fn map<'a>(
        entry: &'a Value,
        key: &str,
    ) -> Result<&'a serde_json::Map<String, Value>, GatewayError> {
        static EMPTY: std::sync::LazyLock<serde_json::Map<String, Value>> =
            std::sync::LazyLock::new(serde_json::Map::new);
        match entry.get(key) {
            None | Some(Value::Null) => Ok(&EMPTY),
            Some(value) => value.as_object().ok_or_else(|| GatewayError::Tailscale {
                diagnostic: TailscaleStderrDiagnostic::UnknownError,
                reason: "invalid serve configuration".into(),
            }),
        }
    }
    for (addr, allowed) in map(&val, "AllowFunnel")? {
        if addr.ends_with(":443") && allowed.as_bool().ok_or_else(invalid)? {
            return Ok(ServeRouteOwnership::Public);
        }
    }
    for key in ["Services", "Foreground"] {
        for entry in map(&val, key)?.values() {
            if !entry.is_object() {
                return Err(invalid());
            }
            if map(entry, "TCP")?.contains_key("443")
                || map(entry, "Web")?.keys().any(|addr| addr.ends_with(":443"))
            {
                return Ok(ServeRouteOwnership::Other);
            }
        }
    }
    let tcp = map(&val, "TCP")?;
    let web = map(&val, "Web")?;
    let mut sites = web.iter().filter(|(addr, _)| addr.ends_with(":443"));
    let Some((site_key, site_val)) = sites.next() else {
        return Ok(if tcp.contains_key("443") {
            ServeRouteOwnership::Other
        } else {
            ServeRouteOwnership::None
        });
    };
    if sites.next().is_some()
        || tcp
            .get("443")
            .is_some_and(|v| !v.is_object() || v.get("TCPForward").is_some())
    {
        return Ok(ServeRouteOwnership::Other);
    }
    let expected_proxy = format!("http://127.0.0.1:{target_port}");
    if !site_key.eq_ignore_ascii_case(&host_port) {
        return Ok(ServeRouteOwnership::Other);
    }
    let Some(handlers) = site_val.get("Handlers").and_then(Value::as_object) else {
        return Ok(ServeRouteOwnership::Other);
    };
    if handlers.len() == 1
        && handlers
            .get("/")
            .and_then(|h| h.get("Proxy"))
            .and_then(Value::as_str)
            == Some(expected_proxy.as_str())
    {
        Ok(ServeRouteOwnership::Ours)
    } else {
        Ok(ServeRouteOwnership::Other)
    }
}

pub struct TailscaleController {
    runner: Arc<dyn TailscaleCommandRunner>,
}

/// Only a successful install on a previously unused port yields this handle.
pub struct CreatedServeRoute {
    dns: String,
    target_port: u16,
}

impl TailscaleController {
    pub fn new(runner: Arc<dyn TailscaleCommandRunner>) -> Self {
        Self { runner }
    }

    pub fn system() -> Self {
        Self::new(Arc::new(TokioTailscaleRunner::default_binary()))
    }

    pub async fn status(&self) -> Result<TailscaleStatus, GatewayError> {
        let out = self
            .runner
            .run(
                &["status", "--json"],
                Duration::from_millis(TAILSCALE_STATUS_TIMEOUT_MS),
            )
            .await?;
        if out.status_code != 0 {
            return Err(GatewayError::Tailscale {
                diagnostic: sanitize_tailscale_stderr(&out.stderr),
                reason: String::from("tailscale status command failed"),
            });
        }
        parse_tailscale_status(&out.stdout)
    }

    pub async fn serve_ownership(
        &self,
        dns_host: &str,
        target_port: u16,
    ) -> Result<ServeRouteOwnership, GatewayError> {
        let out = self
            .runner
            .run(
                &["serve", "status", "--json"],
                Duration::from_millis(TAILSCALE_STATUS_TIMEOUT_MS),
            )
            .await?;
        if out.status_code != 0 {
            return Err(GatewayError::Tailscale {
                diagnostic: sanitize_tailscale_stderr(&out.stderr),
                reason: String::from("tailscale serve status failed"),
            });
        }
        parse_mobile_serve_route(&out.stdout, dns_host, target_port)
    }

    pub async fn enable_port_443_serve(
        &self,
        target_port: u16,
    ) -> Result<TailscaleStatus, GatewayError> {
        self.enable_tracked_serve(target_port)
            .await
            .map(|(status, _)| status)
    }

    pub async fn enable_tracked_serve(
        &self,
        target_port: u16,
    ) -> Result<(TailscaleStatus, Option<CreatedServeRoute>), GatewayError> {
        let st = self.status().await?;
        let Some(dns) = st.dns_name.as_deref() else {
            return Err(GatewayError::Tailscale {
                diagnostic: TailscaleStderrDiagnostic::HttpsNotEnabled,
                reason: String::from("tailscale DNS name unavailable"),
            });
        };
        match self.serve_ownership(dns, target_port).await? {
            ServeRouteOwnership::Public => {
                return Err(GatewayError::Tailscale {
                    diagnostic: TailscaleStderrDiagnostic::ServeConflict,
                    reason: String::from(
                        "refusing to enable mobile access while Funnel is public on port 443",
                    ),
                });
            }
            ServeRouteOwnership::Other => {
                return Err(GatewayError::Tailscale {
                    diagnostic: TailscaleStderrDiagnostic::ServeConflict,
                    reason: String::from(
                        "port 443 is already owned by another Tailscale serve handler",
                    ),
                });
            }
            ServeRouteOwnership::Ours => return Ok((st, None)),
            ServeRouteOwnership::None => {}
        }
        self.install_mobile_route(target_port).await?;
        let created = CreatedServeRoute {
            dns: dns.to_owned(),
            target_port,
        };
        Ok((st, Some(created)))
    }

    pub async fn close_created_serve(&self, route: CreatedServeRoute) -> Result<(), GatewayError> {
        let current = self.status().await?;
        if !current.running || current.dns_name.as_deref() != Some(route.dns.as_str()) {
            return Ok(());
        }
        if self.serve_ownership(&route.dns, route.target_port).await? == ServeRouteOwnership::Ours {
            self.disable_port_443_serve().await?;
        }
        Ok(())
    }

    pub(crate) async fn install_mobile_route(&self, target_port: u16) -> Result<(), GatewayError> {
        let target = format!("http://127.0.0.1:{target_port}");
        let out = self
            .runner
            .run(
                &["serve", "--bg", "--https=443", &target],
                Duration::from_millis(TAILSCALE_SERVE_TIMEOUT_MS),
            )
            .await?;
        if out.status_code != 0 {
            return Err(GatewayError::Tailscale {
                diagnostic: sanitize_tailscale_stderr(&out.stderr),
                reason: String::from("tailscale serve enable failed"),
            });
        }
        Ok(())
    }

    pub async fn disable_port_443_serve(&self) -> Result<(), GatewayError> {
        let out = self
            .runner
            .run(
                &["serve", "--https=443", "--set-path=/", "off"],
                Duration::from_millis(TAILSCALE_SERVE_TIMEOUT_MS),
            )
            .await?;
        if out.status_code != 0 {
            return Err(GatewayError::Tailscale {
                diagnostic: sanitize_tailscale_stderr(&out.stderr),
                reason: String::from("tailscale serve disable failed"),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "tailscale_tests.rs"]
mod tests;
