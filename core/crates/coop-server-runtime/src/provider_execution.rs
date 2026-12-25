//! Explicit admission of newly committed, authorized text turns to native CLI workers.
mod admit;
pub(crate) mod claude;
mod codex;
mod maintenance;
mod mcp_apps;
mod native;
pub mod programs;
mod recovery;
pub use maintenance::CleanupHook;
pub use mcp_apps::AppSession;
mod compaction;
mod events;
mod rollback;
#[path = "provider_execution/session.rs"]
mod session;
mod steering;
#[cfg(test)]
mod tests;
mod tools;

use crate::{
    CommitCommandResult, EffectExecutionContext, EffectHandler, EffectOutcome, EffectWorkerConfig,
    EffectWorkerPool, EventSink, OutboxStore, RuntimeError, effect_worker::BoxEffectFuture,
};
use coop_context_diet::SubagentReceiptGate;
pub use coop_context_diet::{ExpandCallerScope, ExpandRefInput, OutputDietStore, StoreAndFoldInput};
use coop_orchestrator::OutboxEffectType;
use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::watch;

type Jobs = Arc<Mutex<HashMap<String, Arc<Job>>>>;

struct Job {
    driver: String,
    access: tools::TurnAccess,
    resume: Option<String>,
    router: std::sync::Weak<coop_mcp::McpServerRouter>,
    thread: String,
    run: Value,
    attempt: Value,
    node: Value,
    ordinal: i64,
    text: String,
    raw_text: String,
    context: Option<Value>,
    resolved_attachments: Vec<coop_provider_core::ResolvedAttachment>,
    one_off_selection: Option<Value>,
    needs_recovery_handoff: bool,
    idle_compaction: bool,
    compaction_deadline: Arc<watch::Sender<Option<tokio::time::Instant>>>,
    images: Vec<PathBuf>,
    cwd: String,
    cancel: Arc<watch::Sender<bool>>,
    steering: Arc<steering::Steering>,
    app_session: std::sync::OnceLock<AppSession>,
}

impl Job {
    pub(super) fn effective_selection(&self) -> &Value {
        self.one_off_selection
            .as_ref()
            .unwrap_or(&self.run["modelSelection"])
    }

    pub(super) fn for_recovery(&self, recovered_text: String) -> Self {
        Self {
            driver: self.driver.clone(),
            access: self.access,
            resume: None,
            router: self.router.clone(),
            thread: self.thread.clone(),
            run: self.run.clone(),
            attempt: self.attempt.clone(),
            node: self.node.clone(),
            ordinal: self.ordinal,
            text: recovered_text,
            raw_text: self.raw_text.clone(),
            context: self.context.clone(),
            resolved_attachments: self.resolved_attachments.clone(),
            one_off_selection: self.one_off_selection.clone(),
            needs_recovery_handoff: false,
            idle_compaction: self.idle_compaction,
            compaction_deadline: self.compaction_deadline.clone(),
            images: self.images.clone(),
            cwd: self.cwd.clone(),
            cancel: self.cancel.clone(),
            steering: self.steering.clone(),
            app_session: Default::default(),
        }
    }
}

pub use session::{can_resume_latest, can_resume_latest_for};
use session::error;
pub struct ProviderExecution {
    programs: Arc<RwLock<programs::Programs>>,
    meta: Arc<RwLock<HashMap<String, programs::ProgramMeta>>>,
    cleanup_hook: Arc<Mutex<Option<CleanupHook>>>,
    has_codex: bool,
    has_claude: bool,
    rollbacks: rollback::Pending,
    router: std::sync::Weak<coop_mcp::McpServerRouter>,
    pool: Arc<EffectWorkerPool>,
    jobs: Jobs,
    sink: EventSink,
    first_sequence: i64,
}

impl Drop for ProviderExecution {
    fn drop(&mut self) {
        self.pool.request_shutdown();
    }
}

impl ProviderExecution {
    pub fn has_codex(&self) -> bool {
        self.has_codex
    }
    pub fn is_codex_instance(&self, instance: &str) -> bool {
        if instance == "codex" {
            self.has_codex
        } else {
            self.programs
                .read()
                .get(instance)
                .is_some_and(|p| p.driver == "codex")
        }
    }
    pub fn supports_delegation(&self, instance: &str, options: &Value) -> bool {
        match instance {
            "codex" => self.has_codex && codex::supported_options(options),
            "claudeAgent" => self.has_claude && claude::options(options).is_ok(),
            _ => self.programs.read().get(instance).is_some_and(|p| match p.driver {
                "codex" => codex::supported_options(options),
                "claudeAgent" => claude::options(options).is_ok(),
                driver => native::supports_options(driver, options),
            }),
        }
    }
    pub fn with_mcp(mut self, router: &Arc<coop_mcp::McpServerRouter>) -> Self {
        self.router = Arc::downgrade(router);
        self
    }
    pub fn with_cleanup_hook(self, hook: CleanupHook) -> Self {
        *self.cleanup_hook.lock() = Some(hook);
        self
    }
    pub fn refresh_programs(&self, programs: programs::Programs) {
        self.refresh_programs_with_meta(programs, HashMap::new());
    }
    pub fn refresh_programs_with_meta(
        &self,
        programs: programs::Programs,
        meta: HashMap<String, programs::ProgramMeta>,
    ) {
        let drivers = programs
            .iter()
            .map(|(id, p)| (id.clone(), p.driver))
            .collect::<HashMap<_, _>>();
        self.sink.set_instance_drivers(drivers);
        *self.programs.write() = programs;
        *self.meta.write() = meta;
    }
    pub fn refresh_from_settings(
        &self,
        settings: &Value,
        secrets: Option<&crate::ServerSecretStore>,
        home_dir: Option<&Path>,
    ) {
        let (programs, meta) = programs::discover_with_meta(settings, secrets, home_dir);
        self.refresh_programs_with_meta(programs, meta);
    }

    /// Start once per environment inside Tokio. Supply the server's trusted native binary,
    /// never a path or shell command from a client.
    pub fn start(sink: EventSink, executable: PathBuf) -> Result<Self, RuntimeError> {
        Self::start_with_claude(sink, Some(executable), None, Default::default())
    }

    pub fn start_with_claude(
        sink: EventSink,
        codex: Option<PathBuf>,
        claude: Option<PathBuf>,
        tasks: crate::claude_tasks::ClaudeTasks,
    ) -> Result<Self, RuntimeError> {
        Self::start_with_profiles(sink, codex, claude, tasks, None)
    }

    pub fn start_with_profiles(
        sink: EventSink,
        codex: Option<PathBuf>,
        claude: Option<PathBuf>,
        tasks: crate::claude_tasks::ClaudeTasks,
        codex_home: Option<PathBuf>,
    ) -> Result<Self, RuntimeError> {
        Self::start_configured(sink, codex, claude, tasks, codex_home, Default::default())
    }

    pub fn start_configured(
        sink: EventSink,
        codex: Option<PathBuf>,
        claude: Option<PathBuf>,
        tasks: crate::claude_tasks::ClaudeTasks,
        codex_home: Option<PathBuf>,
        programs: programs::Programs,
    ) -> Result<Self, RuntimeError> {
        if codex_home.as_ref().is_some_and(|home| codex.is_none() || !home.is_absolute() || !home.is_dir()) {
            return Err(error("invalid managed Codex profile"));
        }
        for (binary, name) in [(&codex, "codex"), (&claude, "claude")] {
            let Some(path) = binary else { continue };
            let valid_name = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                if cfg!(windows) {
                    ["exe", "cmd", "bat"]
                        .iter()
                        .any(|ext| n.eq_ignore_ascii_case(&format!("{name}.{ext}")))
                } else {
                    n.eq_ignore_ascii_case(name)
                }
            });
            if !path.is_absolute() || !path.is_file() || !valid_name {
                return Err(error(format!("expected an absolute native {name} executable")));
            }
        }
        let service = Self::configured(sink, codex, claude, tasks, codex_home, programs)?;
        service.pool.start();
        Ok(service)
    }

    pub fn start_configured_with_meta(
        sink: EventSink,
        codex: Option<PathBuf>,
        claude: Option<PathBuf>,
        tasks: crate::claude_tasks::ClaudeTasks,
        codex_home: Option<PathBuf>,
        programs: programs::Programs,
        meta: HashMap<String, programs::ProgramMeta>,
    ) -> Result<Self, RuntimeError> {
        let service = Self::start_configured(sink, codex, claude, tasks, codex_home, programs)?;
        *service.meta.write() = meta;
        Ok(service)
    }

    #[cfg(test)]
    fn new(sink: EventSink, executable: PathBuf) -> Result<Self, RuntimeError> {
        Self::configured(sink, Some(executable), None, Default::default(), None, Default::default())
    }

    fn configured(
        sink: EventSink,
        executable: Option<PathBuf>,
        claude: Option<PathBuf>,
        tasks: crate::claude_tasks::ClaudeTasks,
        codex_home: Option<PathBuf>,
        programs: programs::Programs,
    ) -> Result<Self, RuntimeError> {
        let drivers = programs
            .iter()
            .map(|(id, p)| (id.clone(), p.driver))
            .collect::<HashMap<_, _>>();
        sink.set_instance_drivers(drivers);
        let programs = Arc::new(RwLock::new(programs));
        let meta = Arc::new(RwLock::new(HashMap::new()));
        let cleanup_hook = Arc::new(Mutex::new(None));
        let has_codex = executable.is_some();
        let has_claude = claude.is_some();
        let first_sequence = sink
            .kernel()
            .read(|db| Ok(db.query_row(crate::event_sink_sql::NEXT_EVENT_SEQUENCE, [], |r| r.get(0))?))
            .map_err(error)?;
        let jobs = Jobs::default();
        let admitted = jobs.clone();
        let rollbacks = rollback::Pending::default();
        let pending = rollbacks.clone();
        let store = OutboxStore::new(sink.kernel().clone()).scoped(Arc::new(move |row| {
            if maintenance::is_maintenance_effect(row.effect_type) {
                return true;
            }
            if row.effect_type == OutboxEffectType::ProviderThreadRollback {
                return row.attempt_count == 0 && pending.lock().contains(&row.effect_id);
            }
            row.effect_type == OutboxEffectType::ProviderTurnStart
                && row.attempt_count == 0
                && admitted.lock().get(&row.effect_id).is_some_and(|j| j.thread == row.thread_id)
        }));
        let handler = Handler {
            programs: programs.clone(),
            meta: meta.clone(),
            cleanup_hook: cleanup_hook.clone(),
            codex_home,
            claude,
            tasks,
            rollbacks: rollbacks.clone(),
            jobs: jobs.clone(),
            sink: sink.clone(),
            executable,
        };
        let pool = Arc::new(EffectWorkerPool::new(
            Arc::new(store),
            Arc::new(SubagentReceiptGate::default()),
            Arc::new(handler),
            EffectWorkerConfig {
                worker_prefix: format!("provider-{:032x}", rand::random::<u128>()),
                ..Default::default()
            },
        ));
        let weak_pool = Arc::downgrade(&pool);
        let cancel_jobs = Arc::clone(&jobs);
        sink.set_outbox_hook(Arc::new(move |enqueued, cancelled| {
            if !cancelled.is_empty() {
                let guard = cancel_jobs.lock();
                for id in cancelled {
                    if let Some(job) = guard.get(id) {
                        job.cancel.send_replace(true);
                    }
                }
            }
            if let Some(pool) = weak_pool.upgrade() {
                if !cancelled.is_empty() {
                    pool.signal_cancellations(cancelled);
                }
                if enqueued > 0 {
                    pool.notify_available_count(enqueued);
                }
            }
        }));
        Ok(Self {
            programs,
            meta,
            cleanup_hook,
            has_codex,
            has_claude,
            router: Default::default(),
            rollbacks,
            pool,
            jobs,
            sink,
            first_sequence,
        })
    }

    /// Call only for a live, authorized dispatch with a server-resolved project root.
    /// Receipt replays cannot authorize execution.
    pub fn submit(&self, commit: &CommitCommandResult, cwd: &Path) -> Result<(), RuntimeError> {
        self.submit_with_images(commit, cwd, vec![])
    }

    pub fn submit_with_images(
        &self,
        commit: &CommitCommandResult,
        cwd: &Path,
        images: Vec<PathBuf>,
    ) -> Result<(), RuntimeError> {
        admit::submit_with_images(self, commit, cwd, images)
    }

    /// For an authorized stop request. The worker publishes the terminal event after reaping Codex.
    pub fn interrupt(&self, thread: &str, run: &str) -> bool {
        let jobs = self.jobs.lock();
        if let Some(job) = jobs.values().find(|j| j.thread == thread && j.run["id"] == run) {
            job.cancel.send_replace(true);
            return true;
        }
        false
    }

    /// Forward EventSink's durable cancellation IDs, including pre-claim cancellations.
    pub fn signal_cancellations(&self, ids: &[String]) {
        for id in ids {
            if let Some(job) = self.jobs.lock().remove(id) {
                job.cancel.send_replace(true);
            }
        }
        self.pool.signal_cancellations(ids);
    }
    pub async fn drain(&self) -> Result<(), RuntimeError> {
        self.pool.drain().await
    }
    pub async fn shutdown(&self) {
        self.pool.shutdown().await;
    }
}

struct Handler {
    programs: Arc<RwLock<programs::Programs>>,
    meta: Arc<RwLock<HashMap<String, programs::ProgramMeta>>>,
    cleanup_hook: Arc<Mutex<Option<CleanupHook>>>,
    codex_home: Option<PathBuf>,
    claude: Option<PathBuf>,
    tasks: crate::claude_tasks::ClaudeTasks,
    rollbacks: rollback::Pending,
    jobs: Jobs,
    sink: EventSink,
    executable: Option<PathBuf>,
}

impl EffectHandler for Handler {
    fn execute<'a>(&'a self, ctx: EffectExecutionContext) -> BoxEffectFuture<'a> {
        Box::pin(async move {
            let id = &ctx.effect.effect_id;
            if maintenance::is_maintenance_effect(ctx.effect.effect_type) {
                return maintenance::execute(self, &ctx).await;
            }
            if ctx.effect.effect_type == OutboxEffectType::ProviderThreadRollback
                && self.rollbacks.lock().remove(id)
            {
                return rollback::execute(self, &ctx).await;
            }
            let run_id = ctx.effect.payload["runId"].as_str().map(str::to_owned);
            let job = match self.jobs.lock().get(id).cloned() {
                Some(job) => job,
                None => {
                    if let Some(rid) = &run_id {
                        recovery::report_start_failed(
                            &self.sink,
                            &ctx.effect.thread_id,
                            rid,
                            "Provider dispatch was withdrawn before execution",
                        );
                    }
                    return Err(error("withdrawn dispatch"));
                }
            };
            let result = self.run(&ctx, &job).await;
            self.jobs.lock().remove(id);
            if let Err(err) = &result
                && let Some(rid) = job.run["id"].as_str().or(run_id.as_deref())
            {
                recovery::report_start_failed(&self.sink, &job.thread, rid, &err.to_string());
            }
            result
        })
    }
}

impl Handler {
    async fn run(&self, ctx: &EffectExecutionContext, job: &Job) -> Result<EffectOutcome, RuntimeError> {
        ctx.heartbeat()?;
        if ctx.effect.payload["runId"] != job.run["id"]
            || ctx.effect.payload["messageId"] != job.run["userMessageId"]
            || tools::TurnAccess::load(
                &self.sink,
                &job.thread,
                job.run["id"].as_str().ok_or_else(|| error("missing run id"))?,
                job.run["providerInstanceId"]
                    .as_str()
                    .ok_or_else(|| error("missing provider"))?,
                job.one_off_selection.is_some(),
            )? != job.access
        {
            return Err(error("outbox identity changed"));
        }
        recovery::execute_with_recovery(self, ctx, job).await
    }
}
