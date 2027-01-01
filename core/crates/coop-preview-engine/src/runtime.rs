use super::*;
use crate::operations::{Ipc, Tool, viewport};
use coop_ffi_desktop_os::{
    DesktopOsError, MediaRecorderContract, OverlayInputEvent, RecorderConfig,
};
use serde_json::{Value, json};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub enum PoolError {
    #[error("unknown tab or stale generation")]
    Stale,
    #[error("preview control denied")]
    Denied,
    #[error("invalid preview request")]
    Invalid,
    #[error("preview capacity exceeded")]
    Capacity,
    #[error(transparent)]
    Recording(#[from] DesktopOsError),
    #[error(transparent)]
    Transport(#[from] crate::cdp_transport::TransportError),
    #[error("native preview operation failed: {0}")]
    Host(String),
}

type Result<T> = std::result::Result<T, PoolError>;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Profile {
    pub environment: String,
    pub id: String,
    pub private: bool,
    pub runtime: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ownership {
    Unclaimed,
    AgentOwned(String),
    HumanControlled(String),
}

pub trait BrowserHost {
    type Environment;
    type Recorder: MediaRecorderContract;
    fn environment(&mut self, profile: &Profile) -> Result<Self::Environment>;
    fn create(&mut self, env: &Self::Environment, id: &str, params: &Value) -> Result<()>;
    fn close(&mut self, id: &str) -> Result<()>;
    fn ipc(&mut self, id: &str, op: Ipc, params: Value) -> Result<Value>;
    fn automate(&mut self, id: &str, tool: Tool, params: Value) -> Result<Value>;
    fn recording_config(&self, id: &str, params: &Value) -> Result<RecorderConfig>;
    fn save(&mut self, id: &str, data: Vec<u8>) -> Result<Value>;
    fn try_suspend(&mut self, id: &str, ticket: u64) -> Result<()>;
    fn resume(&mut self, id: &str) -> Result<()>;
}

struct Session<H: BrowserHost> {
    _environment: Rc<H::Environment>,
    profile: Profile,
    thread: String,
    agent: Option<String>,
    viewer: Option<String>,
    recorder: Option<H::Recorder>,
    pins: SuspendEligibility,
    activity: Instant,
    suspending: Option<(u64, u64, Instant)>,
    suspended: bool,
}

impl<H: BrowserHost> Session<H> {
    fn owner(&self) -> Ownership {
        if let Some(viewer) = &self.viewer {
            Ownership::HumanControlled(viewer.clone())
        } else if let Some(agent) = &self.agent {
            Ownership::AgentOwned(agent.clone())
        } else {
            Ownership::Unclaimed
        }
    }

    fn control(&self, caller: &str) -> TabControlOwner {
        let own = self.agent.as_deref() == Some(caller);
        if self.viewer.is_some() {
            TabControlOwner::HumanViewer {
                owned_by_caller: own,
            }
        } else if own {
            TabControlOwner::CallerAgent
        } else if self.agent.is_none() {
            TabControlOwner::Unclaimed
        } else {
            TabControlOwner::OtherAgent
        }
    }

    fn eligible(&self, now: Instant) -> bool {
        let mut pins = self.pins;
        pins.hidden_idle_ms = now
            .saturating_duration_since(self.activity)
            .as_millis()
            .min(u64::MAX.into()) as u64;
        self.recorder.is_none() && self.viewer.is_none() && pins.can_try_suspend()
    }
}

pub struct TabEngine<H: BrowserHost> {
    host: H,
    pool: PreviewTabPool,
    sessions: HashMap<String, Session<H>>,
    profiles: HashMap<Profile, Weak<H::Environment>>,
    ticket: u64,
    revision: u64,
}

impl<H: BrowserHost> TabEngine<H> {
    pub fn new(host: H) -> Self {
        Self {
            host,
            pool: PreviewTabPool::default(),
            sessions: HashMap::new(),
            profiles: HashMap::new(),
            ticket: 0,
            revision: 0,
        }
    }

    fn session(&self, id: &str) -> Result<&Session<H>> {
        self.sessions.get(id).ok_or(PoolError::Stale)
    }

    pub fn generation(&self, id: &str) -> Result<u64> {
        Ok(self.pool.tabs.get(id).ok_or(PoolError::Stale)?.generation)
    }

    pub fn owner(&self, id: &str) -> Result<Ownership> {
        Ok(self.session(id)?.owner())
    }

    fn invalidate(&mut self, id: &str) -> Result<u64> {
        let generation = self.generation(id)?;
        let new = self
            .pool
            .bump_generation(id, generation)
            .ok_or(PoolError::Stale)?;
        self.revision += 1;
        Ok(new)
    }

    pub fn frame_changed(&mut self, id: &str, generation: u64) -> Result<u64> {
        self.pool.current(id, generation).ok_or(PoolError::Stale)?;
        self.touch(id)?;
        self.invalidate(id)
    }

    fn create(
        &mut self,
        id: &str,
        thread: &str,
        profile: Profile,
        agent: bool,
        args: &Value,
    ) -> Result<Value> {
        if id.is_empty() || id.len() > 128 || thread.is_empty() || self.sessions.contains_key(id) {
            return Err(PoolError::Invalid);
        }
        if self.sessions.len() >= 32
            || (agent
                && self
                    .sessions
                    .values()
                    .filter(|s| s.agent.as_deref() == Some(thread))
                    .count()
                    >= 8)
        {
            return Err(PoolError::Capacity);
        }
        let env = match self.profiles.get(&profile).and_then(Weak::upgrade) {
            Some(env) => env,
            None => {
                let env = Rc::new(self.host.environment(&profile)?);
                if !profile.private {
                    self.profiles.insert(profile.clone(), Rc::downgrade(&env));
                }
                env
            }
        };
        let generation = self.pool.open(id).ok_or(PoolError::Stale)?;
        if let Err(e) = self.host.create(&env, id, args) {
            self.pool.close(id, generation);
            drop(env);
            self.profiles.retain(|_, v| v.strong_count() > 0);
            return Err(e);
        }
        self.sessions.insert(
            id.into(),
            Session {
                _environment: env,
                profile,
                thread: thread.into(),
                agent: agent.then(|| thread.into()),
                viewer: None,
                recorder: None,
                pins: SuspendEligibility {
                    visible: !agent || args["reveal"] == true,
                    ..Default::default()
                },
                activity: Instant::now(),
                suspending: None,
                suspended: false,
            },
        );
        self.revision += 1;
        Ok(json!({"tabId":id,"generation":generation}))
    }

    fn close(&mut self, id: &str) -> Result<Value> {
        let generation = self.generation(id)?;
        self.host.close(id)?;
        self.sessions.remove(id);
        self.pool.close(id, generation);
        self.profiles.retain(|_, v| v.strong_count() > 0);
        self.revision += 1;
        Ok(json!({"closed":true}))
    }

    fn touch(&mut self, id: &str) -> Result<()> {
        let session = self.sessions.get_mut(id).ok_or(PoolError::Stale)?;
        if session.suspended {
            self.host.resume(id)?;
            session.suspended = false;
        }
        session.activity = Instant::now();
        Ok(())
    }

    pub fn human_control(&mut self, id: &str, viewer: &str, take: bool) -> Result<u64> {
        let current = self.session(id)?.viewer.as_deref();
        if viewer.is_empty() || current.is_some_and(|v| v != viewer) || (!take && current.is_none())
        {
            return Err(PoolError::Denied);
        }
        self.touch(id)?;
        let generation = self.invalidate(id)?;
        self.sessions.get_mut(id).ok_or(PoolError::Stale)?.viewer = take.then(|| viewer.into());
        Ok(generation)
    }

    pub fn set_activity(&mut self, id: &str, mut pins: SuspendEligibility) -> Result<()> {
        pins.hidden_idle_ms = 0;
        if self.session(id)?.pins != pins {
            self.touch(id)?;
            self.sessions.get_mut(id).ok_or(PoolError::Stale)?.pins = pins;
        }
        Ok(())
    }

    /// Earliest deadline to arm on the desktop event loop. Pins disarm the timer.
    pub fn next_suspend(&self) -> Option<Instant> {
        self.sessions
            .values()
            .filter_map(|s| {
                let due = s
                    .activity
                    .checked_add(Duration::from_millis(IDLE_SUSPEND_TIMEOUT_MS))?;
                (!s.suspended && s.suspending.is_none() && s.eligible(due)).then_some(due)
            })
            .min()
    }

    pub fn suspend_due(&mut self, now: Instant) -> Result<()> {
        for (id, s) in &mut self.sessions {
            if s.suspended || s.suspending.is_some() || !s.eligible(now) {
                continue;
            }
            self.ticket = self.ticket.checked_add(1).ok_or(PoolError::Capacity)?;
            let generation = self.pool.tabs.get(id).ok_or(PoolError::Stale)?.generation;
            if let Err(e) = self.host.try_suspend(id, self.ticket) {
                s.activity = now;
                return Err(e);
            }
            s.suspending = Some((self.ticket, generation, s.activity));
        }
        Ok(())
    }

    pub fn suspend_finished(
        &mut self,
        id: &str,
        ticket: u64,
        success: bool,
        now: Instant,
    ) -> Result<()> {
        let current = self.generation(id)?;
        let s = self.sessions.get_mut(id).ok_or(PoolError::Stale)?;
        let (_, generation, activity) = s
            .suspending
            .filter(|(t, _, _)| *t == ticket)
            .ok_or(PoolError::Stale)?;
        s.suspending = None;
        s.suspended = success;
        if !success {
            s.activity = now;
        } else if current != generation || s.activity != activity || !s.eligible(now) {
            self.host.resume(id)?;
            s.suspended = false;
        }
        Ok(())
    }

    pub fn recorder(&mut self, id: &str) -> Result<&mut H::Recorder> {
        self.sessions
            .get_mut(id)
            .and_then(|s| s.recorder.as_mut())
            .ok_or(PoolError::Invalid)
    }

    pub fn recording_input(
        &mut self,
        id: &str,
        event: OverlayInputEvent<'_>,
        pts_us: u64,
    ) -> Result<()> {
        Ok(self.recorder(id)?.push_input(event, pts_us)?)
    }

    fn record(&mut self, id: &str, start: bool, args: &Value) -> Result<Value> {
        let s = self.sessions.get_mut(id).ok_or(PoolError::Stale)?;
        if start {
            if s.recorder.is_some() {
                return Err(PoolError::Invalid);
            }
            let config = self.host.recording_config(id, args)?;
            s.recorder = Some(H::Recorder::start(config)?);
            Ok(json!({"tabId":id,"recording":true}))
        } else {
            let data = s
                .recorder
                .take()
                .ok_or(PoolError::Invalid)?
                .stop_and_drain()?;
            if data.len() > 50 * 1024 * 1024 {
                return Err(PoolError::Capacity);
            }
            self.host.save(id, data)
        }
    }
}

#[path = "handlers.rs"]
mod handlers;

#[cfg(test)]
#[path = "pool_tests.rs"]
mod pool_tests;
