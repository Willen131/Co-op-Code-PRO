//! Map provider requests and current interaction choices to MSP commands.
//! Only granted session MCP and server-offered approval choices are forwarded.

use crate::{
    MuseProviderError as Error, MuseSessionMachine, MuseSessionState as State, msp_codec::Outbound,
    session::field,
};
use coop_primitives::RuntimeMode;
use coop_provider_core::{ProviderTurnRequest, ResolvedAttachment};
use serde_json::{Value, json};

/// Maximum single image size encoded into an MSP `image` input block (20 MiB).
pub const MUSE_MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Returns `true` when `mime_type` is an image format supported by MSP `image` blocks.
pub fn is_muse_native_image_mime(mime_type: &str) -> bool {
    let normalized = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// Builds MSP `turn/start` / `turn/steer` `input` blocks from prompt text and `ResolvedAttachment`s.
pub fn build_muse_turn_input(
    prompt: &str,
    attachments: &[ResolvedAttachment],
) -> Result<Vec<Value>, Error> {
    let mut parts = Vec::new();
    if !prompt.is_empty() {
        parts.push(json!({ "type": "text", "text": prompt }));
    }
    for att in attachments {
        let normalized = att
            .mime_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !is_muse_native_image_mime(&normalized) {
            continue;
        }
        let meta = std::fs::metadata(&att.path).map_err(|err| Error::MalformedFrame {
            reason: format!("cannot read Muse image attachment `{}`: {err}", att.id),
        })?;
        if !meta.is_file() || meta.len() > MUSE_MAX_IMAGE_BYTES {
            return Err(Error::MalformedFrame {
                reason: format!("Muse image attachment `{}` exceeds size limit", att.id),
            });
        }
        let bytes = std::fs::read(&att.path).map_err(|err| Error::MalformedFrame {
            reason: format!("cannot read Muse image attachment `{}`: {err}", att.id),
        })?;
        parts.push(json!({
            "type": "image",
            "base64Data": encode_base64(&bytes),
            "mediaType": normalized,
        }));
    }
    if parts.is_empty() {
        parts.push(json!({ "type": "text", "text": prompt }));
    }
    Ok(parts)
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3f) as usize] as char } else { '=' });
    }
    out
}

impl MuseSessionMachine {
    pub fn start_session(
        &mut self,
        session_id: &str,
        command_id: &str,
        request: &ProviderTurnRequest,
    ) -> Result<Outbound, Error> {
        self.open_session(session_id, command_id, request, false)
    }

    pub fn resume_session(
        &mut self,
        session_id: &str,
        command_id: &str,
        request: &ProviderTurnRequest,
    ) -> Result<Outbound, Error> {
        self.open_session(session_id, command_id, request, true)
    }

    fn open_session(
        &mut self,
        session_id: &str,
        command_id: &str,
        request: &ProviderTurnRequest,
        resume: bool,
    ) -> Result<Outbound, Error> {
        if !self.initialized
            || self.session_id.is_some()
            || session_id.trim().is_empty()
            || request.read_only != self.read_only
        {
            return Err(Error::InvalidState("cannot open Muse session on this host"));
        }
        let full = request.runtime_mode == RuntimeMode::FullAccess && !self.read_only;
        let mut params = json!({
            "sessionId":session_id, "permissionProfile":if full { ":unrestricted" } else { ":ask-me" }
        });
        let method = if resume {
            params["excludeItems"] = json!(true);
            "session/resume"
        } else {
            params["providerId"] = json!("meta");
            params["workspaceRoot"] = json!(workspace(request)?);
            params["approvalMode"] = json!(if full { "allowAll" } else { "promptUnmatched" });
            if !request.model.is_empty() {
                params["modelId"] = json!(request.model);
            }
            "session/start"
        };
        if let Some(url) = &request.mcp_endpoint {
            if !self.session_mcp {
                return Err(Error::InvalidState("sessionMcp was not granted"));
            }
            let mut server = json!({"transport":"streamableHttp","mode":"optional","url":url});
            if let Some(token) = &request.mcp_auth_token {
                server["headers"] = json!({"Authorization":format!("Bearer {token}")});
            }
            params["config"] = json!({"mcpServers":{"coop-code":server}});
        }
        let call = Outbound::command(self.allocate_id()?, method, command_id, params)?;
        self.session_id = Some(session_id.into());
        self.state = State::Waiting;
        Ok(self.track(call))
    }

    pub fn read_session(&mut self) -> Result<Outbound, Error> {
        let id = self.allocate_id()?;
        let params = json!({"sessionId":self.open_id()?,"excludeItems":false});
        Ok(self.track(Outbound::request(id, "session/read", params)))
    }

    fn open_id(&self) -> Result<&str, Error> {
        if !self.initialized || (self.state == State::Waiting && self.active.is_none()) {
            return Err(Error::InvalidState("host or session is not ready"));
        }
        self.session_id
            .as_deref()
            .ok_or(Error::InvalidState("no Muse session"))
    }

    fn command(
        &mut self,
        method: &str,
        command_id: &str,
        mut params: Value,
    ) -> Result<Outbound, Error> {
        params["sessionId"] = json!(self.open_id()?);
        let call = Outbound::command(self.allocate_id()?, method, command_id, params)?;
        Ok(self.track(call))
    }

    pub fn start_turn(&mut self, request: &ProviderTurnRequest) -> Result<Outbound, Error> {
        if self.active.is_some() || request.read_only != self.read_only {
            return Err(Error::InvalidState(
                "turn already active or read-only mode mismatch",
            ));
        }
        let input = build_muse_turn_input(&request.prompt, &request.resolved_attachments())?;
        let mut params = json!({
            "input": input,
            "displayText":request.prompt,"workspaceRoots":[workspace(request)?],"ifBusy":"queue"
        });
        if let Some(Value::String(effort)) = request.options.get("reasoningEffort") {
            params["reasoningEffort"] = json!(effort);
        }
        let turn = request.turn_id.as_str();
        let call = self.command("turn/start", turn, params)?;
        self.begin(turn, false)?;
        Ok(call)
    }

    pub fn steer(&mut self, command_id: &str, input: Value) -> Result<Outbound, Error> {
        let turn = self
            .active_turn()
            .ok_or(Error::InvalidState("nothing to steer"))?;
        if self.compacting || !input.is_array() {
            return Err(Error::InvalidState("invalid steering input"));
        }
        self.command(
            "turn/steer",
            command_id,
            json!({"expectedTurnId":turn,"input":input}),
        )
    }

    pub fn interrupt(&mut self, command_id: &str) -> Result<Outbound, Error> {
        let turn = self
            .active_turn()
            .ok_or(Error::InvalidState("nothing to interrupt"))?;
        let call = self.command("turn/interrupt", command_id, json!({"turnId":turn}))?;
        self.interrupted = true;
        Ok(call)
    }

    pub fn compact(&mut self, command_id: &str) -> Result<Outbound, Error> {
        if self.active.is_some() {
            return Err(Error::InvalidState("turn already active"));
        }
        let call = self.command("session/compact", command_id, json!({}))?;
        self.begin(command_id, true)?;
        Ok(call)
    }

    pub fn approval_choice(&self, approval_id: &str, decision: &str) -> Option<&Value> {
        if self.read_only && matches!(decision, "accept" | "acceptForSession") {
            return None;
        }
        let choices = self.approvals.get(approval_id)?["availableChoices"].as_array()?;
        let choice = choices
            .iter()
            .filter_map(|choice| {
                let native = choice["decision"].as_str()?;
                let scope = choice["scope"].as_str().unwrap_or_default();
                let mapped = match native {
                    "approved" if scope.is_empty() || scope == "once" => "accept",
                    "approvedForSession" if scope.is_empty() || scope == "session" => {
                        "acceptForSession"
                    }
                    "approvedPolicyAmendment" if scope == "session" => "acceptForSession",
                    "denied" if scope.is_empty() || scope == "once" => "decline",
                    "abort" => "cancel",
                    _ => return None,
                };
                (mapped == decision).then_some((native.ends_with("PolicyAmendment"), choice))
            })
            .min_by_key(|(amendment, _)| *amendment)?
            .1;
        let id = field(choice, "choiceId").ok()?;
        (choices.iter().filter(|c| c["choiceId"] == id).count() == 1).then_some(choice)
    }

    pub fn decide_approval(
        &mut self,
        command_id: &str,
        approval_id: &str,
        decision: &str,
    ) -> Result<Outbound, Error> {
        let approval = self
            .approvals
            .get(approval_id)
            .ok_or(Error::InvalidState("unknown approval"))?;
        let choice = self
            .approval_choice(approval_id, decision)
            .or_else(|| match decision {
                "decline" => self.approval_choice(approval_id, "cancel"),
                "cancel" => self.approval_choice(approval_id, "decline"),
                _ => None,
            })
            .ok_or(Error::InvalidState("decision not offered"))?;
        let requirement = &approval["currentRequirementId"];
        let params = json!({
            "approvalId":approval_id,"choiceId":field(choice,"choiceId")?,
            "requirementId":{"approvalId":requirement["approvalId"],"sourceIndex":requirement["sourceIndex"]}
        });
        self.command("approval/decide", command_id, params)
    }

    pub fn cancel_user_input(
        &mut self,
        command_id: &str,
        user_input_id: &str,
    ) -> Result<Outbound, Error> {
        if !self.questions.contains_key(user_input_id) {
            return Err(Error::InvalidState("unknown question"));
        }
        self.command(
            "userInput/cancel",
            command_id,
            json!({"userInputId":user_input_id}),
        )
    }

    pub fn answer_user_input(
        &mut self,
        command_id: &str,
        user_input_id: &str,
        answers: Value,
    ) -> Result<Outbound, Error> {
        if !self.questions.contains_key(user_input_id)
            || answers.as_array().is_none_or(Vec::is_empty)
        {
            return Err(Error::InvalidState("unknown question or invalid answers"));
        }
        self.command(
            "userInput/answer",
            command_id,
            json!({"userInputId":user_input_id,"answers":answers}),
        )
    }
}

fn workspace(request: &ProviderTurnRequest) -> Result<String, Error> {
    let path = match &request.cwd {
        Some(path) => path.clone(),
        None => {
            std::env::current_dir().map_err(|_| Error::InvalidState("missing workspace root"))?
        }
    };
    Ok(path.to_string_lossy().into_owned())
}
