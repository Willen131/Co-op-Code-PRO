//! CLI argument parsing, bootstrap NDJSON contract, and service unit generation for `coop-server`.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 3773;
pub const DEFAULT_PAIR_TTL_SECS: i64 = 180;
pub const HEARTBEAT_INTERVAL_SECS: u64 = 15;
pub const SERVICE_TASK_NAME: &str = "Co-op Code Server";
pub const SYSTEMD_UNIT_NAME: &str = "coop-server.service";

pub const EXIT_CODE_STATE_DIR_OWNED: i32 = 78;

pub const USAGE: &str = "\
usage: coop-server [serve] [--home-dir <dir>] [--host <ip>] [--port <u16>] [--allow-port-fallback] [--static-assets-dir <dir>] [--share] [--no-seed] [--mode desktop|server] [--bootstrap-fd 0|3]
       coop-server pair [--home-dir <dir>] [--host <ip>] [--port <u16>] [--ttl-secs <secs>] [--label <text>] [--scope <scope>...]
       coop-server doctor [--home-dir <dir>] [--fix]
       coop-server service <install|uninstall|start|stop|status> [--home-dir <dir>] [--host <ip>] [--port <u16>] [--program <path>] [--dry-run]
       coop-server [--version | -h | --help]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerCliMode {
    Desktop,
    Server,
}

impl ServerCliMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Server => "server",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapFd {
    Stdin = 0,
    Fd3 = 3,
}

impl BootstrapFd {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "0" => Ok(Self::Stdin),
            "3" => Ok(Self::Fd3),
            other => Err(format!("invalid --bootstrap-fd `{other}`: expected 0 or 3")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceAction {
    Install,
    Uninstall,
    Start,
    Stop,
    Status,
}

impl ServiceAction {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "install" => Ok(Self::Install),
            "uninstall" => Ok(Self::Uninstall),
            "start" => Ok(Self::Start),
            "stop" => Ok(Self::Stop),
            "status" => Ok(Self::Status),
            other => Err(format!(
                "unknown service action `{other}`: expected install|uninstall|start|stop|status"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Uninstall => "uninstall",
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Status => "status",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeOptions {
    pub home_dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub allow_port_fallback: bool,
    pub static_assets_dir: Option<PathBuf>,
    pub share: bool,
    pub no_seed: bool,
    pub mode: ServerCliMode,
    pub bootstrap_fd: Option<BootstrapFd>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairOptions {
    pub home_dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub ttl_secs: i64,
    pub label: Option<String>,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorOptions {
    pub home_dir: PathBuf,
    pub fix: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceOptions {
    pub action: ServiceAction,
    pub home_dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub program_path: Option<PathBuf>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Help,
    Version,
    Serve(ServeOptions),
    Pair(PairOptions),
    Doctor(DoctorOptions),
    Service(ServiceOptions),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapEnvelope {
    pub mode: String,
    #[serde(default)]
    pub no_browser: bool,
    pub port: u16,
    #[serde(default)]
    pub allow_port_fallback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_assets_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coop_home: Option<PathBuf>,
    pub host: String,
    pub desktop_bootstrap_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_bootstrap_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_readiness_secret: Option<String>,
    #[serde(default)]
    pub desktop_mobile_access: bool,
    #[serde(default)]
    pub tailscale_serve_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_serve_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_monitor_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp_traces_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp_metrics_url: Option<String>,
}

impl BootstrapEnvelope {
    pub fn parse_ndjson_line(line: &str) -> Result<Self, String> {
        let trimmed = line.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            return Err(String::from("bootstrap descriptor line is empty"));
        }
        serde_json::from_str(trimmed)
            .map_err(|err| format!("invalid bootstrap descriptor JSON: {err}"))
    }

    pub fn effective_readiness_secret(&self) -> Option<&str> {
        self.desktop_readiness_secret
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.desktop_bootstrap_secret
                    .as_deref()
                    .filter(|s| !s.is_empty())
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ControlFrame {
    ServerReady {
        port: u16,
        host: String,
        #[serde(rename = "environmentId")]
        environment_id: String,
        mode: String,
    },
    Heartbeat {
        pid: u32,
        port: u16,
        #[serde(rename = "seq")]
        seq: u64,
        #[serde(rename = "activeSessions")]
        active_sessions: usize,
        #[serde(rename = "tsUnixSecs")]
        ts_unix_secs: u64,
    },
    Shutdown {
        pid: u32,
        reason: String,
    },
}

impl ControlFrame {
    pub fn encode_ndjson(&self) -> Result<String, String> {
        serde_json::to_string(self)
            .map(|s| format!("{s}\n"))
            .map_err(|err| format!("encode control frame failed: {err}"))
    }
}

pub fn db_path_for(home_dir: &Path) -> PathBuf {
    home_dir.join("userdata").join("statev2.sqlite")
}

pub fn secrets_dir_for(home_dir: &Path) -> PathBuf {
    home_dir.join("userdata").join("secrets")
}

pub fn parse_bind_ip(host: &str) -> Result<IpAddr, String> {
    host.trim()
        .parse::<IpAddr>()
        .map_err(|err| format!("invalid --host IP `{host}`: {err}"))
}

pub fn format_http_origin(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    }
}

pub fn parse_args(args: &[&str]) -> Result<CliCommand, String> {
    match args {
        [] => parse_serve_args(&[]),
        ["-h" | "--help" | "help"] => Ok(CliCommand::Help),
        ["--version" | "-V"] => Ok(CliCommand::Version),
        ["serve", rest @ ..] => parse_serve_args(rest),
        ["pair", rest @ ..] => parse_pair_args(rest),
        ["doctor", rest @ ..] => parse_doctor_args(rest),
        ["service", rest @ ..] => parse_service_args(rest),
        [first, ..] if first.starts_with('-') => parse_serve_args(args),
        [unknown, ..] => Err(format!(
            "unknown subcommand `{unknown}`. Run `coop-server --help` for usage."
        )),
    }
}

fn next_value<'a>(args: &'a [&'a str], idx: usize, flag: &str) -> Result<&'a str, String> {
    args.get(idx + 1)
        .copied()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_port(raw: &str) -> Result<u16, String> {
    raw.parse::<u16>()
        .map_err(|err| format!("invalid --port `{raw}`: {err}"))
}

fn parse_mode(raw: &str) -> Result<ServerCliMode, String> {
    match raw {
        "desktop" => Ok(ServerCliMode::Desktop),
        "server" => Ok(ServerCliMode::Server),
        other => Err(format!("invalid --mode `{other}`: expected desktop or server")),
    }
}

fn parse_serve_args(args: &[&str]) -> Result<CliCommand, String> {
    let mut opts = ServeOptions {
        home_dir: PathBuf::new(),
        host: String::from(DEFAULT_HOST),
        port: DEFAULT_PORT,
        allow_port_fallback: false,
        static_assets_dir: None,
        share: false,
        no_seed: false,
        mode: ServerCliMode::Server,
        bootstrap_fd: None,
    };
    let mut idx = 0;
    while idx < args.len() {
        match args[idx] {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "--version" | "-V" => return Ok(CliCommand::Version),
            "--share" => { opts.share = true; idx += 1; }
            "--no-seed" => { opts.no_seed = true; idx += 1; }
            "--allow-port-fallback" => { opts.allow_port_fallback = true; idx += 1; }
            "--static-assets-dir" => {
                opts.static_assets_dir = Some(PathBuf::from(next_value(args, idx, "--static-assets-dir")?));
                idx += 2;
            }
            "--home-dir" | "--base-dir" => {
                opts.home_dir = PathBuf::from(next_value(args, idx, args[idx])?);
                idx += 2;
            }
            "--host" => {
                let raw = next_value(args, idx, "--host")?;
                let _ = parse_bind_ip(raw)?;
                opts.host = raw.to_owned();
                idx += 2;
            }
            "--port" => { opts.port = parse_port(next_value(args, idx, "--port")?)?; idx += 2; }
            "--mode" => { opts.mode = parse_mode(next_value(args, idx, "--mode")?)?; idx += 2; }
            "--bootstrap-fd" => {
                opts.bootstrap_fd = Some(BootstrapFd::parse(next_value(args, idx, "--bootstrap-fd")?)?);
                idx += 2;
            }
            other => return Err(format!("unexpected flag `{other}` for `serve`")),
        }
    }
    Ok(CliCommand::Serve(opts))
}

fn parse_pair_args(args: &[&str]) -> Result<CliCommand, String> {
    let mut opts = PairOptions {
        home_dir: PathBuf::new(),
        host: String::from(DEFAULT_HOST),
        port: DEFAULT_PORT,
        ttl_secs: DEFAULT_PAIR_TTL_SECS,
        label: None,
        scopes: vec![
            String::from("orchestration:read"),
            String::from("orchestration:operate"),
        ],
    };
    let mut custom_scopes = Vec::new();
    let mut idx = 0;
    while idx < args.len() {
        match args[idx] {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "--home-dir" | "--base-dir" => {
                opts.home_dir = PathBuf::from(next_value(args, idx, args[idx])?);
                idx += 2;
            }
            "--host" => {
                let raw = next_value(args, idx, "--host")?;
                let _ = parse_bind_ip(raw)?;
                opts.host = raw.to_owned();
                idx += 2;
            }
            "--port" => {
                opts.port = parse_port(next_value(args, idx, "--port")?)?;
                idx += 2;
            }
            "--ttl-secs" => {
                let raw = next_value(args, idx, "--ttl-secs")?;
                let ttl = raw
                    .parse::<i64>()
                    .map_err(|err| format!("invalid --ttl-secs `{raw}`: {err}"))?;
                if ttl <= 0 {
                    return Err(String::from("--ttl-secs must be positive"));
                }
                opts.ttl_secs = ttl;
                idx += 2;
            }
            "--label" => {
                opts.label = Some(next_value(args, idx, "--label")?.to_owned());
                idx += 2;
            }
            "--scope" => {
                custom_scopes.push(next_value(args, idx, "--scope")?.to_owned());
                idx += 2;
            }
            other => return Err(format!("unexpected flag `{other}` for `pair`")),
        }
    }
    if !custom_scopes.is_empty() {
        opts.scopes = custom_scopes;
    }
    Ok(CliCommand::Pair(opts))
}

fn parse_doctor_args(args: &[&str]) -> Result<CliCommand, String> {
    let mut opts = DoctorOptions {
        home_dir: PathBuf::new(),
        fix: false,
    };
    let mut idx = 0;
    while idx < args.len() {
        match args[idx] {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "--fix" => {
                opts.fix = true;
                idx += 1;
            }
            "--home-dir" | "--base-dir" => {
                opts.home_dir = PathBuf::from(next_value(args, idx, args[idx])?);
                idx += 2;
            }
            other => return Err(format!("unexpected flag `{other}` for `doctor`")),
        }
    }
    Ok(CliCommand::Doctor(opts))
}

fn parse_service_args(args: &[&str]) -> Result<CliCommand, String> {
    let Some((first, rest)) = args.split_first() else {
        return Err(String::from(
            "missing service action: expected install|uninstall|start|stop|status",
        ));
    };
    if matches!(*first, "-h" | "--help") {
        return Ok(CliCommand::Help);
    }
    let action = ServiceAction::parse(first)?;
    let mut opts = ServiceOptions {
        action,
        home_dir: PathBuf::new(),
        host: String::from(DEFAULT_HOST),
        port: DEFAULT_PORT,
        program_path: None,
        dry_run: false,
    };
    let mut idx = 0;
    while idx < rest.len() {
        match rest[idx] {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "--dry-run" => {
                opts.dry_run = true;
                idx += 1;
            }
            "--home-dir" | "--base-dir" => {
                opts.home_dir = PathBuf::from(next_value(rest, idx, rest[idx])?);
                idx += 2;
            }
            "--host" => {
                let raw = next_value(rest, idx, "--host")?;
                let _ = parse_bind_ip(raw)?;
                opts.host = raw.to_owned();
                idx += 2;
            }
            "--port" => {
                opts.port = parse_port(next_value(rest, idx, "--port")?)?;
                idx += 2;
            }
            "--program" => {
                opts.program_path = Some(PathBuf::from(next_value(rest, idx, "--program")?));
                idx += 2;
            }
            other => return Err(format!("unexpected flag `{other}` for `service`")),
        }
    }
    Ok(CliCommand::Service(opts))
}

pub fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn render_systemd_user_unit(program: &Path, opts: &ServiceOptions) -> String {
    let exe = program.display().to_string().replace('"', "\\\"");
    let home = opts.home_dir.display().to_string().replace('"', "\\\"");
    format!(
        "[Unit]\n\
         Description=Co-op Code headless server\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         Environment=\"COOP_CODE_HOME={home}\"\n\
         ExecStart=\"{exe}\" serve --home-dir \"{home}\" --host {host} --port {port} --mode server\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         KillMode=control-group\n\
         TimeoutStopSec=15\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        host = opts.host,
        port = opts.port,
    )
}

pub fn render_windows_schtasks_xml(program: &Path, opts: &ServiceOptions) -> String {
    let exe = xml_escape(&program.display().to_string());
    let home = xml_escape(&opts.home_dir.display().to_string());
    let args = xml_escape(&format!(
        "serve --home-dir \"{}\" --host {} --port {} --mode server",
        opts.home_dir.display(),
        opts.host,
        opts.port,
    ));
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
         <Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
           <RegistrationInfo>\n\
             <Description>Co-op Code headless server ({home})</Description>\n\
           </RegistrationInfo>\n\
           <Triggers>\n\
             <LogonTrigger><Enabled>true</Enabled></LogonTrigger>\n\
           </Triggers>\n\
           <Settings>\n\
             <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
             <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
             <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
             <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n\
             <Enabled>true</Enabled>\n\
           </Settings>\n\
           <Actions Context=\"Author\">\n\
             <Exec>\n\
               <Command>{exe}</Command>\n\
               <Arguments>{args}</Arguments>\n\
             </Exec>\n\
           </Actions>\n\
         </Task>\n"
    )
}

pub fn service_unit_path(home_dir: &Path, is_windows: bool) -> PathBuf {
    if is_windows {
        home_dir.join("service").join("coop-server-task.xml")
    } else {
        home_dir.join("service").join(SYSTEMD_UNIT_NAME)
    }
}

pub fn service_action_commands(
    action: ServiceAction,
    unit_path: &Path,
    is_windows: bool,
) -> Vec<Vec<String>> {
    let unit = unit_path.display().to_string();
    let s = |items: &[&str]| items.iter().map(|i| (*i).to_owned()).collect::<Vec<_>>();
    if is_windows {
        match action {
            ServiceAction::Install => vec![s(&["schtasks", "/Create", "/XML", &unit, "/TN", SERVICE_TASK_NAME, "/F"])],
            ServiceAction::Uninstall => vec![s(&["schtasks", "/Delete", "/TN", SERVICE_TASK_NAME, "/F"])],
            ServiceAction::Start => vec![s(&["schtasks", "/Run", "/TN", SERVICE_TASK_NAME])],
            ServiceAction::Stop => vec![s(&["schtasks", "/End", "/TN", SERVICE_TASK_NAME])],
            ServiceAction::Status => vec![s(&["schtasks", "/Query", "/TN", SERVICE_TASK_NAME, "/FO", "LIST"])],
        }
    } else {
        match action {
            ServiceAction::Install => vec![
                s(&["systemctl", "--user", "daemon-reload"]),
                s(&["systemctl", "--user", "enable", SYSTEMD_UNIT_NAME]),
            ],
            ServiceAction::Uninstall => vec![
                s(&["systemctl", "--user", "disable", "--now", SYSTEMD_UNIT_NAME]),
                s(&["systemctl", "--user", "daemon-reload"]),
            ],
            ServiceAction::Start => vec![s(&["systemctl", "--user", "start", SYSTEMD_UNIT_NAME])],
            ServiceAction::Stop => vec![s(&["systemctl", "--user", "stop", SYSTEMD_UNIT_NAME])],
            ServiceAction::Status => vec![s(&["systemctl", "--user", "status", SYSTEMD_UNIT_NAME])],
        }
    }
}
