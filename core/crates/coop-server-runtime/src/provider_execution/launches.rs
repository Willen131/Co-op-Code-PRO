//! Admission and accounting share the outbox claim boundary. No SQLite work under the quota lock.
use super::{
    budget::timestamp_ms,
    pressure::{DelegateClaimFilter, DelegateLaunches, LaunchKey},
    *,
};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_primitives::OutboxLane::Primary;
use serde_json::json;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{sync::Notify, task::JoinHandle};

#[derive(Default)]
pub(super) struct Coordinator {
    #[cfg(windows)]
    pub(super) power: standby::AgentPower,
    pressure: Mutex<DelegateLaunches>,
    pool: std::sync::OnceLock<std::sync::Weak<EffectWorkerPool>>,
    changed: Notify,
    stopped: AtomicBool,
    worker: Mutex<Option<JoinHandle<()>>>,
}

pub(super) struct Ticket {
    pub(super) cargo_slot: std::sync::OnceLock<Option<cargo_slots::Lease>>,
    owner: Arc<Coordinator>,
    key: Option<LaunchKey>,
    run: String,
    claimed: AtomicBool,
    cooling: AtomicBool,
    finished: AtomicBool,
}

impl ProviderExecution {
    pub(super) fn start_workers(&self) {
        let pool = Arc::downgrade(&self.pool);
        self.launches.pool.get_or_init(|| pool.clone());
        let jobs = Arc::downgrade(&self.jobs);
        let coordinator = self.launches.clone();
        let sink = self.sink.clone();
        *self.launches.worker.lock() = Some(tokio::spawn(async move {
            loop {
                let notified = coordinator.changed.notified();
                if coordinator.stopped.load(Ordering::Acquire) {
                    return;
                }
                let (Some(pool), Some(jobs)) = (pool.upgrade(), jobs.upgrade()) else {
                    return;
                };
                let (updates, next) = coordinator.refresh(&jobs);
                // A simultaneous admission notification can win select! over a due timer.
                pool.notify_lane(
                    Primary,
                    updates
                        .iter()
                        .filter(|(_, phase)| *phase == "queued_for_slot")
                        .count(),
                );
                for (job, phase) in updates {
                    if !job.launch.claimed.load(Ordering::Acquire) {
                        job.launch.publish(&sink, &job, phase).await;
                    }
                }
                drop(jobs);
                match next {
                    None => notified.await,
                    Some(at) => {
                        let delay =
                            Duration::from_millis(at.saturating_sub(timestamp_ms()).max(1) as u64);
                        tokio::select! {
                            _ = notified => {},
                            _ = tokio::time::sleep_until(tokio::time::Instant::now()+delay) => {
                                coordinator.pressure.lock().expire(timestamp_ms());
                            }
                        }
                    }
                }
            }
        }));
        self.pool.start();
    }
}

impl Coordinator {
    pub(super) fn ticket(self: &Arc<Self>, run: &Value, selection: Option<&Value>) -> Arc<Ticket> {
        let model = selection.unwrap_or(&run["modelSelection"]);
        let key = run["delegatedTaskId"].as_str().map(|_| {
            (
                model["instanceId"]
                    .as_str()
                    .or_else(|| run["providerInstanceId"].as_str())
                    .unwrap_or_default()
                    .into(),
                model["model"].as_str().unwrap_or_default().into(),
            )
        });
        Arc::new(Ticket {
            cargo_slot: Default::default(),
            owner: self.clone(),
            key,
            run: run["id"].as_str().unwrap_or_default().into(),
            claimed: AtomicBool::new(false),
            cooling: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        })
    }

    pub(super) fn bind(&self, store: OutboxStore, jobs: &Jobs) -> OutboxStore {
        let eligible = jobs.clone();
        let active = jobs.clone();
        store.with_admission(
            Arc::new(move |row, free| {
                if row.effect_type != OutboxEffectType::ProviderTurnStart {
                    return true;
                }
                let job = eligible.lock().get(&row.effect_id).cloned();
                job.is_some_and(|j| j.launch.allowed(free))
            }),
            Arc::new(move |row| {
                let job = active.lock().get(&row.effect_id).cloned();
                if let Some(job) = job {
                    job.launch.starting();
                }
            }),
        )
    }

    fn refresh(&self, jobs: &Jobs) -> (Vec<(Arc<Job>, &'static str)>, Option<i64>) {
        let now = timestamp_ms();
        let jobs = jobs.lock();
        let mut pressure = self.pressure.lock();
        pressure.expire(now);
        let mut updates = Vec::new();
        for job in jobs.values() {
            let ticket = &job.launch;
            let Some(key) = &ticket.key else { continue };
            if ticket.claimed.load(Ordering::Acquire) {
                continue;
            }
            let blocked = !pressure.allows(key, DelegateClaimFilter::SkipBlocked, now);
            if ticket.cooling.swap(blocked, Ordering::AcqRel) != blocked {
                updates.push((
                    job.clone(),
                    if blocked {
                        "rate_limited_backoff"
                    } else {
                        "queued_for_slot"
                    },
                ));
            }
        }
        (updates, pressure.next_deadline(now))
    }
    pub(super) fn admitted(&self) {
        self.changed.notify_one();
    }
    fn released(&self) {
        self.admitted();
        if let Some(pool) = self.pool.get().and_then(std::sync::Weak::upgrade) {
            pool.notify_lane(Primary, 1);
        }
    }
    pub(super) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        #[cfg(windows)]
        self.power.stop();
        self.changed.notify_one();
    }
    pub(super) async fn join(&self) {
        let task = self.worker.lock().take();
        if let Some(task) = task
            && let Err(err) = task.await
        {
            tracing::warn!(error=%err,"launch monitor failed");
        }
    }
}

impl Ticket {
    fn allowed(&self, free: usize) -> bool {
        self.key.as_ref().is_none_or(|key| {
            let now = timestamp_ms();
            self.owner
                .pressure
                .lock()
                .allows(key, DelegateClaimFilter::for_free(free), now)
        })
    }
    fn starting(&self) {
        self.claimed.store(true, Ordering::Release);
        if let Some(key) = &self.key {
            let mut pressure = self.owner.pressure.lock();
            if self.finished.load(Ordering::Acquire) {
                return;
            }
            pressure.starting(key, &self.run, timestamp_ms());
            self.owner.admitted();
        }
    }

    pub(super) fn cancelled(&self) {
        self.finish(Some(&Value::Null));
    }
    pub(super) fn running(&self) {
        if let Some(key) = &self.key {
            self.owner
                .pressure
                .lock()
                .running(key, &self.run, timestamp_ms());
            self.owner.released();
        }
    }
    fn finish(&self, failure: Option<&Value>) {
        if let Some(key) = &self.key
            && !self.finished.swap(true, Ordering::AcqRel)
        {
            self.owner
                .pressure
                .lock()
                .finish(key, &self.run, failure, timestamp_ms());
            self.owner.released();
        }
    }
    pub(super) async fn publish(&self, sink: &EventSink, job: &Job, phase: &str) {
        let id = format!("launch:{:032x}", rand::random::<u128>());
        let event = OrchestrationDomainEvent {
            base: EventBase {
                id: format!("evt:{id}"),
                thread_id: job.thread.clone(),
                run_id: Some(self.run.clone()),
                node_id: job.node["id"].as_str().map(str::to_owned),
                driver: Some(job.driver.clone()),
                provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
                raw_event_id: None,
                occurred_at: String::new(),
            },
            event_type: "run.updated".into(),
            payload: json!({"activeAttemptId":job.attempt["id"],"launchPhase":phase}),
        };
        let result = sink
            .commit_command(crate::CommitCommandInput {
                command_id: id,
                command_type: "provider.launch".into(),
                aggregate_kind: "thread".into(),
                aggregate_id: job.thread.clone(),
                occurred_at: String::new(),
                actor_kind: "provider".into(),
                events: vec![event],
                effects: vec![],
                cancel_outbox: None,
                barrier_threads: vec![],
            })
            .await;
        if let Err(err) = result {
            tracing::debug!(error=%err,"launch phase update declined");
        }
    }
}

pub(super) struct Guard<'a> {
    jobs: &'a Jobs,
    effect: &'a str,
    job: &'a Job,
    #[cfg(windows)]
    _active: standby::ActiveRun<'a>,
}
impl<'a> Guard<'a> {
    pub(super) fn new(jobs: &'a Jobs, effect: &'a str, job: &'a Job) -> Self {
        Self {
            jobs,
            effect,
            job,
            #[cfg(windows)]
            _active: job.launch.owner.power.begin(),
        }
    }
    pub(super) fn settle(self, result: &Result<EffectOutcome, RuntimeError>) {
        let failure = match result {
            Ok(EffectOutcome::Failed { reason } | EffectOutcome::Retry { reason, .. }) => {
                Some(json!(reason))
            }
            Ok(EffectOutcome::Succeeded) => None,
            Err(err) => Some(json!(err.to_string())),
            _ => Some(Value::Null),
        };
        self.job.launch.finish(failure.as_ref());
    }
}
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.job.launch.finish(Some(&Value::Null));
        self.jobs.lock().remove(self.effect);
    }
}
