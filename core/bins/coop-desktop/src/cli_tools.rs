//! @layer L4
//! @purpose CLI-only query and remote push commands (`--status`, `--check-preflight`, `--list-wsl`, `--push-wsl`, `--push-ssh`)
//! @invariants Keeps `main.rs` <= 500 LOC; zero unwrap/expect

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use coop_extension_mgr::EMBEDDED_BROWSER_CEF_ID;
use coop_preview_engine::preflight::{ProbeOptions, probe as probe_preview_preflight};
use serde::Serialize;

use crate::bridge_script::DESKTOP_BRIDGE_GLOBAL;
use crate::ipc_router::SSH_PASSWORD_PROMPT_CANCELLED_RESULT;
use crate::keyring_store::DesktopKeyringStore;
use crate::remote_push::{
    REMOTE_BOOTSTRAP_FD_ARG, RemotePushController, SshTarget, resolve_bundled_linux_elf,
};
use crate::supervisor::{
    BackendSupervisor, HEARTBEAT_INTERVAL_SECS, HEARTBEAT_MAX_CONSECUTIVE_MISSES, SupervisorConfig,
};
use crate::tray_window::{
    HostPlatform, IDLE_TRAY_MEMORY_BUDGET_MB, MACOS_WORKSPACE_TOPBAR_HEIGHT,
    RESTORE_TARGET_BUDGET_MS, TITLEBAR_HEIGHT,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostStatusReport {
    pub version: &'static str,
    pub platform_origin: &'static str,
    pub titlebar_height_dip: u32,
    pub macos_topbar_height_dip: u32,
    pub tray_idle_budget_mb: (u32, u32),
    pub restore_budget_ms: u64,
    pub heartbeat_interval_secs: u64,
    pub heartbeat_max_misses: u32,
    pub keyring_service: String,
    pub keyring_platform: &'static str,
    pub bridge_global: &'static str,
    pub ssh_cancel_sentinel: &'static str,
    pub remote_bootstrap_flag: &'static str,
    pub cef_extension_id: &'static str,
}

pub fn build_status_report(app_id: Option<&str>) -> HostStatusReport {
    let keyring = DesktopKeyringStore::open_native(app_id);
    HostStatusReport {
        version: env!("CARGO_PKG_VERSION"),
        platform_origin: HostPlatform::current().app_origin(),
        titlebar_height_dip: TITLEBAR_HEIGHT,
        macos_topbar_height_dip: MACOS_WORKSPACE_TOPBAR_HEIGHT,
        tray_idle_budget_mb: IDLE_TRAY_MEMORY_BUDGET_MB,
        restore_budget_ms: RESTORE_TARGET_BUDGET_MS,
        heartbeat_interval_secs: HEARTBEAT_INTERVAL_SECS,
        heartbeat_max_misses: HEARTBEAT_MAX_CONSECUTIVE_MISSES,
        keyring_service: keyring.service_name().to_owned(),
        keyring_platform: keyring.platform().label(),
        bridge_global: DESKTOP_BRIDGE_GLOBAL,
        ssh_cancel_sentinel: SSH_PASSWORD_PROMPT_CANCELLED_RESULT,
        remote_bootstrap_flag: REMOTE_BOOTSTRAP_FD_ARG,
        cef_extension_id: EMBEDDED_BROWSER_CEF_ID,
    }
}

pub fn run_list_wsl() -> ExitCode {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return ExitCode::FAILURE;
    };
    let pusher = RemotePushController::default();
    match rt.block_on(pusher.list_wsl_distros()) {
        Ok(list) => {
            println!("{}", serde_json::json!({ "distros": list }));
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("coop-desktop: list WSL distros failed: {err}");
            ExitCode::FAILURE
        }
    }
}

pub fn run_push_remote(
    wsl_distro: Option<&str>,
    ssh_host: Option<&str>,
    explicit_elf: Option<&Path>,
    control_path: Option<&Path>,
    port: u16,
    home_dir: PathBuf,
) -> ExitCode {
    let Some(elf_path) = resolve_bundled_linux_elf(explicit_elf) else {
        eprintln!("coop-desktop: Linux coop-server ELF payload not found (pass --elf <path>)");
        return ExitCode::FAILURE;
    };
    let Ok(elf_bytes) = std::fs::read(&elf_path) else {
        eprintln!("coop-desktop: failed to read ELF binary `{}`", elf_path.display());
        return ExitCode::FAILURE;
    };
    let sup_cfg = SupervisorConfig::localhost_default(elf_path, home_dir, port);
    let Ok(sup) = BackendSupervisor::new(sup_cfg) else { return ExitCode::FAILURE; };
    let Ok(bootstrap) = sup.build_bootstrap_payload(0) else { return ExitCode::FAILURE; };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return ExitCode::FAILURE;
    };
    let pusher = RemotePushController::default();
    let res = if let Some(distro) = wsl_distro {
        rt.block_on(pusher.push_and_launch_wsl(distro, &elf_bytes, &bootstrap))
    } else if let (Some(host), Some(ctrl)) = (ssh_host, control_path) {
        let target = SshTarget { host: host.to_owned(), user: None, port: None, identity_file: None };
        rt.block_on(pusher.push_and_launch_ssh(&target, ctrl, &elf_bytes, &bootstrap))
    } else {
        return ExitCode::FAILURE;
    };
    match res {
        Ok(out) => {
            println!("{}", serde_json::json!({ "sha256": out.sha256, "pushed": out.pushed_binary, "remotePath": out.remote_rel_path }));
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("coop-desktop: remote push failed: {err}");
            ExitCode::FAILURE
        }
    }
}

pub fn run_preflight() -> ExitCode {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        eprintln!("coop-desktop: failed to initialize tokio runtime for preflight");
        return ExitCode::FAILURE;
    };
    let report = rt.block_on(probe_preview_preflight(ProbeOptions::default(), None, None));
    let summary = serde_json::json!({
        "ready": report.ready(),
        "timedOut": report.timed_out,
        "diagnosticCount": report.diagnostics.len(),
    });
    println!("{summary}");
    if report.ready() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
