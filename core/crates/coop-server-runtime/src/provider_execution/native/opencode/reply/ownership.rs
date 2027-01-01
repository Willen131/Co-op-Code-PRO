use super::*;

impl Reply {
    // A subscription can already contain frames when the POST is sent. Inspect
    // the envelope before projection, including during cancellation and on
    // servers that omit executionID on execution.started / execution.ended.
    pub(in super::super) fn accept_v2_event(
        &mut self,
        session: &str,
        message: &str,
        resumed: bool,
        event: &Value,
    ) -> bool {
        let Some(kind) = event["type"].as_str() else {
            return false;
        };
        if rpc::OpenCode2Event::session_id(event) != Some(session) {
            return false;
        }
        let data = &event["data"];
        let start = kind == "session.execution.started";
        let terminal = rpc::OPENCODE_V2_EXECUTION_ENDS.contains(&kind);
        if !data.is_object() && !start && !terminal {
            return false;
        }
        let mut execution = None;
        let mut matched_input = false;
        let mut foreign_input = false;
        let mut replay = false;
        for scope in [
            event,
            data,
            &data["step"],
            &data["request"],
            &data["form"],
            &data["question"],
            &data["permission"],
        ]
        .into_iter()
        .filter(|scope| scope.is_object())
        .flat_map(|scope| [scope, &scope["_meta"]])
        {
            replay |=
                scope["isReplay"] == true || scope["replay"] == true || scope["is_replay"] == true;
            if let Some(input) = scope["inputID"].as_str().filter(|s| !s.is_empty()) {
                matched_input |= input == message;
                foreign_input |= input != message;
            }
            if let Some(id) = scope["executionID"].as_str().filter(|s| !s.is_empty()) {
                if id.len() > 1024 || execution.is_some_and(|other| other != id) {
                    return false;
                }
                execution = Some(id);
            }
        }
        if replay || foreign_input {
            // A subsequent delta or end may only repeat the execution ID.
            if let Some(id) = execution
                && self.execution.as_deref() != Some(id)
                && self.excluded_executions.len() < MAX_PARTS
            {
                self.excluded_executions.insert(id.to_owned());
            }
            return false;
        }
        let progress = kind.starts_with("session.text.")
            || kind.starts_with("session.reasoning.")
            || kind.starts_with("session.tool.")
            || kind.starts_with("session.step.")
            || kind.starts_with("session.compaction.")
            || matches!(
                kind,
                "permission.asked" | "form.created" | "form.asked" | "question.asked"
            );
        // A named execution's trailing frames do not identify a fresh
        // prompt. v2.6.6 can omit both identifiers, even on live output.
        if resumed
            && !self.started
            && !matched_input
            && (terminal || (execution.is_some() && !start && kind != "session.step.started"))
        {
            return false;
        }
        if resumed
            && start
            && matched_input
            && execution.is_none()
            && !self.confirmed_execution
            && let Some(previous) = self.execution.take()
            && self.excluded_executions.len() < MAX_PARTS
        {
            self.excluded_executions.insert(previous);
        }
        if let Some(id) = execution {
            if matched_input {
                self.excluded_executions.remove(id);
            } else if self.excluded_executions.contains(id) {
                return false;
            }
            if let Some(active) = self.execution.as_deref()
                && active != id
            {
                if self.confirmed_execution || !(matched_input || resumed && start) {
                    return false;
                }
                if self.excluded_executions.len() < MAX_PARTS {
                    self.excluded_executions.insert(active.to_owned());
                }
            }
            if start || progress || matched_input {
                if self.execution.as_deref() != Some(id) {
                    self.execution = Some(id.to_owned());
                }
                // A start without inputID stays tentative until the first
                // progress frame or explicit correlation with our prompt.
                self.confirmed_execution |= matched_input || progress;
            }
        }
        self.started |= start || progress || matched_input;
        true
    }
}
