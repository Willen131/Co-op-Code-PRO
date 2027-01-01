//! Project the failed generation's diagnostic tail onto a fixed vocabulary.
//! Never send raw stderr, arbitrary stage labels, user paths or environment values.
use std::fmt::Write as _;

const STAGES: &[&str] = &[
    "bootstrap",
    "home.lock",
    "sqlite.open",
    "sqlite_wal",
    "sqlite_import",
    "sqlite_backup",
    "sqlite_snapshot",
    "sqlite_quick_check",
    "sqlite_verify",
    "sqlite_migration",
    "sqlite_recovery",
    "recovery.prepare",
    "gateway.bind",
    "secrets.open",
    "gateway.build",
    "providers.discover",
    "providers.start",
    "tailscale.share",
    "gateway.serve",
    "runtime.publish",
    "serverReady.hmac",
];

fn category(line: &str) -> &'static str {
    let lower = line.to_ascii_lowercase();
    for (pattern, label) in [
        ("already owned", "Another server owns this database"),
        ("os error 10048", "Port in use"),
        ("address already in use", "Port in use"),
        ("os error 112", "Disk full"),
        ("disk is full", "Disk full"),
        ("no space left", "Disk full"),
        ("os error 5)", "Access denied"),
        ("access is denied", "Access denied"),
        ("permission denied", "Access denied"),
        ("os error 2)", "File not found"),
        ("not found", "File not found"),
        ("database is locked", "Database locked"),
        (
            "database disk image is malformed",
            "Database integrity error",
        ),
        ("timed out", "Timeout"),
        ("exited before serverready", "Server exited before ready"),
        ("stdout closed", "Startup pipe closed"),
        ("hmac readiness", "Server identity check failed"),
        ("process guard error", "Process launch failed"),
        ("migration", "Database migration"),
        ("backup", "Database backup"),
        ("sqlite", "SQLite"),
        ("panic", "Panic"),
        ("error", "Error"),
        ("warn", "Warning"),
    ] {
        if lower.contains(pattern) {
            return label;
        }
    }
    "[redacted]"
}

pub(crate) fn redacted(summary: &'static str, detail: &str) -> String {
    let mut result = format!("Co-op Code {}\n{summary}\n", env!("CARGO_PKG_VERSION"));
    // The supervisor includes the current generation's stage, exit and bounded
    // ring in the failure. Do not read a different instance's shared log file.
    let (header, tail) = detail
        .split_once("\nServer output:\n")
        .unwrap_or((detail, ""));
    let mut lines = header.lines();
    if let Some(reason) = lines.next() {
        let _ = writeln!(result, "Cause: {}", category(reason));
    }
    if let Some(stage) = lines
        .next()
        .and_then(|s| s.strip_prefix("Last startup stage: "))
    {
        let name = stage.split_whitespace().next().unwrap_or_default();
        let safe = STAGES
            .iter()
            .find(|&&s| s == name)
            .copied()
            .unwrap_or("[redacted]");
        let _ = writeln!(result, "Stage: {safe}");
        if let Some((_, raw)) = stage.split_once(", exit Some(")
            && let Some(code) = raw.strip_suffix("))").and_then(|s| s.parse::<i32>().ok())
        {
            let _ = writeln!(result, "Exit: {code}");
        }
    }
    let recent: Vec<_> = tail.lines().rev().take(32).collect();
    for (index, line) in recent.into_iter().rev().enumerate() {
        let _ = writeln!(result, "{:02}  {}", index + 1, category(line));
    }
    result
}
