//! Explicit admission of newly committed, authorized text turns to native CLI workers.
mod admit;
mod budget;
pub mod cargo_slots;
pub(crate) mod checkpoint;
pub(crate) mod claude;
mod codex;
mod driver_options;
mod maintenance;
mod parent_wake;
mod plan_context;
mod pressure;
mod launches;
#[cfg(windows)]
mod standby;
mod mcp_apps;
pub(crate) mod native;
pub mod programs;
mod recovery;
pub use driver_options::{
    driver_option_schema, driver_options_schema, validate_driver_option, validate_driver_options,
};

pub fn base_process_environment() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    native::sanitized_process_env(&[], &[])
}
pub use maintenance::CleanupHook;
pub use mcp_apps::AppSession;
mod compaction;
mod watchdog;
mod events;
mod exec_error;
mod rollback;
#[path = "provider_execution/session.rs"]
mod session;
mod steering;
#[cfg(test)]
mod steering_tests;
#[cfg(test)]
mod handoff_recovery_tests;
#[cfg(test)]
mod execution_tests;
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

type Jobs = Arc<steering::JobRegistry>;

struct Job {
    launch: Arc<launches::Ticket>,
    scope: std::sync::OnceLock<String>,
    dispatch: parent_wake::Dispatch,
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
    base_prompt: String,
    raw_text: String,
    context: Option<Value>,
    resolved_attachments: Vec<coop_provider_core::ResolvedAttachment>,
    one_off_selection: Option<Value>,
    needs_recovery_handoff: bool,
    idle_compaction: bool,
    watchdog: watchdog::Watchdog,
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
            launch: self.launch.clone(),
            scope: self.scope.clone(),
            dispatch: self.dispatch.clone(),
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
            base_prompt: self.base_prompt.clone(),
            raw_text: self.raw_text.clone(),
            context: self.context.clone(),
            resolved_attachments: self.resolved_attachments.clone(),
            one_off_selection: self.one_off_selection.clone(),
            needs_recovery_handoff: false,
            idle_compaction: self.idle_compaction,
            watchdog: self.watchdog.clone(),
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
    owns_pool: bool,
    programs: Arc<RwLock<programs::Programs>>,
    meta: Arc<RwLock<HashMap<String, programs::ProgramMeta>>>,
    cleanup_hook: Arc<Mutex<Option<CleanupHook>>>,
    startup: Arc<programs::StartupBinaries>,
    rollbacks: rollback::Pending,
    router: std::sync::Weak<coop_mcp::McpServerRouter>,
    pool: Arc<EffectWorkerPool>,
    launches: Arc<launches::Coordinator>,
    jobs: Jobs,
    sink: EventSink,
    first_sequence: i64,
}

impl Drop for ProviderExecution {
    fn drop(&mut self) {
        if self.owns_pool {
            self.launches.stop();
            self.pool.request_shutdown();
        }
    }
}

impl ProviderExecution {
    pub fn has_codex(&self) -> bool {
        self.is_codex_instance("codex")
    }
    pub fn is_codex_instance(&self, instance: &str) -> bool {
        self.configured_driver(instance) == Some("codex")
    }
    fn configured_driver(&self, instance: &str) -> Option<&'static str> {
        self.programs.read().get(instance).map(|p| p.driver)
    }
    pub fn supports_delegation(&self, instance: &str, options: &Value) -> bool {
        match self.configured_driver(instance) {
            Some("codex") => codex::supported_options(options),
            Some(driver) => native::supports_options(driver, options),
            None => false,
        }
    }
    pub fn validate_delegation(&self, instance: &str, options: &Value) -> Result<&'static str, String> {
        let driver = self.configured_driver(instance).ok_or_else(|| {
            format!("provider instance `{}` is unavailable or not configured", driver_options::diagnostic_id(instance))
        })?;
        validate_driver_options(driver, options)?;
        Ok(driver)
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
        mut programs: programs::Programs,
        meta: HashMap<String, programs::ProgramMeta>,
    ) {
        self.startup.apply_to(&mut programs);
        self.replace_programs(programs, meta);
    }
    fn replace_programs(&self, programs: programs::Programs, meta: HashMap<String, programs::ProgramMeta>) {
        let drivers = programs
            .iter()
            .map(|(id, p)| (id.clone(), p.driver))
            .collect::<HashMap<_, _>>();
        // Keep the same lock order as Handler::program_snapshot. Never publish a new
        // executable with another generation's profile, URL or credentials.
        let mut active = self.programs.write();
        let mut profiles = self.meta.write();
        self.sink.set_instance_drivers(drivers);
        *active = programs;
        *profiles = meta;
    }
    pub fn refresh_from_settings(
        &self,
        settings: &Value,
        secrets: Option<&crate::ServerSecretStore>,
        home_dir: Option<&Path>,
    ) {
        self.refresh_with_managed_codex(settings, secrets, home_dir, None);
    }

    pub fn refresh_with_managed_codex(
        &self,
        settings: &Value,
        secrets: Option<&crate::ServerSecretStore>,
        home_dir: Option<&Path>,
        managed: Option<(PathBuf, PathBuf)>,
    ) {
        let managed = managed.into_iter().map(|pair| ("codex".to_owned(), pair)).collect();
        self.refresh_with_profiles(settings, secrets, home_dir, &managed);
    }

    /// Take before reading or changing live settings and hold until the discovered
    /// programs have been published. Running turns never wait on discovery I/O.
    pub fn settings_refresh_guard(&self) -> parking_lot::MutexGuard<'_, ()> {
        self.startup.settings_gate.lock()
    }

    pub fn refresh_with_profiles(
        &self,
        settings: &Value,
        secrets: Option<&crate::ServerSecretStore>,
        home_dir: Option<&Path>,
        managed: &programs::ManagedCodexRuntimes,
    ) {
        #[cfg(windows)]
        self.launches.power.configure(settings);
        let (programs, meta) = self.startup.discover(settings, secrets, home_dir, managed);
        self.replace_programs(programs, meta);
    }

    pub fn start_discovered(
        sink: EventSink,
        tasks: crate::claude_tasks::ClaudeTasks,
        settings: &Value,
        secrets: &crate::ServerSecretStore,
        home_dir: &Path,
        managed: &programs::ManagedCodexRuntimes,
    ) -> Result<Self, RuntimeError> {
        let startup = programs::StartupBinaries {
            codex: std::env::var_os("COOP_CODE_CODEX_BIN").map(PathBuf::from),
            claude: std::env::var_os("COOP_CODE_CLAUDE_BIN").map(PathBuf::from),
            ..Default::default()
        };
        startup.validate()?;
        let (programs, meta) = startup.discover(settings, Some(secrets), Some(home_dir), managed);
        let mut service = Self::configured(sink, None, None, tasks, None, programs)?;
        service.startup = Arc::new(startup);
        *service.meta.write() = meta;
        #[cfg(windows)]
        service.launches.power.configure(settings);
        service.start_workers();
        Ok(service)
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
        Self::start_configured_with_meta(sink, codex, claude, tasks, codex_home, programs, HashMap::new())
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
        if codex_home.as_ref().is_some_and(|home| codex.is_none() || !home.is_absolute() || !home.is_dir()) {
            return Err(error("invalid managed Codex profile"));
        }
        let startup = programs::StartupBinaries { codex, claude, ..Default::default() };
        startup.validate()?;
        let programs::StartupBinaries { codex, claude, .. } = startup;
        let service = Self::configured(sink, codex, claude, tasks, codex_home, programs)?;
        *service.meta.write() = meta;
        service.start_workers();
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
        mut programs: programs::Programs,
    ) -> Result<Self, RuntimeError> {
        let startup = Arc::new(programs::StartupBinaries {
            codex: executable.clone(),
            claude: claude.clone(),
            ..Default::default()
        });
        startup.apply_to(&mut programs);
        let drivers = programs
            .iter()
            .map(|(id, p)| (id.clone(), p.driver))
            .collect::<HashMap<_, _>>();
        sink.set_instance_drivers(drivers);
        let programs = Arc::new(RwLock::new(programs));
        let meta = Arc::new(RwLock::new(HashMap::new()));
        let cleanup_hook = Arc::new(Mutex::new(None));
        let first_sequence = sink
            .kernel()
            .read(|db| Ok(db.query_row(crate::event_sink_sql::NEXT_EVENT_SEQUENCE, [], |r| r.get(0))?))
            .map_err(error)?;
        let jobs = Jobs::default();
        let admitted = jobs.clone();
        let rollbacks = rollback::Pending::default();
        let pending = rollbacks.clone();
        let store = OutboxStore::new(sink.kernel().clone()).scoped(Arc::new(move |row| {
            if row.effect_type == OutboxEffectType::CheckpointCapture || maintenance::is_maintenance_effect(row.effect_type) {
                return true;
            }
            if row.effect_type == OutboxEffectType::ProviderThreadRollback {
                return row.attempt_count == 0 && pending.lock().contains(&row.effect_id);
            }
            if row.effect_type != OutboxEffectType::ProviderTurnStart || row.attempt_count != 0 {
                return false;
            }
            admitted.lock().get(&row.effect_id).is_some_and(|j| j.thread == row.thread_id)
        }));
        let launches = Arc::new(launches::Coordinator::default());
        let store = launches.bind(store, &jobs);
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
        let pool = Arc::new(EffectWorkerPool::for_providers(
            Arc::new(store),
            Arc::new(SubagentReceiptGate::default()),
            Arc::new(handler),
            EffectWorkerConfig {
                worker_prefix: format!("provider-{:032x}", rand::random::<u128>()),
                ..Default::default()
            },
        ));
        let weak_pool = Arc::downgrade(&pool);
        sink.set_lane_hook(Arc::new(move |lane, n| {
            if let Some(pool) = weak_pool.upgrade() {
                pool.notify_lane(lane, n);
            }
        }));
        let weak_pool = Arc::downgrade(&pool);
        let cancel_jobs = Arc::downgrade(&jobs);
        sink.set_outbox_hook(Arc::new(move |_, cancelled| {
            if cancelled.is_empty() {
                return;
            }
            if let Some(jobs) = cancel_jobs.upgrade() {
                let mut guard = jobs.lock();
                for id in cancelled {
                    if let Some(job) = guard.remove(id) {
                        job.cancel.send_replace(true);
                        job.launch.cancelled();
                    }
                }
            }
            if let Some(pool) = weak_pool.upgrade() {
                pool.signal_cancellations(cancelled);
            }
        }));
        Ok(Self {
            owns_pool: true,
            programs,
            meta,
            cleanup_hook,
            startup,
            router: Default::default(),
            rollbacks,
            pool,
            launches,
            jobs,
            sink,
            first_sequence,
        })
    }

    /// Host-owned child registrations never come from provider or command payloads.
    pub fn receipt_gate(&self) -> &SubagentReceiptGate {
        self.pool.receipt_gate()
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
                job.launch.cancelled();
            }
        }
        self.pool.signal_cancellations(ids);
    }
    pub async fn drain(&self) -> Result<(), RuntimeError> {
        self.pool.drain().await
    }
    pub async fn shutdown(&self) {
        self.launches.stop();
        self.pool.shutdown().await;
        self.launches.join().await;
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
            if ctx.effect.effect_type == OutboxEffectType::CheckpointCapture {
                return checkpoint::execute(self, &ctx).await;
            }
            if maintenance::is_maintenance_effect(ctx.effect.effect_type) {
                return maintenance::execute(self, &ctx).await;
            }
            if ctx.effect.effect_type == OutboxEffectType::ProviderThreadRollback
                && self.rollbacks.lock().remove(id)
            {
                return rollback::execute(self, &ctx).await;
            }
            let run_id = ctx.effect.payload["runId"].as_str().map(str::to_owned);
            let job = match self.jobs.for_execution(id) {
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
            let guard = launches::Guard::new(&self.jobs, id, &job);
            job.launch.publish(&self.sink, &job, "starting").await;
            let result = self.run(&ctx, &job).await;
            guard.settle(&result);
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
    fn program_snapshot(
        &self,
        instance: &str,
        expected: &str,
    ) -> Result<(Option<programs::Program>, Option<programs::ProgramMeta>), &'static str> {
        let active = self.programs.read();
        let program = active.get(instance).ok_or("provider instance is no longer configured")?;
        if program.driver != expected {
            return Err("provider driver changed since dispatch");
        }
        let mut meta = self.meta.read().get(instance).cloned();
        if let Some(cache) = meta.as_mut().and_then(|m| m.acp_cache.as_mut()) {
            cache.changes = Some(self.sink.provider_catalog.clone());
        }
        Ok((Some(program.clone()), meta))
    }

    async fn run(&self, ctx: &EffectExecutionContext, job: &Job) -> Result<EffectOutcome, RuntimeError> {
        ctx.heartbeat()?;
        if ctx.effect.payload["runId"] != job.run["id"] {
            return Err(error("outbox runId changed after admission"));
        }
        if ctx.effect.payload["messageId"] != job.run["userMessageId"] {
            return Err(error("outbox messageId changed after admission"));
        }
        if tools::TurnAccess::load(
            &self.sink,
            &job.thread,
            job.run["id"].as_str().ok_or_else(|| error("missing run id"))?,
            job.run["providerInstanceId"].as_str().ok_or_else(|| error("missing provider"))?,
        )? != job.access {
            return Err(error("turn permissions changed after admission"));
        }
        if !ctx.is_cancelled() && !*job.cancel.borrow() && checkpoint::prepare(&self.sink, job).await.is_err() {
            tracing::warn!("Checkpoint preparation unavailable");
        }
        recovery::execute_with_recovery(self, ctx, job).await
    }
}
