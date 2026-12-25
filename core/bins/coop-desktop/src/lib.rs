//! @layer L4
//! @purpose Native desktop host library modules: 136-IPC router, bridge script, tray icon/teardown, supervisor, diagnostics & WSL/SSH push
//! @invariants Desktop-only binary crate; `main.rs` stays <= 500 lines and every module <= 600 lines
//! @public-surface boot_paths, bridge_script, diagnostics, host_port, ipc_router, keyring_store, native_host, remote_push, sidecar_host, single_instance, supervisor, supervisor_loop, tray_icon, tray_window, underlay_host, web_message, win32_dialogs

pub mod boot_paths;
pub mod bridge_script;
pub mod bridge_script_caption;
pub mod bridge_script_engine;
pub mod cli_tools;
pub mod diagnostics;
pub mod host_port;
pub mod ipc_router;
pub mod keyring_store;
pub mod legacy_home;
pub use coop_sqlite::legacy_leveldb;
pub mod legacy_os_crypt;
mod local_skills;
mod notification_badge;
mod preview_ipc;
mod cli_install;
pub mod mobile_access_ipc;
pub mod native_host;
pub mod remote_push;
pub mod shutdown;
pub mod sidecar_host;
pub mod single_instance;
pub mod snap_shot;
pub mod supervisor;
pub mod supervisor_loop;
pub mod tray_icon;
pub mod tray_window;
pub mod underlay_host;
pub mod web_message;
pub mod win32_dialogs;
pub mod window_bounds;
