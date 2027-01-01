use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use coop_mcp::{COOP_LINK_EXPIRES_AT_HEADER, COOP_MODE_LIMIT_HEADER};
use coop_primitives::{InteractionMode, RuntimeMode};
use coop_server_runtime::{
    COOP_PEER_HOP_HEADER, FOLLOW_INITIAL_BACKOFF_MS, ModeLimitCeiling, OnePasswordSecretInjector,
    OpCommandOutput, OpCommandRunner, PeerHttpResponse, PeerHttpTransport, PeerLinks,
    RemoteDelegation, RemoteDelegationRequest, RemoteDelegationTransport, RemoteFinalError,
    RemoteFollowOutcome, RemoteWaitError, RemoteWaitResult, RuntimeError,
    SERVER_SIGNING_KEY_BYTES, ServerSecretStore, clamp_mode_limit, is_op_reference,
    peer_http::BoxHttpFuture, peer_remote::BoxWaitFuture, secrets::BoxOpFuture,
    validate_peer_origin,
};
use coop_sqlite::SqliteKernel;
use parking_lot::Mutex;
use serde_json::json;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Result<Self, Box<dyn std::error::Error>> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!(
                "ps-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct MockPeerHttp {
    seen_mcp_headers: Mutex<Vec<BTreeMap<String, String>>>,
    renew_expires_at: Option<i64>,
}

impl PeerHttpTransport for MockPeerHttp {
    fn get<'a>(
        &'a self,
        url: &'a str,
        _headers: &'a BTreeMap<String, String>,
        _timeout: Duration,
    ) -> BoxHttpFuture<'a> {
        Box::pin(async move {
            if url.ends_with("/.well-known/coop/environment") {
                let body = serde_json::to_vec(&json!({
                    "environmentId": "env-remote-1",
                    "label": "Mac Studio",
                    "capabilities": { "mcpModeLimitHeader": true, "linkFence": true }
                }))
                .map_err(|e| RuntimeError::PeerLink { reason: e.to_string() })?;
                return Ok(PeerHttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body,
                });
            }
            Ok(PeerHttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: Vec::new(),
            })
        })
    }

    fn post_json<'a>(
        &'a self,
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        _body: &'a [u8],
        _timeout: Duration,
    ) -> BoxHttpFuture<'a> {
        Box::pin(async move {
            if url.ends_with("/oauth/mcp/register") {
                let body = serde_json::to_vec(&json!({ "client_id": "cid-1" }))
                    .map_err(|e| RuntimeError::PeerLink { reason: e.to_string() })?;
                return Ok(PeerHttpResponse { status: 201, headers: BTreeMap::new(), body });
            }
            if url.ends_with("/oauth/mcp/decision") {
                let body = serde_json::to_vec(&json!({
                    "redirectTo": "http://127.0.0.1/coop-peer-link?code=auth-code-99&state=ok"
                }))
                .map_err(|e| RuntimeError::PeerLink { reason: e.to_string() })?;
                return Ok(PeerHttpResponse { status: 200, headers: BTreeMap::new(), body });
            }
            if url.ends_with("/oauth/mcp/token") {
                let body = serde_json::to_vec(&json!({
                    "access_token": "plk-token-abc",
                    "token_type": "Bearer",
                    "expires_in": 3600
                }))
                .map_err(|e| RuntimeError::PeerLink { reason: e.to_string() })?;
                return Ok(PeerHttpResponse { status: 200, headers: BTreeMap::new(), body });
            }
            if url.ends_with("/mcp") {
                self.seen_mcp_headers.lock().push(headers.clone());
                let mut resp_headers = BTreeMap::new();
                if let Some(renew) = self.renew_expires_at {
                    resp_headers.insert(COOP_LINK_EXPIRES_AT_HEADER.to_owned(), renew.to_string());
                }
                return Ok(PeerHttpResponse {
                    status: 200,
                    headers: resp_headers,
                    body: br#"{"jsonrpc":"2.0","id":1,"result":{}}"#.to_vec(),
                });
            }
            Ok(PeerHttpResponse { status: 404, headers: BTreeMap::new(), body: Vec::new() })
        })
    }
}

#[tokio::test]
async fn peer_links_headless_oauth_hop_fence_mode_clamp_and_rolling_renewal()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(validate_peer_origin("http://127.0.0.1:4321/some/path?x=1")?, "http://127.0.0.1:4321");
    assert_eq!(validate_peer_origin("http://[::1]:4321/mcp#frag")?, "http://[::1]:4321");
    assert!(validate_peer_origin("http://127.0.0.2:8080").is_ok());
    assert!(validate_peer_origin("http://127.evil.example").is_err());
    assert!(validate_peer_origin("http://127.0.0.1.attacker.tld").is_err());
    assert!(validate_peer_origin("http://box.tailnet.ts.net").is_ok());
    assert_eq!(validate_peer_origin("https://peer.example.com/a/b")?, "https://peer.example.com");
    assert!(validate_peer_origin("http://peer.example.com").is_err());

    let dir = TempDir::new("peer")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let secrets = Arc::new(ServerSecretStore::new(dir.0.join("secrets"))?);
    let transport = Arc::new(MockPeerHttp {
        seen_mcp_headers: Mutex::new(Vec::new()),
        renew_expires_at: Some(99_999_999_000),
    });
    let links = PeerLinks::new(transport.clone(), Arc::clone(&secrets), Some(kernel));

    let link_ceiling = ModeLimitCeiling {
        runtime_mode: RuntimeMode::AutoAcceptEdits,
        interaction_mode: InteractionMode::Default,
    };
    let rec = links
        .link_peer_headless("http://box.tailnet.ts.net", "PAIR-1234", link_ceiling, 10_000)
        .await?;
    assert_eq!(rec.environment_id, "env-remote-1");
    assert!(rec.fenced);
    assert!(secrets.get(&rec.secret_name)?.is_some());

    // Anti-chaining Coop-Peer-Hop fence rejects inbound peer-linked / hop>0 callers.
    let chained = links
        .call_peer_mcp(
            "env-remote-1",
            1,
            false,
            ModeLimitCeiling {
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
            },
            None,
            None,
            b"{}",
            15_000,
        )
        .await;
    assert!(matches!(
        chained,
        Err(RuntimeError::PeerLinkChainingDenied { inbound_hop: 1 })
    ));

    // Normal outbound call clamps Coop-Mode-Limit and applies rolling renewal from Coop-Link-Expires-At.
    let caller_ceiling = ModeLimitCeiling {
        runtime_mode: RuntimeMode::Auto,
        interaction_mode: InteractionMode::Plan,
    };
    assert_eq!(
        clamp_mode_limit(
            ModeLimitCeiling {
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
            },
            link_ceiling,
            Some(caller_ceiling)
        )
        .to_header_value(),
        "auto-accept-edits/plan"
    );
    let resp = links
        .call_peer_mcp(
            "env-remote-1",
            0,
            false,
            ModeLimitCeiling {
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
            },
            Some(caller_ceiling),
            Some("env-local/thr-1/demo"),
            b"{}",
            15_000,
        )
        .await?;
    assert_eq!(resp.status, 200);
    let seen = transport.seen_mcp_headers.lock();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].get(COOP_PEER_HOP_HEADER).map(String::as_str), Some("1"));
    assert_eq!(
        seen[0].get(COOP_MODE_LIMIT_HEADER).map(String::as_str),
        Some("auto-accept-edits/plan")
    );
    let renewed = links.get_link("env-remote-1").ok_or("missing peer link")?;
    assert_eq!(renewed.expires_at_ms, 99_999_999_000);
    Ok(())
}

struct MockRemoteTransport {
    responses: Mutex<VecDeque<Result<RemoteWaitResult, RemoteWaitError>>>,
}

impl RemoteDelegationTransport for MockRemoteTransport {
    fn wait_thread<'a>(&'a self, _env: &'a str, _tid: &'a str) -> BoxWaitFuture<'a> {
        let next = self
            .responses
            .lock()
            .pop_front()
            .unwrap_or(Err(RemoteWaitError::Final(RemoteFinalError::ThreadNotFound)));
        Box::pin(async move { next })
    }
}

#[tokio::test]
async fn remote_delegation_validates_and_reconnects_with_exponential_backoff()
-> Result<(), Box<dyn std::error::Error>> {
    let bad_req = RemoteDelegationRequest {
        local_task_id: String::from("t1"),
        environment_id: String::from("env-1"),
        isolation: String::from("worktree"),
        approval_delegation: String::from("parent"),
        client_request_id: String::from("req-1"),
    };
    assert!(RemoteDelegation::validate_request(&bad_req, "ns").is_err());

    let ok_req = RemoteDelegationRequest {
        isolation: String::from("shared"),
        ..bad_req
    };
    let validated = RemoteDelegation::validate_request(&ok_req, "ns")?;
    assert_eq!(validated.approval_delegation, "user");
    assert!(validated.forwarded_client_request_id.starts_with("fwd:"));

    // 2 transient disconnects (2s, 4s) -> StillRunning resets backoff -> 1 transient (2s) -> Completed.
    let transport = Arc::new(MockRemoteTransport {
        responses: Mutex::new(VecDeque::from([
            Err(RemoteWaitError::Transient(String::from("net1"))),
            Err(RemoteWaitError::Transient(String::from("net2"))),
            Ok(RemoteWaitResult::StillRunning),
            Err(RemoteWaitError::Transient(String::from("net3"))),
            Ok(RemoteWaitResult::Completed {
                summary: String::from("all green"),
            }),
        ])),
    });
    let remote = RemoteDelegation::new(transport);
    let mut sleeps = Vec::new();
    let outcome = remote
        .follow_until_settled("env-1", "r-thr-1", |d| {
            sleeps.push(d.as_millis() as u64);
            Box::pin(async {})
        })
        .await;
    assert_eq!(
        outcome,
        RemoteFollowOutcome::Completed {
            summary: String::from("all green")
        }
    );
    assert_eq!(
        sleeps,
        vec![
            FOLLOW_INITIAL_BACKOFF_MS,
            FOLLOW_INITIAL_BACKOFF_MS * 2,
            FOLLOW_INITIAL_BACKOFF_MS
        ]
    );
    Ok(())
}

struct MockOpRunner {
    fail_inject: bool,
    calls: Mutex<Vec<Vec<String>>>,
}

impl OpCommandRunner for MockOpRunner {
    fn run<'a>(&'a self, args: &'a [String], _timeout: Duration) -> BoxOpFuture<'a> {
        let args_owned = args.to_vec();
        self.calls.lock().push(args_owned.clone());
        let fail_inject = self.fail_inject;
        Box::pin(async move {
            assert_eq!(args_owned.first().map(String::as_str), Some("--cache=false"));
            if args_owned.get(1).map(String::as_str) == Some("inject") {
                if fail_inject {
                    return Ok(OpCommandOutput {
                        exit_code: 1,
                        stdout: String::new(),
                        stderr: String::from("inject unsupported"),
                    });
                }
                let path = args_owned.last().ok_or_else(|| RuntimeError::Secret {
                    reason: String::from("missing template path"),
                })?;
                let tpl = std::fs::read_to_string(path).map_err(|e| RuntimeError::Secret {
                    reason: e.to_string(),
                })?;
                let resolved = tpl
                    .replace("{{ op://Vault/ItemA/token }}", "val-A")
                    .replace("{{ op://Vault/ItemB/token }}", "val-B");
                return Ok(OpCommandOutput {
                    exit_code: 0,
                    stdout: resolved,
                    stderr: String::new(),
                });
            }
            if args_owned.get(1).map(String::as_str) == Some("read") {
                let reference = args_owned.last().map(String::as_str).unwrap_or("");
                let val = if reference.contains("ItemA") {
                    "val-A"
                } else {
                    "val-B"
                };
                return Ok(OpCommandOutput {
                    exit_code: 0,
                    stdout: val.to_owned(),
                    stderr: String::new(),
                });
            }
            Ok(OpCommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::from("unknown op subcommand"),
            })
        })
    }
}

#[cfg(unix)]
#[test]
fn published_secrets_are_private_on_create_and_replacement()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let path = std::env::temp_dir().join(format!(
        "coop-secret-mode-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir(&path)?;
    let dir = TempDir(path);
    let store = ServerSecretStore::new(&dir.0)?;
    store.create("profile", b"first")?;
    let path = store.secret_path("profile")?;
    let original = std::fs::File::open(&path)?;
    assert_eq!(original.metadata()?.permissions().mode() & 0o777, 0o600);
    store.set("profile", b"updated")?;
    let current = std::fs::metadata(&path)?;
    assert_ne!(original.metadata()?.ino(), current.ino());
    assert_eq!(current.permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read(path)?, b"updated");
    assert_eq!(std::fs::read_dir(&dir.0)?.count(), 1);
    Ok(())
}

#[tokio::test]
async fn server_secret_store_and_onepassword_batch_injector()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("sec")?;
    let store = ServerSecretStore::new(dir.0.join("secrets"))?;

    // Reject path traversal / bad names.
    assert!(store.set("../escape", b"bad").is_err());
    assert!(store.set("..", b"bad").is_err());

    // Exclusive create via hard_link fails on duplicate without overwriting.
    store.create("dpop-replay-1", b"nonce-a")?;
    assert!(matches!(
        store.create("dpop-replay-1", b"nonce-b"),
        Err(RuntimeError::SecretAlreadyExists { .. })
    ));
    let got = store.get("dpop-replay-1")?.ok_or("missing replay secret")?;
    assert_eq!(got.expose_secret(), b"nonce-a");

    // Atomic set replaces existing value cleanly.
    store.set("dpop-replay-1", b"nonce-b")?;
    let replaced = store.get("dpop-replay-1")?.ok_or("missing replaced secret")?;
    assert_eq!(replaced.expose_secret(), b"nonce-b");

    // Bootstrap 32-byte server-signing-key.bin and repair legacy 0-byte file.
    let key1 = store.bootstrap_signing_key()?;
    assert_eq!(key1.len(), SERVER_SIGNING_KEY_BYTES);
    let key2 = store.bootstrap_signing_key()?;
    assert_eq!(key1, key2);
    store.set("zero-legacy", b"")?;
    let repaired = store.get_or_create_random("zero-legacy", 16)?;
    assert_eq!(repaired.len(), 16);

    // 1Password batch inject uses single `op --cache=false inject` call & cleans up template file.
    assert!(is_op_reference("op://Vault/ItemA/token"));
    assert!(!is_op_reference("https://example.com"));
    let op_dir = dir.0.join("op-tmp");
    let runner_ok = Arc::new(MockOpRunner {
        fail_inject: false,
        calls: Mutex::new(Vec::new()),
    });
    let injector = OnePasswordSecretInjector::with_runner(
        runner_ok.clone(),
        &op_dir,
        Some(String::from("my.1password.com")),
        Duration::from_secs(45),
    );
    let refs = vec![
        String::from("op://Vault/ItemA/token"),
        String::from("op://Vault/ItemB/token"),
    ];
    let batch = injector.resolve_batch(&refs).await?;
    assert_eq!(runner_ok.calls.lock().len(), 1);
    assert_eq!(batch.get(&refs[0]).map(|s| s.expose_secret()), Some(b"val-A".as_slice()));
    assert_eq!(batch.get(&refs[1]).map(|s| s.expose_secret()), Some(b"val-B".as_slice()));
    assert_eq!(std::fs::read_dir(&op_dir)?.count(), 0);

    // Fallback to sequential `op --cache=false read --no-newline` when inject fails.
    let runner_fb = Arc::new(MockOpRunner {
        fail_inject: true,
        calls: Mutex::new(Vec::new()),
    });
    let injector_fb = OnePasswordSecretInjector::with_runner(
        runner_fb.clone(),
        &op_dir,
        None,
        Duration::from_secs(45),
    );
    let fb = injector_fb.resolve_batch(&refs).await?;
    assert_eq!(runner_fb.calls.lock().len(), 3); // 1 inject + 2 read
    assert_eq!(fb.get(&refs[0]).map(|s| s.expose_secret()), Some(b"val-A".as_slice()));
    assert_eq!(fb.get(&refs[1]).map(|s| s.expose_secret()), Some(b"val-B".as_slice()));
    Ok(())
}
