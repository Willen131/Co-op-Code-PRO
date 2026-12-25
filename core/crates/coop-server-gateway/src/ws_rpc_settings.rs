//! @layer L3
//! @purpose Live ServerSettings persistence (`<home>/userdata/settings.json`), ServerConfig builder, and built-in ProviderRegistry snapshots
//! @invariants Atomic temp-file + rename persistence; zero unwrap/expect; exact `packages/contracts/src/{server,settings}.ts` wire shapes
//! @public-surface SettingsStore, default_server_settings, build_providers_snapshot, build_server_config_snapshot, build_environment_descriptor_from_parts

use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde_json::{Map, Value, json};

use crate::GatewayError;
use crate::auth::unix_now_secs;
use crate::auth_schema::format_unix_secs_rfc3339;
use crate::keybindings_store::load_keybindings_snapshot;
use crate::origin_guard::{ServerMode, is_loopback_hostname};
use crate::provider_hydration::build_providers_snapshot_for_home;
use crate::settings_secrets::{persist_settings, redact_settings_for_client};
use crate::ws_rpc::ORCHESTRATION_PROTOCOL_VERSION;

#[path = "ws_rpc_settings_patch.rs"]
mod patch;
#[path = "environment_themes.rs"]
pub(crate) mod themes;

#[cfg(test)]
#[path = "ws_rpc_settings_tests.rs"]
mod tests;

const DEFAULT_SERVER_SETTINGS_JSON: &str = r#"{
  "favorites": null,
  "providerModelPreferences": null,
  "worktreeCleanup": null,
  "storageCleanup": {
    "worktreeKeepWhen": "uncommitted-changes",
    "worktreeAfterDays": null,
    "worktreeSettledAfterDays": null,
    "worktreeOnMerge": false,
    "worktreeOnDelete": false,
    "worktreeUnchanged": false,
    "browserArtifactsAfterDays": null,
    "logsAfterDays": null
  },
  "worktreesDirectory": "",
  "fastWorktreeCheckout": false,
  "previousWorktreesDirectories": [],
  "responseStreamingMode": "paragraph",
  "enableBackgroundPullRequestSync": false,
  "enableProviderUpdateChecks": false,
  "continueThreadsAfterServerUpdate": true,
  "keepAwakeWhileAgentsWork": true,
  "requireConnectDeviceApproval": false,
  "enableAgentBrowserAccess": true,
  "enablePreviewTunnel": false,
  "cloudSpeechCredentials": { "openai": "", "xai": "", "openrouter": "" },
  "speechModelId": "handy-computer/parakeet-unified-en-0.6b-gguf",
  "speechAcceleration": "auto",
  "speechModelUnloadTimeout": "min_15",
  "speechProjectCustomWords": [],
  "speechPostProcessingModelSelection": null,
  "projectAgentBrowserAccessOverrides": {},
  "defaultAutoPull": false,
  "defaultProjectScripts": [],
  "projectScriptOverrides": {},
  "projectAutoPullOverrides": {},
  "defaultModelSelection": null,
  "fallbackModelSelection": null,
  "agentPresets": [],
  "fallbackChain": [],
  "quotaCooldownMinutes": 15,
  "memoryMaxBytes": 4096,
  "globalMemoryEnabled": true,
  "projectMemoryEnabled": {},
  "mcpToolLoadingMode": "smart",
  "defaultRuntimeMode": "full-access",
  "approvalDelegation": "user",
  "projectSettingsOverrides": {},
  "projectSettingsFolded": false,
  "enableAgentDeviceAccess": false,
  "enableDeviceSupport": false,
  "deviceOnboardingCompleted": false,
  "deviceHosts": [],
  "easDeviceHosts": [],
  "simlockDeviceHosts": [],
  "simlockDeviceHostsEnabled": false,
  "sidebarAutoSettleAfterDays": 7,
  "compactIdleThreads": false,
  "snoozeLimitedThreads": false,
  "autoResumeLimitedThreads": false,
  "snoozePresets": [
    { "kind": "after", "minutes": 60 },
    { "kind": "after", "minutes": 180 },
    { "kind": "at", "day": "today", "time": "18:00" },
    { "kind": "at", "day": "tomorrow", "time": "09:00" },
    { "kind": "at", "day": "monday", "time": "09:00" }
  ],
  "hiddenThreadTags": [],
  "hideTaggedThreads": false,
  "guestSharingEnabled": false,
  "linkedEnvironmentsEnabled": false,
  "promptSuggestionsEnabled": false,
  "sidebarAutoSettleKeepPullRequests": false,
  "sidebarAutoSettleOnMerge": true,
  "backgroundActivity": { "schemaVersion": 1, "profile": "balanced", "overrides": {} },
  "automaticGitFetchInterval": 0,
  "providerHealthRefreshInterval": 300000,
  "backgroundActivityProfile": "balanced",
  "defaultTheme": "",
  "defaultThemeSetAt": "",
  "defaultAppearance": "",
  "defaultAppearanceSetAt": "",
  "environmentIcon": null,
  "newWorktreesStartFromOrigin": true,
  "worktreeSubmodules": null,
  "addProjectBaseDirectory": "",
  "ghqCloneLayout": false,
  "textGenerationModelSelection": {
    "instanceId": "codex",
    "model": "gpt-6-luna",
    "options": [{ "id": "reasoningEffort", "value": "low" }]
  },
  "threadTitleInstructions": "",
  "branchNamingMode": "static",
  "branchNamePrefix": "coop",
  "branchNameInstructions": "",
  "removeAgentCreditsOnMerge": false,
  "sourceControlWritingStyle": {},
  "sourceControlWriterModelSelection": null,
  "reviewGuidesEnabled": false,
  "reviewGuideModelSelection": null,
  "reviewGuideInstructions": "",
  "pullRequestMergeMethod": null,
  "providerInstances": {},
  "observability": {},
  "sourceControlHosts": {},
  "offeredSourceControlProviders": {},
  "usageLimitSources": {},
  "textGenerators": {},
  "apiDelegation": {
    "credentialGuardMode": "redact",
    "enabled": false,
    "target": null,
    "rule": ""
  },
  "secretProviders": {},
  "usageMonitoring": {},
  "usageHistoryRetentionDays": 92,
  "usagePriceOverrides": {},
  "usageModelAliases": {}
}"#;

pub fn default_server_settings() -> Value {
    serde_json::from_str(DEFAULT_SERVER_SETTINGS_JSON).unwrap_or_else(|_| Value::Object(Map::new()))
}

pub struct SettingsStore {
    pub(crate) device_sessions: Mutex<std::collections::HashMap<String, Vec<Value>>>,
    pub(crate) hub: std::sync::OnceLock<std::sync::Arc<crate::DeviceHubProxy>>,
    pub(crate) device_revision: tokio::sync::watch::Sender<u64>,
    pub(crate) device_enabled: tokio::sync::watch::Sender<bool>,
    pub(crate) preview: crate::preview::Tabs,
    tunnel: tokio::sync::watch::Sender<bool>,
    path: PathBuf,
    secrets_dir: PathBuf,
    current: Mutex<Value>,
}

impl SettingsStore {
    pub fn open(home_dir: &Path) -> Self {
        let userdata = home_dir.join("userdata");
        let path = userdata.join("settings.json");
        let mut base = default_server_settings();
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Ok(saved @ Value::Object(_)) = serde_json::from_str::<Value>(raw.strip_prefix('\u{feff}').unwrap_or(&raw))
        {
            if saved.get("textGenerationModelSelection").is_some() {
                base["textGenerationModelSelection"] = Value::Null;
            }
            patch::merge(&mut base, &saved);
        }
        Self {
            preview: crate::preview::Tabs::new(home_dir),
            device_sessions: Default::default(),
            hub: Default::default(),
            device_revision: tokio::sync::watch::channel(0).0,
            device_enabled: tokio::sync::watch::channel(base["enableDeviceSupport"]==true).0,
            tunnel: tokio::sync::watch::channel(Self::tunnel_allowed(&base)).0,
            path,
            secrets_dir: userdata.join("secrets"),
            current: Mutex::new(base),
        }
    }

    fn tunnel_allowed(settings: &Value) -> bool {
        settings["enablePreviewTunnel"] == true
            && settings["managedPolicy"]["limits"]["previewTunnel"] != false
    }

    pub(crate) fn preview_tunnel(&self) -> tokio::sync::watch::Receiver<bool> {
        self.tunnel.subscribe()
    }

    pub(crate) fn simlock_credential(&self,id:&str,url:&reqwest::Url)->Result<Option<String>, GatewayError>{
        use base64::{Engine as _,engine::general_purpose::URL_SAFE_NO_PAD};
        let current=self.current.lock();
        let Some(saved)=current["simlockDeviceHosts"].as_array().and_then(|rows|rows.iter().find(|v|v["id"]==id)) else{return Ok(None)};
        let origin=saved["gatewayUrl"].as_str().and_then(|s|reqwest::Url::parse(s).ok()).map(|u|u.origin());
        if origin!=Some(url.origin()){return Ok(None)}
        let slot=format!("simlock-device-host-{}-{}",URL_SAFE_NO_PAD.encode(id),URL_SAFE_NO_PAD.encode("agentToken"));
        let err=||GatewayError::ServiceUnavailable{reason:"Could not read saved device credential".into()};
        if saved["agentToken"].is_object(){return Err(err())}
        let store=coop_server_runtime::ServerSecretStore::new(self.secrets_dir.clone()).map_err(|_|err())?;
        store.get(&slot).map_err(|_|err())?.map(|v|std::str::from_utf8(v.expose_secret()).map(str::to_owned).map_err(|_|err())).transpose()
    }

    fn client_settings(&self, current: &Value) -> Value {
        let mut settings = redact_settings_for_client(current, &self.secrets_dir);
        // Legacy API entries held credentials; the Web contract only accepts opt-in flags.
        if let Some(api) = settings.pointer_mut("/usageMonitoring/api").and_then(Value::as_object_mut) {
            for entry in api.values_mut().filter(|entry| entry.is_object()) {
                *entry = Value::Bool(entry["enabled"] == true);
            }
        }
        settings
    }

    pub fn snapshot(&self) -> Value {
        self.client_settings(&self.current.lock())
    }

    pub fn apply_request(&self, payload: &Value) -> Result<Value, GatewayError> {
        self.update(
            payload.get("patch").unwrap_or(payload),
            payload.get("providerInstanceMutation"),
        )
    }

    pub fn apply_patch(&self, patch: &Value) -> Result<Value, GatewayError> {
        self.update(patch, None)
    }

    pub(crate) fn set_mobile_delegation(&self, enabled: bool) -> Result<Option<Value>, GatewayError> {
        let mut current = self.current.lock();
        let api = &current["apiDelegation"];
        let legacy = api.get("target").filter(|_| api.get("defaultSpecialist").is_none());
        let configured = api["specialists"].as_array().into_iter().flatten().chain(legacy)
            .filter_map(|profile| profile["instanceId"].as_str())
            .any(|id| current["textGenerators"][id]["enabled"] == true);
        if enabled && !configured { return Ok(None); }
        let patch = json!({"apiDelegation":{"enabled":enabled}});
        self.update_locked(&mut current, &patch, None).map(Some)
    }

    fn update(&self, patch: &Value, mutation: Option<&Value>) -> Result<Value, GatewayError> {
        self.update_locked(&mut self.current.lock(), patch, mutation)
    }

    fn update_locked(&self, current: &mut Value, patch: &Value, mutation: Option<&Value>) -> Result<Value, GatewayError> {
        let mut next = patch::apply(current, patch, mutation)?;
        persist_settings(current, &mut next, &self.secrets_dir, &self.path)?;
        let device_changed = ["enableDeviceSupport", "enableAgentDeviceAccess", "deviceOnboardingCompleted"]
            .iter().any(|key| current[*key] != next[*key]);
        *current = next;
        if device_changed {
            let enabled=current["enableDeviceSupport"]==true;
            self.device_enabled.send_if_modified(|value| std::mem::replace(value,enabled)!=enabled);
            if current["enableDeviceSupport"] != true { self.device_sessions.lock().clear(); }
            self.device_revision.send_modify(|n| *n += 1);
        }
        let allowed = Self::tunnel_allowed(current);
        self.tunnel.send_if_modified(|value| std::mem::replace(value, allowed) != allowed);
        Ok(self.client_settings(current))
    }
}

pub fn build_providers_snapshot() -> Vec<Value> {
    build_providers_snapshot_for_home(Path::new("."), &default_server_settings())
}

fn platform_os() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    }
}

fn platform_arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "other"
    }
}

pub fn host_label() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("Local"))
}

pub(crate) fn is_speech_platform_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let platform_ok = cfg!(all(target_os = "windows", target_arch = "x86_64"))
            || cfg!(all(
                target_os = "macos",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))
            || cfg!(all(
                target_os = "linux",
                any(target_arch = "x86_64", target_arch = "aarch64"),
                not(target_env = "musl")
            ));
        platform_ok && coop_ffi_speech::catalog::Catalog::embedded().is_ok()
    })
}

pub(crate) fn platform_machine_kind(server_mode: ServerMode) -> &'static str {
    match server_mode {
        ServerMode::Desktop => "desktop",
        ServerMode::Web => {
            if cfg!(target_os = "linux") {
                "linux"
            } else {
                "server"
            }
        }
    }
}

pub fn build_environment_descriptor_from_parts(
    environment_id: &str,
    server_mode: ServerMode,
    bind_host: &str,
) -> Value {
    let auth_mode = match server_mode {
        ServerMode::Desktop => "desktop-managed-local",
        ServerMode::Web => {
            if is_loopback_hostname(bind_host) {
                "loopback-browser"
            } else {
                "remote-reachable"
            }
        }
    };
    json!({
        "environmentId": environment_id,
        "label": host_label(),
        "platform": {
            "os": platform_os(),
            "arch": platform_arch(),
            "machine": platform_machine_kind(server_mode),
        },
        "serverVersion": env!("CARGO_PKG_VERSION"),
        "orchestrationProtocolVersion": ORCHESTRATION_PROTOCOL_VERSION,
        "authMode": auth_mode,
        "capabilities": environment_capabilities(),
    })
}

pub(crate) fn environment_capabilities() -> Value {
    let mut capabilities = json!({
            "voiceTranscription": is_speech_platform_supported(),
            "deleteThreadWithScratchFolder": true,
            "threadProjectFromScratch": true,
            "threadTitleRegeneration": true,
            "inlineMessageContext": true,
            "attachmentUploads": true,
            "fileAttachments": {"maxUploadBytes":crate::attachments::FILE_LIMIT},
            "freshContext": true,
            "sideChats": true,
            "threadPinning": true,
            "threadPinReorder": true,
            "threadActiveReorder": true,
            "threadVisitedTracking": true,
            "threadSnooze": true,
            "threadSettlement": true,
            "threadAutoSettleOptOut": true,
            "repositoryIdentity": false,
            "connectionProbe": true,
            "threadForceStop": true,
            "threadStop": true,
            "shellThreadFamilies": true,
            "shellOlderSettled": true,
            "storageCleanup": true,
            "storageCleanupRun": true,
            "databaseStorage": true,
            "worktreesDirectory": true,
            "secretSourceCheck": true,
            "ignoredFileListing": true,
            "ignoredFileSearch": true,
            "projectOrganization": true,
            "previewTunnelSetting": true,
            "commandOutputStreaming": true,
            "triage": true,
            "accessTokenRenewal": true,
            "environmentThemes": true,
            "usageLimitSources": false,
            "mcpModeLimitHeader": true,
            "linkFence": true,
            "agentActivityPublishing": false,
            "mcpHostedApproval": false,
    });
    for key in [
        "vcsBranchStatus", "pullRequests", "pullRequestChecks", "issues",
        "threadPullRequests", "threadPullRequestLinking", "peerLinks",
        "oneTimeSchedules", "scheduledTaskThreadModes",
        "requiredWorktreeBootstrap", "projectSettingsOverrides",
        "projectProviderInstanceOverrides", "usagePriceOverrides",
        "projectCloneTracking", "environmentIcon", "serverBrowser",
        "mcpApprovalCodes", "linkedThreadRefreshes", "issueLinkedThreads",
        "projectWorktreeCleanup", "settledWorktreeCleanup",
    ] {
        capabilities[key] = Value::Bool(true);
    }
    #[cfg(unix)]
    {
        capabilities["localServerStop"] = Value::Bool(true);
    }
    capabilities
}

pub fn build_auth_descriptor_from_parts(
    server_mode: ServerMode,
    bind_host: &str,
    cookie_name: &str,
) -> Value {
    let (policy, bootstrap_methods): (&str, &[&str]) = match server_mode {
        ServerMode::Desktop => (
            "desktop-managed-local",
            &["desktop-bootstrap", "one-time-token"],
        ),
        ServerMode::Web if is_loopback_hostname(bind_host) => {
            ("loopback-browser", &["one-time-token"])
        }
        ServerMode::Web => ("remote-reachable", &["one-time-token"]),
    };
    json!({
        "policy": policy,
        "bootstrapMethods": bootstrap_methods,
        "sessionMethods": ["browser-session-cookie", "bearer-access-token", "dpop-access-token"],
        "sessionCookieName": cookie_name,
        "serverUpdateScope": "environment:maintain",
    })
}

pub fn build_server_config_snapshot(
    environment_id: &str,
    server_mode: ServerMode,
    bind_host: &str,
    cookie_name: &str,
    home_dir: &Path,
    cwd: &str,
    settings: Value,
) -> Value {
    let now_rfc3339 = format_unix_secs_rfc3339(unix_now_secs());
    let keybindings_path = home_dir.join("userdata").join("keybindings.json");
    let kb_snap = load_keybindings_snapshot(home_dir);
    let providers = build_providers_snapshot_for_home(home_dir, &settings);
    let logs_dir = home_dir.join("logs");
    let scratch_root = crate::workspace_roots::resolve_scratch_root(home_dir);
    let new_projects_root = home_dir.join("projects");
    let reveal_kind = crate::editor::reveal_in_file_manager_kind();
    let mut config = json!({
        "environment": build_environment_descriptor_from_parts(environment_id, server_mode, bind_host),
        "auth": build_auth_descriptor_from_parts(server_mode, bind_host, cookie_name),
        "cwd": cwd,
        "hostname": host_label(),
        "keybindingsConfigPath": keybindings_path.display().to_string(),
        "keybindings": kb_snap.keybindings,
        "issues": kb_snap.issues,
        "providers": providers,
        "availableEditors": crate::editor::available(),
        "observability": {
            "logsDirectoryPath": logs_dir.display().to_string(),
            "localTracingEnabled": false,
            "otlpTracesEnabled": false,
            "otlpMetricsEnabled": false,
            "otlpLogsEnabled": false,
        },
        "settings": settings,
        "shellResumeCompletionMarker": true,
        "shellThreadFamilies": true,
        "shellOlderSettled": true,
        "threadLinkMetadata": true,
        "threadSnapshotPagination": true,
        "threadResumeCompletionMarker": true,
        "threadFind": true,
        "threadFindProgressive": true,
        "secretProviderSettings": true,
        "secretReferences": true,
        "secretRequestReferences": true,
        "shellRevealInFileManager": reveal_kind.is_some(),
        "newProjectsRoot": new_projects_root.display().to_string(),
        "serverTime": now_rfc3339,
    });
    if let (Some(root), Some(obj)) = (scratch_root, config.as_object_mut()) {
        obj.insert(
            String::from("scratchWorkspaceRoot"),
            json!(root.display().to_string()),
        );
    }
    if let (Some(kind), Some(obj)) = (reveal_kind, config.as_object_mut()) {
        obj.insert(String::from("shellRevealInFileManagerKind"), json!(kind));
    }
    config
}
