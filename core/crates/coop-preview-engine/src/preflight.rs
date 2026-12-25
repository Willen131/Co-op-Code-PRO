use std::time::Duration;

pub const PREFLIGHT_BUDGET: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreflightScenario {
    Win32WebView2RuntimeMissing,
    LinuxChromiumMissing,
    LinuxSnapFlatpakSandboxRestricted,
    LinuxWaylandCompanionWindowNotice,
    CdpHandshakeBlocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remediation {
    InstallWebView2Runtime,
    InstallOrSelectChromium,
    SelectBrowserWithPipeAccess,
    OpenCompanionWindow,
    CheckDebuggingPolicyAndRetry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreflightIssue {
    pub scenario: PreflightScenario,
    pub action: Remediation,
    pub blocking: bool,
}

impl PreflightScenario {
    pub fn issue(self) -> PreflightIssue {
        let action = match self {
            Self::Win32WebView2RuntimeMissing => Remediation::InstallWebView2Runtime,
            Self::LinuxChromiumMissing => Remediation::InstallOrSelectChromium,
            Self::LinuxSnapFlatpakSandboxRestricted => Remediation::SelectBrowserWithPipeAccess,
            Self::LinuxWaylandCompanionWindowNotice => Remediation::OpenCompanionWindow,
            Self::CdpHandshakeBlocked => Remediation::CheckDebuggingPolicyAndRetry,
        };
        PreflightIssue {
            scenario: self,
            action,
            blocking: self != Self::LinuxWaylandCompanionWindowNotice,
        }
    }
}

/// Elapsed time is measured from the shared start of all checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreflightResult {
    Ready,
    Issue(PreflightIssue),
    Unknown,
}

impl PreflightResult {
    pub fn at_elapsed(elapsed: Duration, issue: Option<PreflightScenario>) -> Self {
        if elapsed >= PREFLIGHT_BUDGET {
            Self::Unknown
        } else if let Some(scenario) = issue {
            Self::Issue(scenario.issue())
        } else {
            Self::Ready
        }
    }
}

use crate::cdp_transport::CdpTransport;
use std::path::{Path, PathBuf};

pub type PreflightDiagnostic = PreflightIssue;

#[derive(Default, Debug)]
pub struct ProbeOptions {
    pub browser: Option<PathBuf>,
    pub wayland_subsurface: bool,
}

#[derive(Default, Debug)]
pub struct PreflightReport {
    pub diagnostics: Vec<PreflightDiagnostic>,
    pub timed_out: bool,
    pub browser: Option<PathBuf>,
}

impl PreflightReport {
    pub fn ready(&self) -> bool {
        !self.timed_out && self.diagnostics.iter().all(|d| !d.blocking)
    }

    fn add(&mut self, scenario: PreflightScenario) {
        self.diagnostics.push(scenario.issue());
    }
}

#[cfg(any(target_os = "linux", test))]
fn linux_report(
    browser: Option<PathBuf>,
    sandbox: bool,
    wayland: bool,
    subsurface: bool,
) -> PreflightReport {
    use PreflightScenario::*;
    let mut report = PreflightReport {
        browser,
        ..Default::default()
    };
    if report.browser.is_none() {
        report.add(LinuxChromiumMissing);
    } else if sandbox
        || report.browser.as_deref().is_some_and(|path| {
            ["/snap", "/var/lib/snapd/snap", "/var/lib/flatpak", "/app"]
                .iter()
                .any(|p| path.starts_with(p))
                || path.components().any(|p| p.as_os_str() == "flatpak")
        })
    {
        report.add(LinuxSnapFlatpakSandboxRestricted);
    }
    if !wayland || !subsurface {
        report.add(LinuxWaylandCompanionWindowNotice);
    }
    report
}

#[cfg(target_os = "linux")]
fn platform(options: ProbeOptions) -> PreflightReport {
    use std::{env, os::unix::fs::PermissionsExt};
    let executable = |p: &PathBuf| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let browser = match options.browser {
        Some(p) => Some(p).filter(executable),
        None => env::var_os("PATH").and_then(|paths| {
            env::split_paths(&paths)
                .filter(|dir| dir.is_absolute())
                .flat_map(|dir| {
                    [
                        "chromium",
                        "chromium-browser",
                        "google-chrome",
                        "google-chrome-stable",
                        "microsoft-edge",
                        "microsoft-edge-stable",
                    ]
                    .into_iter()
                    .map(move |name| dir.join(name))
                })
                .find(executable)
        }),
    };
    let sandbox = env::var_os("SNAP").is_some()
        || env::var_os("FLATPAK_ID").is_some()
        || Path::new("/.flatpak-info").exists()
        || browser
            .as_ref()
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| p.starts_with("/snap") || p == Path::new("/usr/bin/snap"));
    let wayland = env::var_os("WAYLAND_DISPLAY").is_some()
        || env::var("XDG_SESSION_TYPE").is_ok_and(|s| s == "wayland");
    linux_report(browser, sandbox, wayland, options.wayland_subsurface)
}

#[cfg(windows)]
fn platform(options: ProbeOptions) -> PreflightReport {
    let mut report = PreflightReport::default();
    if !options.browser.as_deref().is_some_and(Path::is_file) && !webview_runtime_present() {
        report.add(PreflightScenario::Win32WebView2RuntimeMissing);
    }
    report
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform(_: ProbeOptions) -> PreflightReport {
    PreflightReport::default()
}

#[cfg(windows)]
fn webview_runtime_present() -> bool {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            root: isize,
            path: *const u16,
            options: u32,
            access: u32,
            key: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            key: isize,
            name: *const u16,
            reserved: *mut u32,
            kind: *mut u32,
            data: *mut u8,
            size: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: isize) -> i32;
    }
    let key: Vec<_> =
        r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
            .encode_utf16()
            .chain([0])
            .collect();
    let name = [112u16, 118, 0];
    [0x80000001u32, 0x80000002].into_iter().any(|root| {
        let mut handle = 0;
        let mut version = [0u16; 64];
        let mut size = std::mem::size_of_val(&version) as u32;
        let mut kind = 0;
        // SAFETY: predefined sign-extended roots, NUL-terminated names, byte-sized output buffer.
        let ok = unsafe {
            if RegOpenKeyExW(root as i32 as isize, key.as_ptr(), 0, 0x201, &mut handle) != 0 {
                return false;
            }
            let result = RegQueryValueExW(
                handle,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                version.as_mut_ptr().cast(),
                &mut size,
            );
            RegCloseKey(handle);
            result == 0 && kind == 1
        };
        ok && String::from_utf16_lossy(&version)
            .split('.')
            .next()
            .is_some_and(|v| v.parse::<u32>().is_ok_and(|n| n > 0))
    })
}

/// The UI apartment must remain free to deliver WebView2 completions.
pub async fn detect(
    options: ProbeOptions,
    transport: &CdpTransport,
    session: Option<&str>,
) -> PreflightReport {
    probe(options, Some(transport), session).await
}

/// Can also diagnose a failed launch, before a usable transport exists.
pub async fn probe(
    options: ProbeOptions,
    transport: Option<&CdpTransport>,
    session: Option<&str>,
) -> PreflightReport {
    let Some(transport) = transport else {
        return platform(options);
    };
    let deadline = tokio::time::Instant::now() + PREFLIGHT_BUDGET;
    let worker = tokio::task::spawn_blocking(move || platform(options));
    let Ok(Ok(mut report)) = tokio::time::timeout_at(deadline, worker).await else {
        return PreflightReport {
            timed_out: true,
            ..Default::default()
        };
    };
    if report.ready() {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            report.timed_out = true;
            report.add(PreflightScenario::CdpHandshakeBlocked);
            return report;
        }
        match transport
            .call(session, "Page.getFrameTree", serde_json::json!({}), left)
            .await
        {
            Ok(v) if v["frameTree"]["frame"].is_object() => {}
            Err(crate::cdp_transport::TransportError::Timeout) => {
                report.timed_out = true;
                report.add(PreflightScenario::CdpHandshakeBlocked);
            }
            _ => {
                report.add(PreflightScenario::CdpHandshakeBlocked);
            }
        }
    }
    report
}

#[cfg(test)]
#[test]
fn probe_without_transport_reports_platform_readiness() {
    use std::task::{Context, Poll, Waker};

    let mut probe = std::pin::pin!(probe(ProbeOptions::default(), None, None));
    let Poll::Ready(report) = probe.as_mut().poll(&mut Context::from_waker(Waker::noop())) else {
        panic!("standalone platform probe must complete synchronously");
    };
    assert!(!report.timed_out);
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.scenario == PreflightScenario::CdpHandshakeBlocked)
    );
}

#[cfg(test)]
#[test]
fn linux_probe_distinguishes_capabilities() {
    use PreflightScenario::*;
    let missing = linux_report(None, false, true, true);
    assert_eq!(missing.diagnostics, [LinuxChromiumMissing.issue()]);
    let sandbox = linux_report(Some("/snap/bin/chromium".into()), false, false, false);
    assert_eq!(
        sandbox.diagnostics,
        [
            LinuxSnapFlatpakSandboxRestricted.issue(),
            LinuxWaylandCompanionWindowNotice.issue()
        ]
    );
    let x11 = linux_report(Some("/usr/bin/chromium".into()), false, false, true);
    assert!(x11.ready());
    assert_eq!(x11.diagnostics, [LinuxWaylandCompanionWindowNotice.issue()]);
}
