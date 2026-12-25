use super::*;
use crate::cdp_transport::{EVALUATE_LIMIT, SNAPSHOT_LIMIT, bounded};

impl<H: BrowserHost> TabEngine<H> {
    /// Trusted desktop invocation. Agent requests enter through tool() only.
    pub fn ipc(
        &mut self,
        thread: &str,
        id: &str,
        profile: Profile,
        op: Ipc,
        args: Value,
    ) -> Result<Value> {
        use Ipc::*;
        if op.is_push() {
            return Err(PoolError::Invalid);
        }
        if matches!(
            op,
            SetForwardedShortcuts
                | GetConfig
                | ImportSources
                | ImportCookies
                | ClearCache
                | ClearCookies
                | RevealArtifact
                | CopyArtifact
                | RecordingSave
        ) {
            return self.host.ipc(id, op, args);
        }
        if op == CreateTab {
            if let Some(existing) = self.sessions.get(id) {
                if existing.thread != thread || existing.profile != profile {
                    return Err(PoolError::Denied);
                }
                return Ok(json!({"tabId":id,"generation":self.generation(id)?}));
            }
            return self.create(id, thread, profile, false, &args);
        }
        if self.session(id)?.thread != thread
            || self.session(id)?.profile.environment != profile.environment
        {
            return Err(PoolError::Denied);
        }
        if op == CloseTab {
            return self.close(id);
        }
        self.touch(id)?;
        if matches!(op, RecordingStart | RecordingStop) {
            return self.record(id, op == RecordingStart, &args);
        }
        if matches!(
            op,
            RegisterWebview | Navigate | GoBack | GoForward | Refresh | HardReload
        ) {
            self.invalidate(id)?;
        }
        let mut pins = self.session(id)?.pins;
        match op {
            SetShown => pins.visible = args["shown"].as_bool().ok_or(PoolError::Invalid)?,
            SetCaptureDrawn => pins.capture = args["drawn"].as_bool().ok_or(PoolError::Invalid)?,
            PipOpen => pins.picture_in_picture = true,
            PipClose => pins.picture_in_picture = false,
            _ => {}
        }
        let result = self.host.ipc(id, op, args)?;
        self.set_activity(id, pins)?;
        Ok(result)
    }

    pub fn push(&mut self, id: &str, generation: u64, op: Ipc, args: Value) -> Result<Value> {
        if !op.is_push() {
            return Err(PoolError::Invalid);
        }
        self.pool.current(id, generation).ok_or(PoolError::Stale)?;
        if op == Ipc::PointerEvent {
            self.touch(id)?;
        }
        self.host.ipc(id, op, args)
    }

    fn list(&self, thread: &str, environment: &str, args: &Value) -> Result<Value> {
        let mut ids = self
            .sessions
            .iter()
            .filter(|(_, s)| s.thread == thread && s.profile.environment == environment)
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        let offset = match args.get("cursor") {
            None => 0,
            Some(v) => v
                .as_str()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or(PoolError::Invalid)?,
        };
        if offset > ids.len() {
            return Err(PoolError::Invalid);
        }
        let count = args
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(20, |n| n.clamp(1, 100)) as usize;
        let end = (offset + count).min(ids.len());
        Ok(json!({"tabs":&ids[offset..end],"revision":self.revision,
            "nextCursor":(end<ids.len()).then(||end.to_string())}))
    }

    fn resolve(&self, id: &str, args: &mut Value) -> Result<()> {
        if args.get("selector").is_some() && args.get("locator").is_some() {
            return Err(PoolError::Invalid);
        }
        for key in ["locator", "selector", "source", "target"] {
            let Some(loc) = args.get(key).and_then(Value::as_str) else {
                continue;
            };
            if loc.contains("aria-ref=") {
                let native = loc
                    .strip_prefix("aria-ref=")
                    .and_then(|token| self.pool.resolve_ref(id, token))
                    .ok_or(PoolError::Stale)?;
                args[key] = format!("aria-ref={native}").into();
            }
        }
        Ok(())
    }

    fn snapshot(&mut self, id: &str, args: Value) -> Result<Value> {
        let generation = self.invalidate(id)?;
        let mut result = self.host.automate(id, Tool::PreviewSnapshot, args)?;
        let mut tree = result["tree"].as_str().ok_or(PoolError::Invalid)?;
        let mut output = String::new();
        let mut refs = Vec::new();
        while let Some((prefix, remaining)) = tree.split_once("[ref=") {
            output.push_str(prefix);
            let (native, rest) = remaining.split_once(']').ok_or(PoolError::Invalid)?;
            let token = AriaRefToken::new(generation, native).ok_or(PoolError::Invalid)?;
            output.push_str("[ref=");
            output.push_str(token.as_str());
            output.push(']');
            refs.push(native.to_owned());
            tree = rest;
        }
        output.push_str(tree);
        result["tree"] = output.into();
        let result = bounded(result, SNAPSHOT_LIMIT)?;
        for native in refs {
            self.pool
                .publish_ref(id, generation, &native)
                .ok_or(PoolError::Stale)?;
        }
        Ok(result)
    }

    /// Thread and tab identity are resolved by the broker, never from untrusted tool arguments.
    pub fn tool(
        &mut self,
        thread: &str,
        id: &str,
        profile: Profile,
        op: Tool,
        mut args: Value,
    ) -> Result<Value> {
        use Tool::*;
        if !args.is_object() || thread.is_empty() {
            return Err(PoolError::Invalid);
        }
        if op == CoopPreviewList {
            return self.list(thread, &profile.environment, &args);
        }
        if op == PreviewOpen && !self.sessions.contains_key(id) {
            return self.create(id, thread, profile, true, &args);
        }
        let session = self.session(id)?;
        if session.thread != thread || session.profile.environment != profile.environment {
            return Err(PoolError::Denied);
        }
        let action = match op {
            PreviewStatus => TabAction::Status,
            PreviewWaitFor => TabAction::SnapshotOrWait,
            PreviewSnapshot if args["save"] != true => TabAction::SnapshotOrWait,
            PreviewDialog => TabAction::ResolveDialog,
            CoopPreviewClose => TabAction::Close,
            _ => TabAction::Mutate,
        };
        if !session.control(thread).allows(action, session.pins.dialog) {
            return Err(PoolError::Denied);
        }
        if op == PreviewOpen
            && (session.profile != profile
                || session.agent.as_deref() != Some(thread)
                || args["reuse"] == false)
        {
            return Err(PoolError::Denied);
        }
        if op == CoopPreviewClose {
            return self.close(id);
        }
        if op == PreviewStatus {
            let control = match session.owner() {
                Ownership::HumanControlled(_) => "human",
                Ownership::AgentOwned(_) => "agent",
                Ownership::Unclaimed => "unclaimed",
            };
            let mut data = self.host.automate(id, op, args)?;
            if !data.is_object() {
                return Err(PoolError::Invalid);
            }
            data["control"] = json!({"owner":control,"generation":self.generation(id)?});
            return Ok(data);
        }
        self.touch(id)?;
        match op {
            PreviewAct | PreviewWaitFor => {
                self.resolve(id, &mut args)?;
                if op == PreviewWaitFor
                    && !["selector", "locator", "text", "urlIncludes"]
                        .iter()
                        .any(|key| args[key].as_str().is_some_and(|s| !s.trim().is_empty()))
                {
                    return Err(PoolError::Invalid);
                }
                if op == PreviewAct
                    && !matches!(
                        args["action"].as_str(),
                        Some(
                            "click"
                                | "type"
                                | "hover"
                                | "select"
                                | "drag"
                                | "upload"
                                | "press"
                                | "scroll"
                        )
                    )
                {
                    return Err(PoolError::Invalid);
                }
            }
            PreviewResize => args["setting"] = viewport(&args).ok_or(PoolError::Invalid)?,
            PreviewSetAppearance
                if !matches!(
                    args["colorScheme"].as_str(),
                    Some("light" | "dark" | "system")
                ) =>
            {
                return Err(PoolError::Invalid);
            }
            PreviewNavigate | PreviewOpen | PreviewDialog => {
                self.invalidate(id)?;
            }
            PreviewSnapshot => return self.snapshot(id, args),
            PreviewEvaluate => {
                if !args["expression"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.len() <= 64000)
                {
                    return Err(PoolError::Invalid);
                }
                return Ok(bounded(self.host.automate(id, op, args)?, EVALUATE_LIMIT)?);
            }
            PreviewRecordingStart | PreviewRecordingStop => {
                return self.record(id, op == PreviewRecordingStart, &args);
            }
            _ => {}
        }
        let result = self.host.automate(id, op, args)?;
        if op == PreviewDialog {
            self.sessions
                .get_mut(id)
                .ok_or(PoolError::Stale)?
                .pins
                .dialog = false;
        }
        Ok(result)
    }
}
