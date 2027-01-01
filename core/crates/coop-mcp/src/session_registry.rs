//! MCP session issuance, liveness tracking and token hashing.
use super::*;

#[derive(Debug, Clone)]
pub struct McpSessionRequest {
    pub thread_id: String,
    pub provider_instance_id: String,
    pub browser_tools_available: bool,
    pub capabilities: Option<BTreeSet<McpCapability>>,
    pub subagent: bool,
    pub profile_tier: Option<McpProfileTier>,
    pub prewarmed_groups: Vec<McpExtensionGroup>,
    pub read_only: bool,
}

impl McpSessionRequest {
    pub fn new(thread_id: impl Into<String>, provider_instance_id: impl Into<String>) -> Self {
        Self {
            thread_id: thread_id.into(),
            provider_instance_id: provider_instance_id.into(),
            browser_tools_available: true,
            capabilities: None,
            subagent: false,
            profile_tier: None,
            prewarmed_groups: Vec::new(),
            read_only: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct McpIssuedSession {
    pub raw_token: String,
    pub provider_session_id: String,
    pub endpoint: String,
    pub scope: McpInvocationScope,
}

#[derive(Debug, Clone, Copy)]
struct AliveMark {
    wall_ms: i64,
    monotonic_ms: u64,
}

impl AliveMark {
    fn idle_ms(self, now: AliveMark) -> i128 {
        let wall_delta = i128::from(now.wall_ms) - i128::from(self.wall_ms);
        let mono_delta = i128::from(now.monotonic_ms) - i128::from(self.monotonic_ms);
        wall_delta.max(mono_delta)
    }
}

#[derive(Debug, Clone)]
struct SessionRecord {
    scope: McpInvocationScope,
    last_alive: AliveMark,
    expired: bool,
}

type ClockFn = Arc<dyn Fn() -> (i64, u64) + Send + Sync>;

struct RegistryInner {
    environment_id: String,
    endpoint: String,
    liveness_window_ms: u64,
    clock: ClockFn,
    origin: Instant,
    records: Mutex<HashMap<String, SessionRecord>>,
    availability: std::sync::OnceLock<Box<dyn Fn() -> (bool, bool) + Send + Sync>>,
}

#[derive(Clone)]
pub struct McpSessionRegistry {
    inner: Arc<RegistryInner>,
}

impl McpSessionRegistry {
    pub fn new(environment_id: impl Into<String>, endpoint: impl Into<String>) -> Self {
        let origin = Instant::now();
        let clock: ClockFn = Arc::new(move || {
            let wall_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let mono_ms = origin.elapsed().as_millis() as u64;
            (wall_ms, mono_ms)
        });
        Self::with_clock(
            environment_id,
            endpoint,
            DEFAULT_LIVENESS_WINDOW_MS,
            clock,
        )
    }

    pub fn with_clock(
        environment_id: impl Into<String>,
        endpoint: impl Into<String>,
        liveness_window_ms: u64,
        clock: ClockFn,
    ) -> Self {
        Self {
            inner: Arc::new(RegistryInner {
                environment_id: environment_id.into(),
                endpoint: endpoint.into(),
                liveness_window_ms,
                clock,
                origin: Instant::now(),
                records: Mutex::new(HashMap::new()),
                availability: Default::default(),
            }),
        }
    }

    /// Resolve links and forge availability from the host when issuing a thread token.
    pub fn set_tool_availability(&self, resolve: impl Fn() -> (bool, bool) + Send + Sync + 'static) {
        let _ = self.inner.availability.set(Box::new(resolve));
    }

    pub fn issue(&self, request: McpSessionRequest) -> McpIssuedSession {
        let alive = self.now();
        let mut raw_bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut raw_bytes);
        let raw_token = URL_SAFE_NO_PAD.encode(raw_bytes);
        let token_hash = sha256_hex(&raw_token);
        let mut session_bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut session_bytes);
        let provider_session_id = format!("ps_{}", URL_SAFE_NO_PAD.encode(session_bytes));

        let profile_tier = if request.read_only {
            McpProfileTier::ReadonlyLeaf
        } else {
            request.profile_tier.unwrap_or(McpProfileTier::SmartTiered)
        };
        let mut capabilities = request.capabilities.unwrap_or_else(|| {
            let mut set = BTreeSet::from([
                McpCapability::Orchestration,
                McpCapability::Worktree,
                McpCapability::PullRequests,
                McpCapability::Issues,
            ]);
            if request.browser_tools_available {
                set.insert(McpCapability::Preview);
            }
            set
        });
        if request.read_only {
            capabilities.remove(&McpCapability::Preview);
            capabilities.remove(&McpCapability::Device);
        }
        let (linked_environments, forge_available) =
            self.inner.availability.get().map_or((false, false), |resolve| resolve());
        let scope = McpInvocationScope {
            environment_id: self.inner.environment_id.clone(),
            request_namespace: provider_session_id.clone(),
            thread: Some(McpThreadScope {
                thread_id: request.thread_id,
                provider_session_id: provider_session_id.clone(),
                provider_instance_id: request.provider_instance_id,
                subagent: request.subagent,
                profile_tier,
                prewarmed_groups: if request.read_only {
                    Vec::new()
                } else {
                    request.prewarmed_groups
                },
                read_only: request.read_only,
            }),
            client: None,
            capabilities,
            linked_environments,
            forge_available,
            issued_at_ms: alive.wall_ms.max(0) as u64,
        };
        let mut records = self.inner.records.lock();
        let window = i128::from(self.inner.liveness_window_ms);
        records.retain(|_, rec| !rec.expired && rec.last_alive.idle_ms(alive) <= window);
        records.insert(
            token_hash,
            SessionRecord {
                scope: scope.clone(),
                last_alive: alive,
                expired: false,
            },
        );
        McpIssuedSession {
            raw_token,
            provider_session_id,
            endpoint: self.inner.endpoint.clone(),
            scope,
        }
    }

    pub fn resolve(&self, raw_token: &str) -> Option<McpInvocationScope> {
        if raw_token.is_empty() {
            return None;
        }
        let token_hash = sha256_hex(raw_token);
        let alive = self.now();
        let window = i128::from(self.inner.liveness_window_ms);
        let mut records = self.inner.records.lock();
        let record = records.get_mut(&token_hash)?;
        if record.expired {
            return None;
        }
        if record.last_alive.idle_ms(alive) > window {
            record.expired = true;
            return None;
        }
        record.last_alive = alive;
        Some(record.scope.clone())
    }

    pub fn touch(&self, thread_id: &str) {
        let alive = self.now();
        let window = i128::from(self.inner.liveness_window_ms);
        let mut records = self.inner.records.lock();
        for record in records.values_mut() {
            if record
                .scope
                .thread
                .as_ref()
                .is_some_and(|t| t.thread_id == thread_id)
            {
                if record.expired || record.last_alive.idle_ms(alive) > window {
                    record.expired = true;
                    continue;
                }
                record.last_alive = alive;
            }
        }
    }

    pub fn prune_expired(&self) -> usize {
        let alive = self.now();
        let window = i128::from(self.inner.liveness_window_ms);
        let mut records = self.inner.records.lock();
        let before = records.len();
        records.retain(|_, rec| !rec.expired && rec.last_alive.idle_ms(alive) <= window);
        before.saturating_sub(records.len())
    }

    pub fn liveness_window_ms(&self) -> u64 {
        self.inner.liveness_window_ms
    }

    pub fn revoke_provider_session(&self, provider_session_id: &str) {
        self.inner.records.lock().retain(|_, rec| {
            rec.scope
                .thread
                .as_ref()
                .is_none_or(|t| t.provider_session_id != provider_session_id)
        });
    }

    pub fn revoke_thread(&self, thread_id: &str) {
        self.inner.records.lock().retain(|_, rec| {
            rec.scope
                .thread
                .as_ref()
                .is_none_or(|t| t.thread_id != thread_id)
        });
    }

    pub fn revoke_all(&self) {
        self.inner.records.lock().clear();
    }

    pub fn record_count(&self) -> usize {
        self.inner.records.lock().len()
    }

    pub fn has_stored_raw_token(&self, raw_token: &str) -> bool {
        self.inner.records.lock().contains_key(raw_token)
    }

    pub fn has_stored_hash(&self, raw_token: &str) -> bool {
        self.inner.records.lock().contains_key(&sha256_hex(raw_token))
    }

    pub fn endpoint(&self) -> &str {
        &self.inner.endpoint
    }

    pub fn created_at(&self) -> Instant {
        self.inner.origin
    }

    fn now(&self) -> AliveMark {
        let (wall_ms, monotonic_ms) = (self.inner.clock)();
        AliveMark {
            wall_ms,
            monotonic_ms,
        }
    }
}

pub fn sha256_hex(input: &str) -> String {
    format!("{:x}", Sha256::digest(input.as_bytes()))
}
