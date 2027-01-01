//! One stable plan artifact and timeline row per native plan.
use super::*;
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub(crate) struct PlanStep {
    id: Option<String>,
    text: String,
    status: &'static str,
    subtitle: Option<String>,
}

impl PlanStep {
    pub(crate) fn new(text: &str, status: &str) -> Self {
        let status = match status.trim().to_ascii_lowercase().as_str() {
            "completed" | "done" | "finished" | "success" => "completed",
            "failed" | "error" => "failed",
            "cancelled" | "canceled" | "interrupted" | "stopped" => "stopped",
            "in_progress" | "in-progress" | "inprogress" | "running" | "active" => "running",
            _ => "pending",
        };
        Self {
            id: None,
            text: text.trim().to_owned(),
            status,
            subtitle: None,
        }
    }

    pub(crate) fn parse(raw: &Value) -> Option<Self> {
        let string = |key: &str| raw[key].as_str().map(str::trim).filter(|s| !s.is_empty());
        let text = ["text", "step", "content", "subject", "title", "description"]
            .iter()
            .find_map(|key| string(key))
            .or_else(|| raw.as_str())?;
        let mut step = Self::new(text, string("status").unwrap_or("pending"));
        step.id = string("id").or_else(|| string("taskId")).map(str::to_owned);
        step.subtitle = string("subtitle")
            .or_else(|| string("priority"))
            .map(str::to_owned);
        (!step.text.is_empty()).then_some(step)
    }

    fn wire(self, index: usize) -> Value {
        let id = self.id.unwrap_or_else(|| format!("step-{index}"));
        let mut step = json!({"id":id,"text":self.text,"status":self.status});
        if let Some(subtitle) = self.subtitle {
            step["subtitle"] = json!(subtitle);
        }
        step
    }
}

pub(super) struct Plan {
    artifact: Value,
    item: Value,
}

impl Plan {
    fn pair(&self) -> [(&'static str, Value); 2] {
        [
            ("plan.updated", self.artifact.clone()),
            ("turn-item.updated", self.item.clone()),
        ]
    }

    pub(super) fn close(&self, status: &str, now: &str) -> Option<[(&'static str, Value); 2]> {
        if self.item["status"] != "running" {
            return None;
        }
        let mut pair = self.pair();
        let proposed = self.item["type"] == "proposed_plan";
        let [(_, plan), (_, item)] = &mut pair;
        if proposed {
            plan["status"] = json!(if status == "completed" {
                "active"
            } else {
                "superseded"
            });
        } else {
            crate::event_sink::recovery::close_todo(plan, status);
        }
        plan["updatedAt"] = json!(now);
        let steps = plan.get("steps").cloned();
        if let Some(steps) = steps {
            item["steps"] = steps;
        }
        if proposed {
            item["streaming"] = json!(false);
        }
        item["status"] = json!(
            if !proposed && plan["status"] == "active" && status == "completed" {
                "interrupted"
            } else {
                status
            }
        );
        item["completedAt"] = json!(now);
        item["updatedAt"] = json!(now);
        Some(pair)
    }
}

pub(super) type Plans = HashMap<String, Plan>;

impl Turn<'_> {
    fn plan(&mut self, key: &str, kind: &str, now: &str) -> ExecResult<&mut Plan> {
        if !self.plans.contains_key(key) {
            if self.plans.len() >= 128 || key.len() > 1024 {
                return Err("too many provider plans or invalid plan id".into());
            }
            let (_, ordinal) = self
                .item_position(None)
                .map_err(|_| "cannot read plan position")?;
            let id = format!("plan:{}:{}", self.nonce, self.plans.len());
            let mut item = self.base_item(&format!("item:{id}"), ordinal, now);
            item["planId"] = json!(id);
            item["type"] = json!(kind);
            let artifact = json!({
                "id":id,"threadId":self.job.thread,"runId":self.job.run["id"],
                "nodeId":self.job.node["id"],"kind":kind
            });
            self.plans.insert(key.to_owned(), Plan { artifact, item });
        }
        self.plans
            .get_mut(key)
            .ok_or_else(|| "missing provider plan".into())
    }

    async fn commit_plan(&mut self, key: &str, now: String, done: bool) -> ExecResult {
        self.job.watchdog.touch_activity();
        let plan = self.plans.get_mut(key).ok_or("missing plan")?;
        plan.item["updatedAt"] = json!(now);
        plan.artifact["updatedAt"] = json!(now);
        plan.item["status"] = json!(if done { "completed" } else { "running" });
        plan.item["completedAt"] = json!(done.then_some(&now));
        let pair = plan.pair();
        let batch = self.batch("plan", now, pair);
        self.sink
            .commit_command(batch)
            .await
            .map_err(|_| "cannot persist provider plan")?;
        self.meaningful_progress = true;
        Ok(())
    }

    pub(crate) async fn upsert_todo_plan(
        &mut self,
        native_id: &str,
        steps: Vec<PlanStep>,
        explanation: Option<&str>,
        status: Option<&str>,
    ) -> ExecResult {
        let key = format!("todo:{native_id}");
        let steps: Vec<_> = steps
            .into_iter()
            .filter(|s| !s.text.is_empty())
            .enumerate()
            .map(|(i, step)| step.wire(i))
            .collect();
        if steps.is_empty() && !self.plans.contains_key(&key) {
            return Ok(());
        }
        self.finish_active_messages().await?;
        self.complete_reasoning(None).await?;
        let done = !steps.is_empty() && steps.iter().all(|s| s["status"] == "completed");
        let now = super::super::steering::chrono_iso_now(self.sink);
        let plan = self.plan(&key, "todo_list", &now)?;
        plan.artifact["status"] = json!(if steps.is_empty()
            || matches!(status, Some("cancelled" | "canceled" | "superseded"))
        {
            "superseded"
        } else if done {
            "completed"
        } else {
            "active"
        });
        let closed = plan.artifact["status"] != "active";
        plan.artifact["steps"] = Value::Array(steps);
        if plan.artifact["status"] == "superseded" {
            crate::event_sink::recovery::close_todo(&mut plan.artifact, "cancelled");
        }
        plan.item["steps"] = plan.artifact["steps"].clone();
        if let Some(text) = explanation {
            plan.artifact["explanation"] = json!(text);
            plan.item["explanation"] = json!(text);
        }
        self.commit_plan(&key, now, closed).await
    }

    pub(crate) async fn upsert_proposed_plan(
        &mut self,
        native_id: &str,
        markdown: &str,
        done: bool,
    ) -> ExecResult {
        let key = format!("proposal:{native_id}");
        self.finish_active_messages().await?;
        self.complete_reasoning(None).await?;
        let now = super::super::steering::chrono_iso_now(self.sink);
        let plan = self.plan(&key, "proposed_plan", &now)?;
        let had_text = plan.item["markdown"]
            .as_str()
            .is_some_and(|s| !s.trim_start().is_empty());
        plan.artifact["status"] = json!(if done { "active" } else { "draft" });
        plan.artifact["markdown"] = json!(markdown);
        plan.item["markdown"] = json!(markdown);
        plan.item["streaming"] = json!(!done);
        self.nonempty_proposals = self.nonempty_proposals - usize::from(had_text)
            + usize::from(!markdown.trim_start().is_empty());
        self.commit_plan(&key, now, done).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_match_the_wire_schema_and_interrupted_work_is_not_marked_done()
    -> Result<(), &'static str> {
        let step = PlanStep::parse(
            &json!({"content":" inspect ","status":"in_progress","priority":"high"}),
        )
        .ok_or("missing step")?
        .wire(0);
        assert_eq!(
            step,
            json!({"id":"step-0","text":"inspect","status":"running","subtitle":"high"})
        );
        assert!(PlanStep::parse(&json!({"text":"  "})).is_none());
        for status in ["cancelled", "canceled", "interrupted", "stopped"] {
            assert_eq!(PlanStep::new("Build", status).wire(0)["status"], "stopped");
        }
        let plan = Plan {
            artifact: json!({"status":"active","steps":[step]}),
            item: json!({"type":"todo_list","status":"running","steps":[step]}),
        };
        let pair = plan
            .close("interrupted", "now")
            .ok_or("missing final plan")?;
        assert_eq!(pair[0].1["status"], "active");
        assert_eq!(pair[1].1["status"], "interrupted");
        assert_eq!(pair[0].1["steps"][0]["status"], "pending");
        assert_eq!(pair[0].1["steps"], pair[1].1["steps"]);
        Ok(())
    }

    #[test]
    fn closing_a_turn_only_pauses_unfinished_work() -> Result<(), &'static str> {
        let completed = json!({"id":"one","text":"Read","status":"completed",
            "durationAnchorAt":"2026-01-01T10:00:00Z","durationMs":123});
        let failed = json!({"id":"two","text":"Build","status":"failed","durationMs":67});
        let plan = Plan {
            artifact: json!({"status":"active","steps":[completed,failed,
                {"id":"three","text":"Fix","status":"running","durationAnchorAt":"before"},
                {"id":"four","text":"Verify","status":"pending","durationAnchorAt":"before"}]}),
            item: json!({"type":"todo_list","status":"running"}),
        };
        for terminal in ["completed", "interrupted", "failed", "cancelled"] {
            let [(_, artifact), (_, card)] = plan.close(terminal, "now").ok_or("missing close")?;
            assert_eq!(
                artifact["status"],
                if terminal == "cancelled" {
                    "superseded"
                } else {
                    "active"
                }
            );
            assert_eq!(
                card["status"],
                if terminal == "completed" {
                    "interrupted"
                } else {
                    terminal
                }
            );
            assert_eq!(card["completedAt"], "now");
            assert_eq!(card["steps"], artifact["steps"]);
            assert_eq!(card["steps"][0], completed);
            assert_eq!(card["steps"][1], failed);
            for index in [2, 3] {
                assert_eq!(card["steps"][index]["status"], "pending");
                assert!(card["steps"][index].get("durationAnchorAt").is_none());
            }
        }
        for (steps, status) in [(json!([]), "superseded"), (json!([completed]), "completed")] {
            let plan = Plan {
                artifact: json!({"status":"active","steps":steps}),
                item: json!({"type":"todo_list","status":"running"}),
            };
            assert_eq!(
                plan.close("completed", "now").ok_or("missing close")?[0].1["status"],
                status
            );
        }
        Ok(())
    }
}
