//! @layer L3
//! @purpose Check payload-dependent authority before any live RPC side effects.
//! @invariants Combined patches require the union of the affected scopes.

use crate::{GatewayError, auth::AuthenticatedSession, project_mutation::contains_secret};
use coop_contracts::generated::ws_methods::client_guarded_rpc_scope;
use serde_json::Value;

pub(crate) fn static_required_scope(method: &str) -> Option<&'static str> {
    if let Some(scope) = client_guarded_rpc_scope(method) {
        return Some(scope);
    }
    match method {
        "server.updateSettings" => None,
        "terminal.open" | "terminal.attach" | "terminal.write" | "terminal.resize"
        | "terminal.close" => Some("terminal:operate"),
        "terminal.observe" | "subscribeTerminalMetadata" => Some("terminal:read"),
        "server.upsertKeybinding"
        | "server.removeKeybinding"
        | "device.configure"
        | "device.simlockIdentity"
        | "device.testHost" => Some("settings:write"),
        "peerLinks.list" => Some("access:read"),
        "server.listCaches" => Some("diagnostics:read"),
        "projects.writeFile" => Some("filesystem:write"),
        "filesystem.browse"
        | "filesystem.getMetadata"
        | "projects.listEntries"
        | "projects.listIgnoredFiles"
        | "projects.readFile"
        | "projects.searchContents"
        | "projects.searchEntries" => Some("filesystem:read"),
        "preview.open"
        | "preview.resize"
        | "preview.adjust"
        | "preview.reportStatus"
        | "preview.reportProfiles"
        | "preview.clearProfile" => Some("preview:operate"),
        "provider.auth.cancel"
        | "provider.auth.complete"
        | "provider.auth.logout"
        | "provider.auth.respond"
        | "provider.auth.start"
        | "provider.auth.subscribe"
        | "provider.chatgpt.handoff.subscribe"
        | "provider.chatgpt.import-profile"
        | "provider.chatgpt.reconnect-profile"
        | "provider.consumeResetCredit"
        | "provider.install.cancel"
        | "provider.install.remove"
        | "provider.install.start"
        | "server.acceptAcpRegistryUrlAuth"
        | "server.disableAcpRegistryProvider"
        | "server.logoutAcpRegistry"
        | "server.prepareAcpRegistryAgent"
        | "server.setAcpRegistryProvider"
        | "server.uninstallAcpRegistryManagedBinary"
        | "server.updateProvider" => Some("providers:manage"),
        "agentSessions.import"
        | "assets.persistChatAttachments"
        | "attachments.createUploadUrl"
        | "attachments.delete"
        | "device.action"
        | "device.close"
        | "device.open"
        | "mcpApps.callTool"
        | "mcpApps.updateModelContext"
        | "orchestration.dispatchCommand"
        | "orchestration.launchThread"
        | "projects.createNew"
        | "projects.ensureScratch"
        | "projects.mutate"
        | "provider.uploadFeedback"
        | "secrets.answerRequest"
        | "server.deleteAcpRegistrySession"
        | "server.importAcpRegistrySession"
        | "shell.openInEditor"
        | "worktreeSetup.cancel" => Some("orchestration:operate"),
        _ => Some("orchestration:read"),
    }
}

pub(crate) fn is_mobile_denied_method(method: &str) -> bool {
    matches!(
        method,
        "server.prepareTriage"
            | "server.deleteThreadWithScratchFolder"
            | "projects.createFromThread"
            | "agentSessions.scan"
            | "agentSessions.import"
            | "terminal.open"
            | "terminal.attach"
            | "terminal.observe"
            | "terminal.write"
            | "terminal.resize"
            | "terminal.close"
            | "subscribeTerminalMetadata"
    )
}

fn is_provider_sign_out_prompt(value: &Value) -> bool {
    let text = value
        .pointer("/initialMessage/text")
        .or_else(|| value.pointer("/message/text"))
        .or_else(|| value.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    text.eq_ignore_ascii_case("/logout") || text.eq_ignore_ascii_case("/signout")
}

pub(crate) fn authorize(method:&str, value:&Value, session:&AuthenticatedSession) -> Result<(),GatewayError> {
    let require = |scope:&str| {
        if session.has_scope(scope) { Ok(()) } else {
            Err(GatewayError::Forbidden { reason:format!("{method} requires {scope}") })
        }
    };
    if session.is_mcp_client && !(
        matches!(method, "orchestration.subscribeShell" | "orchestration.searchThreads" | "orchestration.getThreadProjection")
        || (method == "orchestration.dispatchCommand" && value["type"] == "thread.metadata.update"
            && value["title"].is_string() && session.method == "mcp-oauth"
            && value.as_object().is_some_and(|body| body.keys().all(|k|
                matches!(k.as_str(), "type" | "threadId" | "title" | "commandId"))))
    ) {
        return Err(GatewayError::Forbidden {reason:"MCP token on client transport".into()});
    }
    if session.is_mobile_access && is_mobile_denied_method(method) {
        return Err(GatewayError::Forbidden {
            reason: format!("{method} is unavailable to mobile sessions"),
        });
    }
    match method {
        "projectMemories.get" => require("orchestration:read")?,
        "projectMemories.save" | "projectMemories.promoteToGlobal" => require("settings:write")?,
        "projectMemories.extractFromThread" => require("orchestration:operate")?,
        "server.runStorageCleanup" | "server.clearCache"
        | "server.upsertKeybinding" | "server.removeKeybinding" => require("settings:write")?,
        "server.reclaimDatabaseSpace" => require("environment:maintain")?,
        "server.listCaches" => require("diagnostics:read")?,
        "server.getHostResources" | "server.getDatabaseStorage"
        | "server.getStorageCleanupReport" | "agentSessions.scan"
        | "server.probe" | "subscribeServerConfig" | "subscribeServerLifecycle" => {
            require("orchestration:read")?;
        }
        "peerLinks.list" => require("access:read")?,
        "terminal.open" | "terminal.attach" | "terminal.write"
        | "terminal.resize" | "terminal.close" => require("terminal:operate")?,
        "terminal.observe" | "subscribeTerminalMetadata" => require("terminal:read")?,
        "server.deleteThreadWithScratchFolder" => {
            require("orchestration:operate")?;
            require("filesystem:write")?;
        }
        "projects.createFromThread" => require("orchestration:operate")?,
        "vcs.refreshStatus" => {
            require("orchestration:read")?;
            if value["fetch"] == true && value["localOnly"] != true {
                require("source-control:write")?;
            }
        }
        "device.list" => {
            require("orchestration:read")?;
            if value.get("retryHostId").is_some_and(|v| !v.is_null())
                || value.get("updateTool").is_some_and(|v| !v.is_null())
            {
                require("orchestration:operate")?;
            }
        }
        "server.listTextGeneratorModels" | "device.simlockIdentity" => {
            require("settings:write")?;
            if contains_secret(value) {
                require("providers:manage")?;
            }
        }
        "assets.createUrl" => {
            require("orchestration:read")?;
            let tag = value["resource"]["_tag"].as_str().unwrap_or("");
            let needs_fs = matches!(
                tag,
                "workspace-file" | "media-file" | "draft-workspace-file"
            ) || (tag == "native-app-icon"
                && (value["resource"]["source"] == "app-path"
                    || value["resource"].get("appPath").is_some()));
            if needs_fs && !session.is_mobile_access {
                require("filesystem:read")?;
            }
        }
        "server.updateSettings" => {
            let patch = value.get("patch").unwrap_or(value);
            let fields = patch.as_object().ok_or_else(|| GatewayError::BadRequest {
                reason:"expected settings patch".into()
            })?;
            if value.get("providerInstanceMutation").is_some() || contains_secret(patch) {
                require("providers:manage")?;
            }
            if fields.is_empty() { require("settings:write")?; }
            for key in fields.keys() {
                match key.as_str() {
                    "requireConnectDeviceApproval" | "enablePreviewTunnel" => require("access:write")?,
                    "providers" | "providerInstances" | "providerInstanceMutation" | "usageLimitSources"
                    | "usageMonitoring" | "apiDelegation" | "textGenerators" | "secretProviders" => require("providers:manage")?,
                    _ => require("settings:write")?,
                }
            }
            if patch["secretProviders"].as_object().is_some_and(|m| m.values().any(Value::is_null)) {
                require("settings:write")?;
            }
        }
        "projects.writeFile" | "projects.readFile" | "filesystem.browse" | "filesystem.getMetadata"
        | "projects.searchEntries" | "projects.searchContents" | "projects.listEntries"
        | "projects.listIgnoredFiles" | "projects.createNew" | "projects.ensureScratch" => {
            if session.is_mobile_access {
                return Err(GatewayError::Forbidden { reason:"use shared mobile file roots".into() });
            }
            require(match method {
                "projects.writeFile" => "filesystem:write",
                "projects.createNew" | "projects.ensureScratch" => "orchestration:operate",
                _ => "filesystem:read",
            })?;
        }
        "orchestration.dispatchCommand" | "orchestration.launchThread" => {
            require("orchestration:operate")?;
            if is_provider_sign_out_prompt(value) {
                require("providers:manage")?;
            }
        }
        "orchestration.forceStopThread" | "orchestration.stopWorkflow" => {
            require("orchestration:operate")?;
        }
        _ if method.starts_with("orchestration.") => require("orchestration:read")?,
        _ => {
            if let Some(scope) = static_required_scope(method) {
                require(scope)?;
            }
        }
    }
    Ok(())
}
