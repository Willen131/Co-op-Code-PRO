"""Run the runtime matrix's external protocol peers through normal gateway discovery."""
import os
import re
import shutil
import subprocess

from run import ROOT

SUPPORT = ROOT / "core/crates/coop-server-runtime/tests/provider_matrix_support"


def build_peers(home):
    # Use the same six raw Rust source constants as provider_matrix_support::mock_bins.
    parts = {}
    for path in SUPPORT.glob("mock_bin_*.rs"):
        parts.update(re.findall(r'pub const MOCK_(\w+)_SRC: &str = r##"(.*?)"##;',
                                path.read_text("utf8"), re.DOTALL))
    source = "".join(parts[key] for key in (
        "CORE", "OPENCODE_V2", "OPENCODE_V1", "CURSOR_PI", "MUSE_ACP", "CODEX_CLAUDE_MAIN"))
    # COOP_* is reserved by the host, so give the peer fixture's private variables other names.
    source = source.replace("COOP_FAKE_", "JOURNEY_")

    # Claude receives an extra MCP control handshake when launched by the gateway.
    # Acknowledge it separately and keep all credentials out of the turn trace.
    source = source.replace('let Some(Ok(user)) = lines.next() else { return };', r'''
    let Some(Ok(mut user)) = lines.next() else { return };
    if user.contains("mcp_set_servers") {
        emit(&mut out, r#"{"type":"control_response","response":{"request_id":"mcp","subtype":"success","response":{}}}"#);
        let Some(Ok(message)) = lines.next() else { return };
        user = message;
    }
    ''')
    source = source.replace('fn log_line(entry: &str) {', '''
    fn log_line(entry: &str) {
        assert!(!entry.contains("Bearer ") && !entry.contains("Authorization"));
    ''')
    source = source.replace('if path == "/api/info" {', r'''
            if path.starts_with("/api/session") && body.contains(r#""model":"#) {
                log_line(&format!("model|{body}"));
            }
            if path == "/api/info" {
    ''')
    # Observe model/config negotiation, which precedes the prompt recorded by the runtime matrix.
    source = source.replace('for line in stdin.lock().lines().flatten() {', r'''
    for line in stdin.lock().lines().flatten() {
        if let Some(method) = json_str_field(&line, "method")
            && matches!(method.as_str(), "session/new" | "session/load" | "session/resume") {
            log_line(&format!("open|{method}"));
        }
        if line.contains("session/set_") {
            log_line(&format!("config|{line}"));
        }
    ''')
    source = source.replace('fn main() {', r'''
    fn main() {
        let args: Vec<String> = std::env::args().collect();
        for pair in args.windows(2) {
            if pair[0] == "--settings" && pair[1].contains(r#""ultracode":true"#) {
                log_line("arg|ultracode|true");
            }
            if matches!(pair[0].as_str(), "--model" | "--effort" | "--thinking") {
                log_line(&format!("arg|{}|{}", pair[0], pair[1]));
            }
        }
    ''')
    source = source.replace("fn emit(", "fn write_frame(", 1) + TIMED_ACP
    binary = home / ("peer.exe" if os.name == "nt" else "peer")
    subprocess.run([os.environ.get("RUSTC", "rustc"), "--edition", "2024", "-", "-o", binary],
                   cwd=home, check=True, input=source.encode(), timeout=60,
                   env=dict(os.environ, TMP=str(home), TEMP=str(home), TMPDIR=str(home)))
    for name in ("codex", "claude"):
        shutil.copyfile(binary, home / (name + binary.suffix))
        shutil.copymode(binary, home / (name + binary.suffix))
    return binary


# Give the stream two measurable segments separated by a slower tool. Only the
# first turn measures the window. Keep it on the same model and clear it on switch.
TIMED_ACP = r'''
fn emit(out: &mut io::Stdout, s: &str) {
    if let Ok(models) = std::env::var("JOURNEY_MODELS") {
        let modes = std::env::var("JOURNEY_MODES").map(|m| format!(r#""modes":{m},"#)).unwrap_or_default();
        let frame = s.replace(r#""result":{"sessionId":"#, &format!(r#""result":{{"models":{models},{modes}"sessionId":"#));
        return write_frame(out, &frame);
    }
    if !s.contains(r#""method":"session/update""#) {
        return write_frame(out, s);
    }
    let Some(id) = json_str_field(s, "sessionId") else {
        return write_frame(out, s);
    };
    let delta = format!(r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"{id}","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"delta "}}}}}}}}"#);
    let delay = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
    if s.contains(r#""sessionUpdate":"tool_call""#) {
        write_frame(out, &delta);
        delay(260);
        write_frame(out, &delta);
        write_frame(out, s);
        delay(1200);
        return;
    }
    if s.contains(r#""sessionUpdate":"agent_message_chunk""#) {
        write_frame(out, &delta);
        delay(260);
        write_frame(out, s);
        let first = std::path::PathBuf::from(std::env::var("JOURNEY_SANDBOX_DIR").unwrap()).join("measured");
        let size = if std::fs::File::create_new(first).is_ok() { r#","size":65536"# } else { "" };
        write_frame(out, &format!(r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"{id}","update":{{"sessionUpdate":"usage_update","used":512,"inputTokens":78,"outputTokens":100{size}}}}}}}"#));
        return;
    }
    write_frame(out, s);
}
'''
