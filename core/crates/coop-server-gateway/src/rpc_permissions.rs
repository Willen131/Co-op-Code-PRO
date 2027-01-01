//! Check payload-dependent authority before any live RPC side effects.
//! Combined patches require the union of the affected scopes.

use crate::{GatewayError, auth::AuthenticatedSession, project_mutation::contains_secret};
use coop_contracts::generated::ws_methods::{client_guarded_rpc_scope, paired_phone_rpc_scope};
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
        "review.getBranchCommits" | "review.getDiffPreview" | "review.getDiffFileContents" => {
            Some("filesystem:read")
        }
        "preview.open"
        | "preview.pickElement"
        | "preview.cancelPickElement"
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
        // Keep the read surface explicit. New methods need a reviewed grant.
        "agentSessions.scan"
        | "assets.createUrl"
        | "device.detail"
        | "device.list"
        | "git.resolvePullRequest"
        | "issueTrackers.list"
        | "issues.candidates"
        | "issues.comments"
        | "issues.detail"
        | "issues.linkedThreads"
        | "issues.list"
        | "mcpApps.readResource"
        | "mcpApps.toolInfo"
        | "orchestration.getArchivedShellSnapshot"
        | "orchestration.getFullThreadDiff"
        | "orchestration.getNativeChildWork"
        | "orchestration.getOlderSettledThreads"
        | "orchestration.getThreadFamily"
        | "orchestration.getThreadLinkMetadata"
        | "orchestration.getThreadProjection"
        | "orchestration.getThreadTitles"
        | "orchestration.getTurnDiff"
        | "orchestration.getTurnItem"
        | "orchestration.getWorktreeThreadIds"
        | "orchestration.searchThread"
        | "orchestration.searchThreadStream"
        | "orchestration.searchThreads"
        | "orchestration.subscribeCommandOutput"
        | "orchestration.subscribePromptSuggestion"
        | "orchestration.subscribeShell"
        | "orchestration.subscribeThread"
        | "preview.list"
        | "projectMemories.get"
        | "provider.install.subscribe"
        | "pullRequests.activity"
        | "pullRequests.changeBreakdown"
        | "pullRequests.checks"
        | "pullRequests.detail"
        | "pullRequests.diffFileContents"
        | "pullRequests.filesViewed"
        | "pullRequests.filterOptions"
        | "pullRequests.invalidate"
        | "pullRequests.labelCandidates"
        | "pullRequests.linkedThreads"
        | "pullRequests.list"
        | "pullRequests.preview"
        | "pullRequests.reportState"
        | "pullRequests.reviewGuide"
        | "pullRequests.reviewerCandidates"
        | "pullRequests.routing"
        | "pullRequests.routingIdentity"
        | "pullRequests.stack"
        | "pullRequests.subscribeLinkedThreadRefreshes"
        | "pullRequests.subscribeRefreshes"
        | "pullRequests.summary"
        | "pullRequests.threadComments"
        | "scheduledTasks.subscribe"
        | "server.discoverSourceControl"
        | "server.getDatabaseStorage"
        | "server.getHostResources"
        | "server.getStorageCleanupReport"
        | "server.listAcpRegistryProviders"
        | "server.listAcpRegistrySessions"
        | "server.probe"
        | "server.reportClientActivity"
        | "server.searchAcpRegistry"
        | "sourceControl.appAccess"
        | "sourceControl.lookupRepository"
        | "subscribeDeviceState"
        | "subscribeDiscoveredLocalServers"
        | "subscribePreviewEvents"
        | "subscribeProjectClones"
        | "subscribeServerConfig"
        | "subscribeServerLifecycle"
        | "subscribeVcsBranch"
        | "subscribeVcsStatus"
        | "subscribeWorktreeSetup"
        | "vcs.listRefs"
        | "vcs.refreshBranch"
        | "vcs.refreshStatus" => Some("orchestration:read"),
        _ => None,
    }
}

pub(crate) fn is_mobile_denied_method(method: &str) -> bool {
    method.starts_with("projects.")
        || method.starts_with("filesystem.")
        || (method.starts_with("provider.skills.") && paired_phone_rpc_scope(method).is_none())
        || matches!(
            method,
            "shell.openInEditor"
                | "server.importAcpRegistrySession"
                | "server.deleteAcpRegistrySession"
                | "projectMemories.get"
                | "projectMemories.save"
                | "projectMemories.extractFromThread"
                | "projectMemories.promoteToGlobal"
                | "server.prepareTriage"
                | "server.deleteThreadWithScratchFolder"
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
    [
        value.pointer("/initialMessage/text"),
        value.pointer("/message/text"),
        value.get("text"),
        (value["type"] == "delegated_task.request").then(|| &value["task"]),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .map(str::trim)
    .any(|text| text.eq_ignore_ascii_case("/logout") || text.eq_ignore_ascii_case("/signout"))
}

pub(crate) fn require_scope(
    session: &AuthenticatedSession,
    method: &str,
    scope: &'static str,
) -> Result<(), GatewayError> {
    if session.has_scope(scope) {
        return Ok(());
    }
    Err(GatewayError::MissingScope {
        method: method.to_owned(),
        scope,
    })
}

// An explicit policy denial (for example a phone with admin scopes) is distinct
// from a missing grant. Keep its diagnostic and identify the protected operation.
pub(crate) fn rpc_error(method: &str, err: GatewayError) -> GatewayError {
    if matches!(err, GatewayError::Forbidden { .. }) {
        let scope = match method {
            "assets.createUrl" => "filesystem:read",
            _ => static_required_scope(method).unwrap_or("settings:write"),
        };
        return GatewayError::RpcFailure {
            error: serde_json::json!({
                "_tag": "EnvironmentAuthorizationError",
                "requiredScope": scope,
                "message": err.to_string(),
            }),
        };
    }
    if !matches!(
        err,
        GatewayError::BadRequest { .. }
            | GatewayError::NotFound { .. }
            | GatewayError::PayloadTooLarge { .. }
    ) {
        return err;
    }
    let tag = match method {
        "projects.listEntries" | "projects.listIgnoredFiles" => "ProjectListEntriesError",
        "projects.searchEntries" => "ProjectSearchEntriesError",
        "projects.searchContents" => "ProjectSearchContentsError",
        "projects.readFile" => "ProjectReadFileError",
        "projects.writeFile" => "ProjectWriteFileError",
        "filesystem.browse" => "FilesystemBrowseError",
        _ => return err,
    };
    GatewayError::RpcFailure {
        error: serde_json::json!({ "_tag": tag, "message": err.to_string() }),
    }
}

pub(crate) fn authorize(
    method: &str,
    value: &Value,
    session: &AuthenticatedSession,
) -> Result<(), GatewayError> {
    let require = |scope| require_scope(session, method, scope);
    if session.is_mcp_client
        && !(matches!(
            method,
            "orchestration.subscribeShell"
                | "orchestration.searchThreads"
                | "orchestration.getThreadProjection"
        ) || (method == "orchestration.dispatchCommand"
            && value["type"] == "thread.metadata.update"
            && value["title"].is_string()
            && session.method == "mcp-oauth"
            && value.as_object().is_some_and(|body| {
                body.keys()
                    .all(|k| matches!(k.as_str(), "type" | "threadId" | "title" | "commandId"))
            })))
    {
        return Err(GatewayError::Forbidden {
            reason: "MCP token on client transport".into(),
        });
    }
    if session.is_mobile_access && is_mobile_denied_method(method) {
        return Err(GatewayError::Forbidden {
            reason: format!("{method} is unavailable to mobile sessions"),
        });
    }
    let phone_scope = session
        .is_mobile_access
        .then(|| paired_phone_rpc_scope(method))
        .flatten();
    if let Some(scope) = phone_scope {
        require(scope)?;
    }
    // Settings use the union of grants for the actual patch. All other
    // operations must have a declared baseline, even for admin sessions.
    if method != "server.updateSettings" {
        let scope = static_required_scope(method).ok_or_else(|| GatewayError::UnknownMethod {
            method: method.into(),
        })?;
        if phone_scope.is_none() || phone_scope == Some("settings:write") {
            require(scope)?;
        }
    }
    match method {
        "provider.skills.list" if session.is_mobile_access && value.get("cwd").is_some() => {
            return Err(GatewayError::Forbidden {
                reason: "Mobile skill lists cannot select a workspace".into(),
            });
        }
        "git.runStackedAction" | "git.preparePullRequestThread" => {
            if value["threadId"]
                .as_str()
                .is_some_and(|id| !id.trim().is_empty())
            {
                if method == "git.preparePullRequestThread" && value["mode"] == "worktree" {
                    require("orchestration:operate")?;
                }
                if method == "git.runStackedAction"
                    && matches!(
                        value["action"].as_str(),
                        Some("create_pr" | "commit_push_pr")
                    )
                {
                    require("orchestration:read")?;
                }
            }
        }
        "server.deleteThreadWithScratchFolder" => require("orchestration:operate")?,
        "vcs.refreshStatus" => {
            if value["fetch"] == true && value["localOnly"] != true {
                require("source-control:write")?;
            }
        }
        "device.list" => {
            if value.get("retryHostId").is_some_and(|v| !v.is_null())
                || value.get("updateTool").is_some_and(|v| !v.is_null())
            {
                require("orchestration:operate")?;
            }
        }
        "server.listTextGeneratorModels" | "device.simlockIdentity" => {
            if contains_secret(value) {
                require("providers:manage")?;
            }
        }
        "assets.createUrl" => {
            let tag = value["resource"]["_tag"].as_str();
            let shared = matches!(
                tag,
                Some(
                    "workspace-file"
                        | "media-file"
                        | "draft-workspace-file"
                        | "project-favicon"
                        | "tool-output-image"
                )
            );
            if session.is_mobile_access {
                // The phone grant covers only the sandboxed variants. Even an
                // administrator cannot request an arbitrary host icon here.
                if !shared && tag != Some("attachment") {
                    return Err(GatewayError::Forbidden {
                        reason: "Asset is unavailable to mobile sessions".into(),
                    });
                }
            } else if shared
                || (tag == Some("native-app-icon")
                    && (value["resource"]["app"]["_tag"] == "app-path"
                        || value["resource"]["source"] == "app-path"
                        || value["resource"].get("appPath").is_some()))
            {
                require("filesystem:read")?;
            }
        }
        "server.updateSettings" => {
            let patch = value.get("patch").unwrap_or(value);
            let fields = patch.as_object().ok_or_else(|| GatewayError::BadRequest {
                reason: "expected settings patch".into(),
            })?;
            if value.get("providerInstanceMutation").is_some() || contains_secret(patch) {
                require("providers:manage")?;
            }
            if fields.is_empty() {
                require("settings:write")?;
            }
            for key in fields.keys() {
                match key.as_str() {
                    "projectSettingsOverrides" => {
                        require("settings:write")?;
                        let entries =
                            patch[key]
                                .as_object()
                                .ok_or_else(|| GatewayError::BadRequest {
                                    reason: "expected project settings map".into(),
                                })?;
                        for entry in entries.values() {
                            // Omitting providerInstances preserves it. Deleting the
                            // whole project entry also removes its provider overrides.
                            if entry.is_null() || entry.get("providerInstances").is_some() {
                                require("providers:manage")?;
                            } else if !entry.is_object() {
                                return Err(GatewayError::BadRequest {
                                    reason: "expected project settings object or null".into(),
                                });
                            }
                        }
                    }
                    "requireConnectDeviceApproval" | "enablePreviewTunnel" => {
                        require("access:write")?
                    }
                    "providers"
                    | "providerInstances"
                    | "providerInstanceMutation"
                    | "usageLimitSources"
                    | "usageMonitoring"
                    | "apiDelegation"
                    | "textGenerators"
                    | "secretProviders" => require("providers:manage")?,
                    _ => require("settings:write")?,
                }
            }
            if patch["secretProviders"]
                .as_object()
                .is_some_and(|m| m.values().any(Value::is_null))
            {
                require("settings:write")?;
            }
        }
        "orchestration.dispatchCommand" | "orchestration.launchThread"
            if is_provider_sign_out_prompt(value) =>
        {
            require("providers:manage")?;
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests;
