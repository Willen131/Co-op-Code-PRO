//! Normalize session, interaction, item, and turn notifications.
//! Route before mutation and apply deltas only to in-progress items.

use crate::{
    MuseProviderError as Error, MuseSessionMachine, MuseSessionState as State, SessionOutput,
    malformed,
    session::{OwnedTurn, field},
};
use coop_provider_core::{
    ProviderAdapterEvent as Event, ProviderFailure, ProviderFailureClass, ThreadDisposition,
    TurnTerminalSuccessStatus as Success,
};
use serde_json::{Value, json};

impl MuseSessionMachine {
    pub(crate) fn notify(
        &mut self,
        method: &str,
        p: &Value,
        output: &mut SessionOutput,
    ) -> Result<(), Error> {
        let driver = String::from("muse");
        let extra = serde_json::Map::from_iter([("method".into(), json!(method))]);
        if !self.replay
            && matches!(
                method,
                "usage/changed" | "session/contextUsage" | "session/tokenUsage"
            )
            && p.get("turnId")
                .is_some_and(|id| id.as_str() != self.active_turn())
        {
            return Ok(());
        }
        if method == "usage/changed" {
            // Host-wide usage may omit sessionId. Only a live, owned turn
            // can claim it, and an explicit session must match that owner.
            if !self.replay
                && (self.active_turn().is_none()
                    || p.get("sessionId")
                        .is_some_and(|id| id.as_str() != self.session_id.as_deref()))
            {
                return Ok(());
            }
            output.events.push(Event::ProviderSessionUpdated {
                driver,
                provider_session: p.clone(),
                extra,
            });
            return Ok(());
        }
        if self.replay && self.session_id.is_none() && p.get("sessionId").is_some() {
            self.session_id = Some(field(p, "sessionId")?.into());
        }
        if self.session_id.is_none() || self.session_id.as_deref() != p["sessionId"].as_str() {
            return Ok(());
        }
        match method {
            "view/gap" => {
                *output = self.fail_host(
                    self.host_epoch(),
                    "Muse delivery gap requires session recovery",
                );
                return Ok(());
            }
            "session/contextUsage" | "session/tokenUsage" => {
                output.events.push(Event::ProviderSessionUpdated {
                    driver,
                    provider_session: p.clone(),
                    extra,
                });
                return Ok(());
            }
            "session/todoListChanged" => {
                output.events.push(Event::PlanUpdated {
                    driver,
                    plan: p.clone(),
                    observed_at: None,
                    extra,
                });
                return Ok(());
            }
            _ => {}
        }

        if self.replay && self.active.is_none() && method == "turn/started" {
            self.begin(field(p, "turnId")?, false)?;
        }
        let child = method.starts_with("approval/") && p["subagentOrigin"].is_object();
        if child && self.active_turn().is_none() {
            return Ok(());
        }
        let compact_item = self.compacting && p["item"]["kind"] == "compaction";
        if !child && !compact_item {
            let Some(owner) = self.active_turn() else {
                return Ok(());
            };
            if [p["turnId"].as_str(), p["item"]["turnId"].as_str()]
                .into_iter()
                .flatten()
                .any(|id| id != owner)
            {
                return Ok(());
            }
        }

        match method {
            "turn/started" | "turn/retryScheduled" | "turn/modelRetryScheduled" => {
                field(p, "turnId")?;
                if method == "turn/started" {
                    self.state = State::Running;
                }
                output.events.push(Event::ProviderTurnUpdated {
                    driver,
                    thread_id: None,
                    provider_turn: p.clone(),
                    retained_runtime_request_ids: None,
                    extra,
                });
            }
            "turn/completed" => {
                field(p, "turnId")?;
                let terminal = field(p, "terminal")?;
                let reason = p["error"]["message"]
                    .as_str()
                    .or_else(|| p["reason"].as_str());
                self.finish(terminal, reason, p, output);
            }
            "item/started" | "item/updated" | "item/completed" | "item/delta" => {
                let item = if method == "item/delta" {
                    self.delta(p)?
                } else {
                    self.snapshot(&p["item"])?
                };
                if let Some(item) = item {
                    output.events.push(Event::TurnItemUpdated {
                        driver,
                        turn_item: item.clone(),
                        session_scoped: None,
                        extra,
                    });
                    if compact_item && method == "item/completed" {
                        self.finish(
                            field(&p["item"], "status")?,
                            p["item"]["failureReason"].as_str(),
                            &p["item"],
                            output,
                        );
                    }
                }
            }
            "approval/requested"
            | "approval/updated"
            | "approval/resolved"
            | "userInput/requested"
            | "userInput/settled" => {
                if let Some(runtime_request) = self.interaction(method, p)? {
                    output.events.push(Event::RuntimeRequestUpdated {
                        driver,
                        thread_id: None,
                        runtime_request,
                        extra,
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn interaction(&mut self, method: &str, params: &Value) -> Result<Option<Value>, Error> {
        let approval = method.starts_with("approval/");
        let id = field(
            params,
            if approval {
                "approvalId"
            } else {
                "userInputId"
            },
        )?;
        let pending = if approval {
            &mut self.approvals
        } else {
            &mut self.questions
        };
        let mut request = params.clone();
        let status = match method {
            "approval/resolved" | "userInput/settled" => {
                if pending.remove(id).is_none() {
                    return Ok(None);
                }
                "resolved"
            }
            _ => {
                if method == "approval/updated" && !pending.contains_key(id) {
                    return Ok(None);
                }
                if approval {
                    let requirement = &params["currentRequirementId"];
                    if field(requirement, "approvalId")? != id
                        || !requirement["sourceIndex"].is_i64()
                        || !params["availableChoices"].is_array()
                    {
                        return Err(malformed("invalid approval requirement or choices"));
                    }
                } else if !params["questions"].is_array() {
                    return Err(malformed("invalid user input questions"));
                }
                pending.insert(id.into(), params.clone());
                "pending"
            }
        };
        request["status"] = json!(status);
        request["type"] = json!(if approval { "approval" } else { "question" });
        Ok(Some(request))
    }

    fn snapshot(&mut self, item: &Value) -> Result<Option<&Value>, Error> {
        let id = field(item, "itemId")?;
        let revision = item["revision"]
            .as_u64()
            .filter(|v| *v > 0)
            .ok_or_else(|| malformed("invalid item revision"))?;
        if self
            .items
            .get(id)
            .and_then(|v| v["revision"].as_u64())
            .is_some_and(|v| v >= revision)
        {
            return Ok(None);
        }
        field(item, "kind")?;
        field(item, "status")?;
        if ["text", "visibleOutput"]
            .iter()
            .any(|k| item.get(*k).is_some_and(|v| !v.is_string()))
            || item.get("summary").is_some_and(|v| {
                !v.as_array()
                    .is_some_and(|list| list.iter().all(Value::is_string))
            })
        {
            return Err(malformed("invalid item text or summary"));
        }
        self.items.insert(id.into(), item.clone());
        Ok(self.items.get(id))
    }

    fn delta(&mut self, params: &Value) -> Result<Option<&Value>, Error> {
        let id = field(params, "itemId")?;
        let delta = params["delta"]
            .as_str()
            .ok_or_else(|| malformed("invalid item delta"))?;
        let Some(item) = self.items.get_mut(id) else {
            return Ok(None);
        };
        if item["status"] != "inProgress" {
            return Ok(None);
        }
        let field = match params.get("field") {
            None => "text",
            Some(Value::String(s)) => s,
            _ => return Err(malformed("invalid delta field")),
        };
        let target = match field {
            "text" => &mut item["text"],
            "output" | "visibleOutput" => &mut item["visibleOutput"],
            _ => {
                let Some(index) = field
                    .strip_prefix("summary.")
                    .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|i| *i < 100)
                else {
                    return Ok(None);
                };
                if item.get("summary").is_none() {
                    item["summary"] = json!([]);
                }
                let parts = item["summary"]
                    .as_array_mut()
                    .ok_or_else(|| malformed("invalid summary"))?;
                if parts.len() <= index {
                    parts.resize(index + 1, Value::Null);
                }
                &mut parts[index]
            }
        };
        match target {
            Value::String(current) => current.push_str(delta),
            Value::Null => *target = json!(delta),
            _ => return Err(malformed("delta requires a string field")),
        }
        Ok(Some(item))
    }

    fn finish(
        &mut self,
        terminal: &str,
        reason: Option<&str>,
        raw: &Value,
        output: &mut SessionOutput,
    ) {
        let Some(turn) = &self.active else {
            return;
        };
        let status = match terminal {
            "completed" => Some(Success::Completed),
            "cancelled" if self.interrupted => Some(Success::Interrupted),
            "cancelled" => Some(Success::Cancelled),
            _ => None,
        };
        output.events.push(if let Some(status) = status {
            Event::TurnTerminalCompleted {
                driver: "muse".into(),
                provider_thread_id: turn.thread.clone(),
                provider_turn_id: turn.id.clone(),
                run_ordinal: self.run_ordinal,
                status,
                reason: reason.map(String::from),
                thread_disposition: ThreadDisposition::Reusable,
                retained_runtime_request_ids: None,
                extra: Default::default(),
            }
        } else {
            self.terminal_failure(turn, reason.unwrap_or("Muse turn failed"), false, raw)
        });
        self.stop();
    }

    pub(crate) fn terminal_failure(
        &self,
        turn: &OwnedTurn,
        message: &str,
        broken: bool,
        raw: &Value,
    ) -> Event {
        Event::TurnTerminalFailed {
            driver: "muse".into(),
            provider_thread_id: turn.thread.clone(),
            provider_turn_id: turn.id.clone(),
            run_ordinal: self.run_ordinal,
            failure_item_ordinal: self.items.len() as u64 + 1,
            failure: ProviderFailure {
                class: if broken {
                    ProviderFailureClass::TransportError
                } else {
                    ProviderFailureClass::ProviderError
                },
                message: message.into(),
                code: None,
                retryable: None,
                reset_at: None,
            }
            .classify(raw),
            retry: None,
            retry_started_at: None,
            thread_disposition: if broken {
                ThreadDisposition::Broken
            } else {
                ThreadDisposition::Reusable
            },
            child_turns_continue: None,
            retained_runtime_request_ids: None,
            extra: Default::default(),
        }
    }
}
