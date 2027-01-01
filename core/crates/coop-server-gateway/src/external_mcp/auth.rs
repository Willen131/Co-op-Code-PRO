//! Authenticate external MCP clients and serve the pairing-code consent page.
//! OAuth consent limits each grant. The configured default bounds static bearers.

use std::sync::Arc;

use axum::response::{Html, IntoResponse, Response};
use coop_mcp::{
    MCP_OAUTH_SCOPES, McpCapability, McpClientAuthenticator, McpClientScope, McpInvocationScope,
    oauth::McpAccess, registry::sha256_hex,
};
use coop_primitives::RuntimeMode;

use super::ExternalMcpContext;
use crate::auth::{constant_time_eq, random_b64url, unix_now_secs};

pub(super) struct Authenticator(pub(super) Arc<ExternalMcpContext>);

fn configured_mode(mode: &str) -> RuntimeMode {
    match mode {
        "auto-accept-edits" => RuntimeMode::AutoAcceptEdits,
        "auto" => RuntimeMode::Auto,
        "full-access" => RuntimeMode::FullAccess,
        _ => RuntimeMode::ApprovalRequired,
    }
}

impl McpClientAuthenticator for Authenticator {
    fn authenticate(
        &self,
        raw_bearer_token: &str,
        expected_resource: &str,
    ) -> Option<McpInvocationScope> {
        let ctx = &self.0;
        let claims = ctx
            .state
            .mcp_oauth
            .verify_bearer_token(raw_bearer_token, expected_resource);
        let (subject, scopes, mode, issued_at) = if let Some(mut claims) = claims {
            let grants = claims
                .rtc
                .map_or(McpAccess::ReadOnly.scopes(), McpAccess::scopes);
            if !super::grants::authorized(ctx, raw_bearer_token, false)
                || claims.v != 1
                || claims.method != "external-mcp"
                || claims.plk.is_some()
                || claims.sub.trim().is_empty()
                || !claims.scopes.iter().any(|s| s == "orchestration:read")
                || claims.scopes.iter().any(|s| !grants.contains(&s.as_str()))
            {
                return None;
            }
            let ceiling = match claims.rtc {
                None | Some(McpAccess::ReadOnly | McpAccess::ApprovalRequired) => {
                    RuntimeMode::ApprovalRequired
                }
                Some(McpAccess::AutoAcceptEdits) => RuntimeMode::AutoAcceptEdits,
                Some(McpAccess::Auto) => RuntimeMode::Auto,
                Some(McpAccess::FullAccess) => RuntimeMode::FullAccess,
            };
            // Full-access tokens can also carry settings and SCM grants on the main server.
            claims
                .scopes
                .retain(|s| MCP_OAUTH_SCOPES.contains(&s.as_str()));
            (claims.sub, claims.scopes, ceiling, claims.iat)
        } else {
            let token = ctx.config.static_bearer_token.as_deref()?;
            if token.len() < 32
                || !super::grants::authorized(ctx, token, true)
                || !constant_time_eq(token.as_bytes(), raw_bearer_token.as_bytes())
            {
                return None;
            }
            let scopes = MCP_OAUTH_SCOPES.iter().map(|s| (*s).to_owned()).collect();
            (
                "external-static".to_owned(),
                scopes,
                configured_mode(&ctx.config.default_runtime_mode),
                u64::try_from(unix_now_secs()).ok()?,
            )
        };
        Some(McpInvocationScope {
            environment_id: ctx.env_id.clone(),
            request_namespace: format!("external:{}", sha256_hex(raw_bearer_token)),
            thread: None,
            client: Some(McpClientScope {
                subject,
                scopes,
                linked: false,
                link_expires_at: None,
                narrowed_runtime_mode: Some(mode.to_string()),
                narrowed_interaction_mode: Some("default".into()),
                sender_thread: None,
            }),
            capabilities: [McpCapability::Orchestration].into(),
            linked_environments: false,
            forge_available: false,
            issued_at_ms: issued_at.saturating_mul(1000),
        })
    }
}

pub(super) async fn connect_agent() -> Response {
    let nonce = random_b64url(24);
    let policy = format!(
        "default-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; \
         connect-src 'self'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'"
    );
    (
        [
            ("content-security-policy", policy.as_str()),
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
            ("x-content-type-options", "nosniff"),
        ],
        Html(CONSENT.replace("__NONCE__", &nonce)),
    )
        .into_response()
}

const CONSENT: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Connect an agent · Co-op Code</title>
<style nonce="__NONCE__">
  * { box-sizing: border-box }
  body { margin: 0; padding: 6vh 1rem; font: 1rem/1.5 system-ui, sans-serif;
         color: #172a31; background: #f2f6f6 }
  main { margin: auto; max-width: 30rem; padding: clamp(1rem, 5vw, 2rem);
         background: white; border: 1px solid #d5dfe1; border-radius: 1rem }
  h1 { font-size: 1.5rem; margin: .25rem 0 1rem }
  strong { color: #03655f }
  dl { background: #f2f6f6; padding: 1rem; border-radius: .5rem }
  dt, label { font-size: .875rem; font-weight: 600 }
  dd { margin: 0; overflow-wrap: anywhere; unicode-bidi: isolate }
  dd + dt { margin-top: .75rem }
  label { display: block; margin-top: 1rem }
  select, input, button { font: inherit; padding: .6rem .75rem; border: 1px solid #87999e;
                          border-radius: .5rem; color: inherit; background: white }
  select, input { width: 100%; margin-top: .3rem }
  #scope { margin: .5rem 0; font-size: .875rem; color: #415960 }
  fieldset { margin: 0; padding: 0; border: 0; min-width: 0 }
  footer { margin-top: 1.5rem; display: flex; gap: .75rem }
  button { cursor: pointer; flex: 1 }
  button[type=submit] { color: white; background: #03655f; border-color: #03655f }
  button:disabled { opacity: .6; cursor: wait }
  [role=alert] { color: #ad2626 }
  p:empty { margin: 0 }
</style>
</head>
<body>
<main>
  <strong>Co-op Code</strong>
  <h1>Connect an agent</h1>
  <p id="status" role="status">Checking the sign-in request…</p>
  <noscript>Enable JavaScript to review this request.</noscript>
  <form hidden autocomplete="off">
    <dl>
      <dt>Client name</dt><dd id="client" dir="auto"></dd>
      <dt>Return address</dt><dd id="redirect" dir="ltr"></dd>
    </dl>
    <p>Continue only if you started this request and trust the return address.</p>
    <fieldset>
      <label for="access">Access to this environment</label>
      <select id="access" aria-describedby="scope">
        <option value="read-only" data-info="Read projects and threads without making changes.">Read only</option>
        <option value="approval-required" selected data-info="Ask before running commands or changing files.">Supervised</option>
        <option value="auto-accept-edits" data-info="Allow edits and ask before other actions.">Auto-accept edits</option>
        <option value="auto" data-info="Direct Worker can edit files and run arbitrary commands without asking. Commands run with your OS permissions and can access files outside the workspace. Supported providers may approve routine actions.">Auto</option>
        <option value="full-access" data-info="Allow edits and arbitrary commands without asking. Direct Worker commands run with your OS permissions and can access files outside the workspace.">Full access</option>
      </select>
      <p id="scope" aria-live="polite"></p>
      <label for="code">Pairing code for this access level</label>
      <input id="code" type="password" required maxlength="512" autocomplete="one-time-code">
      <footer>
        <button type="button" id="deny">Deny</button>
        <button type="submit">Connect</button>
      </footer>
    </fieldset>
  </form>
  <p id="error" role="alert"></p>
</main>
<script nonce="__NONCE__">
  "use strict";
  const byId = id => document.getElementById(id);
  const form = document.querySelector("form");
  const fields = form.querySelector("fieldset");
  const access = byId("access");
  const code = byId("code");
  const query = new URLSearchParams(location.search);
  const authorization = {};
  const invalid = "Invalid sign-in link. Start again from your client.";

  async function post(path, payload) {
    const response = await fetch(path, {
      method: "POST", mode: "same-origin", credentials: "omit", redirect: "error",
      referrerPolicy: "origin",
      headers: {"Content-Type": "application/json"}, body: JSON.stringify(payload)
    });
    const result = await response.json();
    if (!response.ok) throw new Error(result.message || invalid);
    return result;
  }

  function follow(redirectTo) {
    const target = new URL(redirectTo);
    const requested = new URL(authorization.redirect_uri);
    const local = ["localhost", "127.0.0.1", "[::1]"].includes(target.hostname);
    if ((target.protocol !== "https:" && !(target.protocol === "http:" && local)) ||
        target.username || target.password || target.hash ||
        target.origin !== requested.origin || target.pathname !== requested.pathname) {
      throw new Error(invalid);
    }
    location.replace(target.href);
  }

  async function load() {
    for (const key of ["client_id", "redirect_uri", "response_type", "code_challenge",
                       "code_challenge_method", "resource", "state"]) {
      const values = query.getAll(key);
      if (values.length > 1) throw new Error(invalid);
      if (values.length) authorization[key] = values[0];
    }
    const details = await post("/oauth/mcp/approval", authorization);
    if (details.redirectTo) return follow(details.redirectTo);
    const callback = new URL(authorization.redirect_uri);
    if (!details.clientName || details.redirectHost !== callback.host) throw new Error(invalid);
    byId("client").textContent = details.clientName;
    byId("redirect").textContent = callback.href;
    byId("status").textContent = "";
    form.hidden = false;
  }

  async function decide(decision) {
    if (fields.disabled || form.hidden) return;
    fields.disabled = true;
    code.value = "";
    byId("error").textContent = "";
    try {
      const result = await post("/oauth/mcp/decision", {authorization, decision});
      follow(result.redirectTo);
    } catch (error) {
      fields.disabled = false;
      byId("error").textContent = error.message;
      code.focus();
    }
  }

  function describeAccess() {
    byId("scope").textContent = access.selectedOptions[0].dataset.info;
  }
  describeAccess();
  access.addEventListener("change", describeAccess);
  form.addEventListener("submit", event => {
    event.preventDefault();
    decide({_tag: "pairing-code", access: access.value, code: code.value.trim()});
  });
  byId("deny").addEventListener("click", () => decide({_tag: "deny"}));
  load().catch(error => {
    byId("status").textContent = "";
    byId("error").textContent = error.message;
  });
</script>
</body>
</html>"#;
