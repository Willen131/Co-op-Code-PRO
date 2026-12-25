//! @layer L2
//! @purpose Correlate MSP responses and fence every callback by host generation.
//! @invariants A broken active turn cannot be silently relaunched.
//! @public-surface MuseSessionMachine, MuseSessionState, SessionOutput

use crate::{
    MuseProviderError as Error, malformed,
    msp_codec::{self, Inbound, Outbound},
};
use coop_primitives::{ProviderThreadId, ProviderTurnId};
use coop_provider_core::ProviderAdapterEvent as Event;
use serde_json::{Value, json};
use std::{collections::HashMap, time::Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MuseSessionState {
    #[default]
    Ready,
    Waiting,
    Running,
    Stopped,
    Error,
}

#[derive(Default, Debug)]
pub struct SessionOutput {
    pub events: Vec<Event>,
    pub outbound: Vec<Value>,
    pub relaunch: bool,
}

struct Pending {
    call: Outbound,
    deadline: Instant,
    attempts: u8,
}

pub(crate) struct OwnedTurn {
    pub thread: ProviderThreadId,
    pub id: ProviderTurnId,
}

#[derive(Default)]
pub struct MuseSessionMachine {
    epoch: u64,
    pub(crate) state: MuseSessionState,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    pub(crate) initialized: bool,
    pub(crate) read_only: bool,
    pub(crate) session_mcp: bool,
    pub(crate) session_id: Option<String>,
    pub(crate) active: Option<OwnedTurn>,
    pub(crate) run_ordinal: u64,
    pub(crate) interrupted: bool,
    pub(crate) compacting: bool,
    pub(crate) items: HashMap<String, Value>,
    pub(crate) approvals: HashMap<String, Value>,
    pub(crate) questions: HashMap<String, Value>,
    relaunchable: bool,
    pub(crate) replay: bool,
    pending_failure: Option<SessionOutput>,
}

impl MuseSessionMachine {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn host_epoch(&self) -> u64 {
        self.epoch
    }
    pub fn state(&self) -> MuseSessionState {
        self.state
    }
    pub fn active_turn(&self) -> Option<&str> {
        self.active.as_ref().map(|t| t.id.as_str())
    }
    pub(crate) fn begin(&mut self, id: &str, compact: bool) -> Result<(), Error> {
        let session = self
            .session_id
            .as_deref()
            .ok_or(Error::InvalidState("missing session"))?;
        let thread = ProviderThreadId::new(session).map_err(|_| malformed("empty sessionId"))?;
        let id = ProviderTurnId::new(id).map_err(|_| malformed("empty turnId"))?;
        self.active = Some(OwnedTurn { thread, id });
        self.run_ordinal = self.run_ordinal.saturating_add(1);
        self.state = MuseSessionState::Waiting;
        self.compacting = compact;
        self.items.clear();
        Ok(())
    }
    pub fn item(&self, id: &str) -> Option<&Value> {
        self.items.get(id)
    }
    pub fn can_relaunch(&self) -> bool {
        self.relaunchable
    }

    /// Takes the terminal failure output produced when `handle_frame` tripped `fail_host`
    /// while returning `Err(...)`.
    pub fn take_pending_failure(&mut self) -> Option<SessionOutput> {
        self.pending_failure.take()
    }

    fn record_failure(&mut self, output: SessionOutput) {
        if !output.events.is_empty() || !output.outbound.is_empty() || output.relaunch {
            self.pending_failure = Some(output);
        }
    }

    pub fn initialize(&mut self, read_only: bool) -> Result<Outbound, Error> {
        if self.initialized || !self.pending.is_empty() || self.state != MuseSessionState::Ready {
            return Err(Error::InvalidState("host is not awaiting initialization"));
        }
        self.read_only = read_only;
        let call = msp_codec::initialize(self.allocate_id()?, read_only);
        Ok(self.track(call))
    }

    pub(crate) fn allocate_id(&mut self) -> Result<u64, Error> {
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(Error::InvalidState("exhausted RPC ids"))?;
        Ok(self.next_id)
    }

    pub(crate) fn track(&mut self, call: Outbound) -> Outbound {
        self.pending.insert(
            self.next_id,
            Pending {
                deadline: Instant::now() + call.timeout,
                attempts: 1,
                call: call.clone(),
            },
        );
        call
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.pending.values().map(|p| p.deadline).min()
    }

    pub fn expire(&mut self, epoch: u64, now: Instant) -> SessionOutput {
        if epoch == self.epoch && self.next_deadline().is_some_and(|d| now >= d) {
            return self.fail_host(epoch, "Muse request timed out");
        }
        SessionOutput::default()
    }

    pub fn fail_host(&mut self, epoch: u64, reason: &str) -> SessionOutput {
        let mut output = SessionOutput::default();
        if epoch != self.epoch || self.state == MuseSessionState::Error {
            return output;
        }
        self.relaunchable = self.active.is_none() && self.epoch < u64::MAX;
        self.epoch = self.epoch.saturating_add(1);
        self.state = MuseSessionState::Error;
        self.pending.clear();
        self.approvals.clear();
        self.questions.clear();
        self.initialized = false;
        output.relaunch = self.relaunchable;
        if let Some(turn) = self.active.take() {
            output
                .events
                .push(self.terminal_failure(&turn, reason, true));
        } else {
            output.events.push(Event::ProviderSessionUpdated {
                driver: "muse".into(),
                provider_session: json!({
                    "sessionId":self.session_id,"status":"error","lastError":reason
                }),
                extra: Default::default(),
            });
        }
        output
    }

    pub fn relaunch(&mut self) -> Result<Outbound, Error> {
        if !self.relaunchable {
            return Err(Error::InvalidState("host is not relaunchable"));
        }
        self.reset_host();
        self.initialize(self.read_only)
    }

    fn reset_host(&mut self) {
        *self = Self {
            epoch: self.epoch,
            read_only: self.read_only,
            replay: self.replay,
            run_ordinal: self.run_ordinal,
            ..Self::default()
        };
    }

    /// Processes one inbound MSP frame for `epoch`. When a protocol or startup error trips
    /// `fail_host`, the resulting terminal event output is retained for `take_pending_failure`.
    pub fn handle_frame(&mut self, epoch: u64, raw: &Value) -> Result<SessionOutput, Error> {
        if epoch != self.epoch {
            return Ok(SessionOutput::default());
        }
        if self.state == MuseSessionState::Error {
            // Inbound-only transcripts omit the outgoing initialize request.
            if !self.replay || !self.relaunchable || raw.pointer("/result/schema").is_none() {
                return Ok(SessionOutput::default());
            }
            self.reset_host();
        }
        let result = self.receive(raw);
        if matches!(&result, Err(Error::MalformedFrame { .. })) {
            let failure = self.fail_host(epoch, "Muse protocol error");
            self.record_failure(failure);
        }
        result
    }

    fn receive(&mut self, raw: &Value) -> Result<SessionOutput, Error> {
        let mut output = SessionOutput::default();
        match msp_codec::parse_frame(raw)? {
            Inbound::ReverseRequest { id, method } => {
                output
                    .outbound
                    .push(msp_codec::reverse_response(id, method));
            }
            Inbound::Notification { method, params } => {
                self.notify(method, params, &mut output)?;
            }
            Inbound::Result { id, result } => {
                let pending = id.as_u64().and_then(|id| self.pending.remove(&id));
                if let Some(pending) = pending {
                    let frame = &pending.call.frame;
                    if let Some(echo) = result.get("commandId")
                        && frame["params"]["commandId"] != *echo
                    {
                        return Err(malformed("commandId echo mismatch"));
                    }
                    self.ack(
                        frame["method"].as_str().unwrap_or_default(),
                        &frame["params"],
                        result,
                        &mut output,
                    )?;
                } else if self.replay {
                    let method = if result.get("schema").is_some() {
                        "initialize"
                    } else if result.get("session").is_some() {
                        "session/start"
                    } else {
                        return Ok(output);
                    };
                    self.ack(method, &Value::Null, result, &mut output)?;
                }
            }
            Inbound::Error { id, error } => {
                let Some(mut pending) = id.as_u64().and_then(|id| self.pending.remove(&id)) else {
                    return Ok(output);
                };
                let retry = matches!(
                    (error["code"].as_i64(), error["data"]["kind"].as_str()),
                    (Some(-32001), Some("overloaded")) | (Some(-32031), Some("backpressured"))
                );
                if retry && pending.attempts < pending.call.max_attempts {
                    let id = self.allocate_id()?;
                    pending.attempts += 1;
                    pending.call.frame["id"] = json!(id);
                    output.outbound.push(pending.call.frame.clone());
                    self.pending.insert(id, pending);
                } else {
                    let frame = &pending.call.frame;
                    let method = frame["method"].as_str().unwrap_or_default();
                    let message = error["message"].as_str().unwrap_or("RPC error");
                    match method {
                        "initialize" | "session/start" | "session/resume" => {
                            let failure = self.fail_host(self.epoch, message);
                            self.record_failure(failure);
                        }
                        "turn/start" | "session/compact"
                            if frame["params"]["commandId"].as_str() == self.active_turn() =>
                        {
                            self.stop();
                        }
                        "turn/interrupt"
                            if frame["params"]["turnId"].as_str() == self.active_turn() =>
                        {
                            self.interrupted = false;
                        }
                        _ => {}
                    }
                    return Err(Error::Remote {
                        method: method.into(),
                        message: message.into(),
                    });
                }
            }
        }
        Ok(output)
    }

    pub(crate) fn stop(&mut self) {
        self.active = None;
        self.interrupted = false;
        self.compacting = false;
        self.approvals
            .retain(|_, a| a.get("subagentOrigin").is_some());
        self.questions.clear();
        self.state = MuseSessionState::Stopped;
    }

    fn ack(
        &mut self,
        method: &str,
        params: &Value,
        result: &Value,
        output: &mut SessionOutput,
    ) -> Result<(), Error> {
        match method {
            "initialize" => {
                msp_codec::validate_initialize_result(result)?;
                self.initialized = true;
                self.session_mcp = !self.read_only
                    && result["grantedCapabilities"]
                        .as_array()
                        .is_some_and(|list| list.iter().any(|v| v == "sessionMcp"));
                output
                    .outbound
                    .push(json!({"jsonrpc":"2.0","method":"initialized"}));
            }
            "session/start" | "session/resume" | "session/read" => {
                let session = &result["session"];
                let id = field(session, "sessionId")?;
                if self
                    .session_id
                    .as_deref()
                    .is_some_and(|expected| expected != id)
                    || result["history"]["noneReason"] == "projectionUnavailable"
                {
                    return Err(malformed(
                        "unexpected session identity or unavailable projection",
                    ));
                }
                self.session_id = Some(id.into());
                if method != "session/read" {
                    self.state = MuseSessionState::Ready;
                }
                output.events.push(Event::ProviderThreadUpdated {
                    driver: "muse".into(),
                    provider_thread: session.clone(),
                    pending_background_work: None,
                    session_scoped: None,
                    retained_native_turn_ids: None,
                    extra: Default::default(),
                });
            }
            "turn/start" | "turn/steer" => {
                let key = if method == "turn/start" {
                    "commandId"
                } else {
                    "expectedTurnId"
                };
                if Some(field(result, "turnId")?) != params[key].as_str() {
                    return Err(malformed("Muse admitted a different turn"));
                }
            }
            "session/compact"
                if self.compacting && self.active_turn() == params["commandId"].as_str() =>
            {
                if result["status"] == "accepted" {
                    self.state = MuseSessionState::Running;
                } else if let Some(turn) = &self.active {
                    let message = result["reason"]
                        .as_str()
                        .unwrap_or("Muse declined compaction");
                    output
                        .events
                        .push(self.terminal_failure(turn, message, false));
                    self.stop();
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub(crate) fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, Error> {
    value[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| malformed(format!("missing or invalid {key}")))
}
