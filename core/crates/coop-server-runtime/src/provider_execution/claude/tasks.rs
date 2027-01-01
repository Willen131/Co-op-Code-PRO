//! TaskCreate assigns its stable task id in the tool result, after the first UI update.
use crate::provider_execution::events::PlanStep;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const MAX_TASKS: usize = 512;

#[derive(Default)]
pub(super) struct Tasks {
    entries: BTreeMap<usize, Value>,
    indices: HashMap<String, usize>,
    creates: HashMap<String, usize>,
    next: usize,
}

fn task_id(input: &Value) -> Option<String> {
    ["taskId", "id"]
        .into_iter()
        .find_map(|field| match &input[field] {
            Value::String(id) if !id.is_empty() => Some(id.clone()),
            Value::Number(id) => Some(id.to_string()),
            _ => None,
        })
}

fn created_id(output: &Value) -> Option<String> {
    if let Some(id) = task_id(output).or_else(|| task_id(&output["task"])) {
        return Some(id);
    }
    let text = output.as_str().or_else(|| output[0]["text"].as_str())?;
    let id = text
        .trim_start()
        .strip_prefix("Task #")?
        .split_whitespace()
        .next()?;
    id.parse::<u64>().ok().map(|n| n.to_string())
}

impl Tasks {
    pub(super) fn update(&mut self, name: &str, key: &str, input: &Value) -> Option<Vec<PlanStep>> {
        if name == "TodoWrite" {
            let rows = input["todos"].as_array()?;
            return Some(
                rows.iter()
                    .take(MAX_TASKS)
                    .filter_map(PlanStep::parse)
                    .collect(),
            );
        }
        if !matches!(name, "TaskCreate" | "TaskUpdate") {
            return None;
        }
        let creating = name == "TaskCreate";
        let id = task_id(input).or_else(|| creating.then(|| key.to_owned()))?;
        let old = self.indices.get(&id).copied();
        if input["status"] == "deleted" {
            self.indices.remove(&id);
            self.entries.remove(&old?);
            return Some(self.steps());
        }
        let subject = input["subject"]
            .as_str()
            .or_else(|| input["description"].as_str());
        if old.is_none() && (self.entries.len() >= MAX_TASKS || subject.is_none()) {
            return None;
        }
        let index = *self.indices.entry(id.clone()).or_insert_with(|| {
            self.next += 1;
            self.next
        });
        if creating {
            self.creates.insert(key.to_owned(), index);
        }
        let row = self
            .entries
            .entry(index)
            .or_insert_with(|| json!({"id":id}));
        if let Some(subject) = subject {
            row["subject"] = json!(subject);
        }
        if let Some(status) = input.get("status") {
            row["status"] = status.clone();
        }
        Some(self.steps())
    }

    pub(super) fn result(&mut self, key: &str, item: &Value) -> Option<Vec<PlanStep>> {
        let index = self.creates.remove(key)?;
        let row = self.entries.get_mut(&index)?;
        let old = row["id"].as_str()?;
        if item["is_error"] == true {
            self.indices.remove(old);
            self.entries.remove(&index);
            return Some(self.steps());
        }
        let id = created_id(&item["content"])?;
        if old == id || self.indices.contains_key(&id) {
            return None;
        }
        self.indices.remove(old);
        self.indices.insert(id.clone(), index);
        row["id"] = json!(id);
        Some(self.steps())
    }

    fn steps(&self) -> Vec<PlanStep> {
        self.entries.values().filter_map(PlanStep::parse).collect()
    }
}
