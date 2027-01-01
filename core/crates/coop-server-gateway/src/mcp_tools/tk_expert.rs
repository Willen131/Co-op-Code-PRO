//! API delegation is confined to a live parent thread and a configured text generator.
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use coop_mcp::{McpCapability, McpInvocationScope};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use super::{ResultValue, Services, denied, invalid};
use crate::random_hex;

mod context;
mod generator;
mod input;
mod research;
use input::properties;
#[cfg(test)]
mod tests;

const NAME: &str = "api_delegate";
const TTL: Duration = Duration::from_secs(20 * 60);

pub(crate) fn safe_text(text: &str, keys: &[String]) -> Result<String, crate::GatewayError> {
    generator::guard(text, "redact", keys).map_err(|_| crate::GatewayError::BadRequest {
        reason: "Remove credentials before requesting text generation.".into(),
    })
}

pub(crate) async fn generate_guide(
    settings: &Value,
    home: &std::path::Path,
    task: Value,
) -> Result<String, coop_mcp::McpError> {
    let input = input::Request::parse(json!({"task":task}))?;
    let selected = &settings["reviewGuideModelSelection"];
    let target = generator::Target::resolve(settings, None, home).map_err(|e| invalid(e.1))?;
    if settings["reviewGuidesEnabled"] != true
        || input.task["purpose"] != "analysis"
        || !target.matches_selection(selected)
    {
        return Err(denied());
    }
    tokio::time::timeout(
        Duration::from_millis(input.timeout),
        target.generate(&input, "analysis", None),
    )
    .await
    .map_err(|_| invalid("Review guide generation timed out."))?
    .map(|a| a.summary)
    .map_err(|e| invalid(e.1))
}

pub(super) fn register(services: &Arc<Services>, install: &impl Fn(&str, Value, &[&str])) {
    if services.dispatcher.settings().is_some() && services.shell.is_some() {
        install(NAME, properties(), &[]);
    }
}

pub(super) async fn call(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> Option<ResultValue> {
    if name != NAME {
        return None;
    }
    Some(invoke(services, scope, args).await)
}

async fn invoke(services: &Services, scope: &McpInvocationScope, args: &Value) -> ResultValue {
    services.require_capability(scope, McpCapability::Orchestration)?;
    let thread = services.require_thread_scope(scope)?;
    if scope.client.is_some() || thread.subagent || scope.environment_id != services.env {
        return Err(denied());
    }
    services.require_live_caller_thread(scope).await?;
    let owner = Owner {
        env: scope.environment_id.clone(),
        thread: thread.thread_id.clone(),
        provider: thread.provider_instance_id.clone(),
        session: thread.provider_session_id.clone(),
        namespace: scope.request_namespace.clone(),
    };
    if let Some(query) = args.get("status_query") {
        if args.as_object().is_none_or(|map| map.len() != 1) {
            return Err(invalid("Pass status_query alone."));
        }
        return services.expert.status(&owner, query).await;
    }
    let home = services
        .shell
        .as_ref()
        .ok_or_else(denied)?
        .home_dir()
        .to_owned();
    let settings = services.dispatcher.settings().ok_or_else(denied)?;
    services
        .expert
        .run(
            owner,
            settings.snapshot(),
            home,
            args.clone(),
            services.shell.clone(),
        )
        .await
}

#[derive(PartialEq, Eq, Clone)]
struct Owner {
    env: String,
    thread: String,
    provider: String,
    session: String,
    namespace: String,
}

struct Job {
    owner: Owner,
    state: watch::Receiver<Value>,
    opened: Instant,
}

struct Retained {
    thread: String,
    env: String,
    specialist: String,
    target: String,
    purpose: String,
    summary: String,
    touched: Instant,
}
type Sessions = Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<Retained>>>>>;

pub(super) struct Broker {
    jobs: Mutex<HashMap<String, Job>>,
    sessions: Sessions,
    capacity: Arc<Semaphore>,
}

impl Default for Broker {
    fn default() -> Self {
        Self {
            jobs: Mutex::default(),
            sessions: Default::default(),
            capacity: Arc::new(Semaphore::new(12)),
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl Broker {
    async fn status(&self, owner: &Owner, query: &Value) -> ResultValue {
        let id = query["delegate_run_id"]
            .as_str()
            .ok_or_else(|| invalid("Missing delegate_run_id."))?;
        let mut state = {
            let jobs = self.jobs.lock();
            let job = jobs
                .get(id)
                .filter(|j| &j.owner == owner && j.opened.elapsed() < TTL)
                .ok_or_else(|| invalid("session_unavailable: No such background delegation."))?;
            job.state.clone()
        };
        let previous = query["after_revision"].as_u64();
        let wait = query["wait_ms"].as_u64().unwrap_or(0).min(60000);
        let pending = {
            let current = state.borrow_and_update();
            current["result"].is_null()
                && (previous.is_none() || previous == current["revision"].as_u64())
        };
        if pending && wait > 0 {
            let _ = tokio::time::timeout(Duration::from_millis(wait), state.changed()).await;
        }
        let snapshot = state.borrow();
        if previous == snapshot["revision"].as_u64() {
            return Ok(
                json!({"delegate_run_id":id,"stage":"unchanged","revision":previous,
                "last_activity_at_ms":snapshot["last_activity_at_ms"]}),
            );
        }
        Ok(snapshot.clone())
    }

    async fn run(
        &self,
        owner: Owner,
        settings: Value,
        home: PathBuf,
        args: Value,
        shell: Option<Arc<super::ShellStore>>,
    ) -> ResultValue {
        let input = input::Request::parse(args)?;
        let permit = self
            .capacity
            .clone()
            .try_acquire_owned()
            .map_err(|_| invalid("session_busy: Too many active expert calls."))?;
        let run = random_hex(16);
        let background = input.background;
        let sessions = self.sessions.clone();
        let id = run.clone();
        let caller = owner.clone();
        let execute = async move {
            let _permit = permit;
            let start = Instant::now();
            let timeout = Duration::from_millis(input.timeout);
            let legacy = input.legacy;
            let response = tokio::time::timeout(
                timeout,
                execute(&sessions, &caller, &settings, home, input, shell),
            )
            .await
            .unwrap_or(Err(Failure("timeout", "Expert call timed out.")));
            let elapsed = start.elapsed().as_millis() as u64;
            render(response, &id, elapsed, legacy)
        };
        if !background {
            return Ok(execute.await);
        }
        let pending = json!({"delegate_run_id":run,"stage":"preparing","revision":0,"tool":null,
            "last_activity_at_ms":now(),"context_limit_chars":null,"remaining_tool_chars":null,
            "tool_rounds":0,"result":null});
        let (sender, state) = watch::channel(pending.clone());
        {
            let mut jobs = self.jobs.lock();
            jobs.retain(|_, j| j.opened.elapsed() < TTL);
            if jobs.len() >= 64 {
                let oldest = jobs
                    .iter()
                    .filter(|(_, j)| !j.state.borrow()["result"].is_null())
                    .min_by_key(|(_, j)| j.opened)
                    .map(|(id, _)| id.clone())
                    .ok_or_else(|| invalid("session_busy"))?;
                jobs.remove(&oldest);
            }
            jobs.insert(
                run,
                Job {
                    owner,
                    state,
                    opened: Instant::now(),
                },
            );
        }
        tokio::spawn(async move {
            let result = execute.await;
            sender.send_modify(|state| {
                state["stage"] = json!("finished");
                state["revision"] = json!(1);
                state["last_activity_at_ms"] = json!(now());
                state["result"] = result;
            });
        });
        Ok(pending)
    }
}

#[derive(Clone, Copy, Debug)]
struct Failure(&'static str, &'static str);
type Outcome<T> = Result<T, Failure>;
const UNAVAILABLE: Failure = Failure(
    "session_unavailable",
    "Start a fresh delegation in this thread.",
);
const DENIED: Failure = Failure(
    "capability_denied",
    "Expert access is unavailable for this request.",
);
const LIMIT: Failure = Failure(
    "invalid_context",
    "The task exceeds the expert's context budget.",
);

struct Answer {
    summary: String,
    usage: Value,
    specialist: Value,
    session: Option<String>,
    sources: Vec<Value>,
}

fn render(result: Outcome<Answer>, id: &str, elapsed: u64, legacy: bool) -> Value {
    if legacy {
        return match result {
            Ok(answer) => json!({"status":"ok","answerMarkdown":answer.summary,
                "sources":answer.sources.iter().map(|s|json!({"title":s["title"],"url":s["url"]})).collect::<Vec<_>>(),
                "nextStep":"Use the findings to continue the original task."}),
            Err(Failure(code, detail)) => {
                json!({"status":if code=="blocked_secret" {code} else {"unavailable"},"error":detail})
            }
        };
    }
    let mut output = json!({"status":"failed","delegate_run_id":id,"delegate_session_id":null,
        "specialist_used":null,"summary":"","artifacts":[],"sources":[],"claims":[],"open_questions":[],
        "usage":{"input_tokens":null,"output_tokens":null,"cached_tokens":null,"tool_rounds":0,"latency_ms":elapsed}});
    match result {
        Ok(answer) => {
            output["status"] = json!("completed");
            output["delegate_session_id"] = json!(answer.session);
            output["specialist_used"] = answer.specialist;
            output["summary"] = json!(answer.summary);
            output["sources"] = Value::Array(answer.sources);
            output["usage"] = answer.usage;
            output["usage"]["latency_ms"] = json!(elapsed);
        }
        Err(Failure(code, detail)) => {
            output["error"] = json!({"code":code,"message":detail});
            output["summary"] = json!(detail);
        }
    }
    output
}

async fn execute(
    sessions: &Sessions,
    owner: &Owner,
    settings: &Value,
    home: PathBuf,
    mut input: input::Request,
    shell: Option<Arc<super::ShellStore>>,
) -> Outcome<Answer> {
    let session = if let Some(id) = input.retained.as_ref() {
        let cell = sessions.lock().get(id).cloned().ok_or(UNAVAILABLE)?;
        let prior = cell
            .try_lock_owned()
            .map_err(|_| Failure("session_busy", "The retained session is busy."))?;
        if prior.env != owner.env || prior.thread != owner.thread || prior.touched.elapsed() >= TTL
        {
            return Err(UNAVAILABLE);
        }
        Some(prior)
    } else {
        None
    };
    let selected = input
        .specialist
        .as_deref()
        .or_else(|| session.as_ref().map(|s| s.specialist.as_str()));
    let target = generator::Target::resolve(settings, selected, &home)?;
    if !input.refs.is_empty() {
        if !target.allow_context || input.policy["access"] == "workspace_write" {
            return Err(DENIED);
        }
        let files = context::read(
            shell.ok_or(DENIED)?,
            owner.clone(),
            std::mem::take(&mut input.refs),
        )
        .await?;
        input.task["attached_files"] = Value::Array(files);
    }
    let purpose = input.task["purpose"]
        .as_str()
        .or_else(|| session.as_ref().map(|s| s.purpose.as_str()))
        .ok_or(UNAVAILABLE)?;
    if let Some(prior) = session.as_ref()
        && (prior.target != target.identity || prior.purpose != purpose)
    {
        return Err(UNAVAILABLE);
    }
    let mut answer = target
        .generate(
            &input,
            purpose,
            session.as_ref().map(|s| s.summary.as_str()),
        )
        .await?;
    if input.legacy {
        return Ok(answer);
    }
    let summary = answer.summary.chars().take(12000).collect::<String>();
    if let Some(mut prior) = session {
        prior.summary = summary;
        prior.touched = Instant::now();
        answer.session = input.retained.clone();
    } else {
        let mut retained = sessions.lock();
        retained.retain(|_, s| s.try_lock().map_or(true, |p| p.touched.elapsed() < TTL));
        if retained.len() < 64 {
            let id = random_hex(16);
            retained.insert(
                id.clone(),
                Arc::new(tokio::sync::Mutex::new(Retained {
                    env: owner.env.clone(),
                    thread: owner.thread.clone(),
                    specialist: target.profile,
                    target: target.identity,
                    purpose: purpose.to_owned(),
                    summary,
                    touched: Instant::now(),
                })),
            );
            answer.session = Some(id);
        }
    }
    Ok(answer)
}
