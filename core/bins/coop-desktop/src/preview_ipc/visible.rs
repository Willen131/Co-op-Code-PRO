//! Fixed CDP operations for visible guests. Never accept an expression or method from IPC.
use super::*;

#[cfg(test)]
#[path = "visible_tests.rs"]
mod tests;
use crate::host_port::HostOutboundEvent;
use tokio::sync::mpsc::Sender;

pub(crate) struct Operation {
    pub channel: String,
    pub tab: String,
    request: Value,
    options: Value,
    selection: Option<Value>,
    home: PathBuf,
    tx: Sender<HostOutboundEvent>,
}

pub(crate) fn supports(channel: &str) -> bool {
    matches!(
        channel,
        PREVIEW_FIND_IN_PAGE_CHANNEL
            | PREVIEW_STOP_FIND_IN_PAGE_CHANNEL
            | PREVIEW_CAPTURE_SCREENSHOT_CHANNEL
            | PREVIEW_PICK_ELEMENT_CHANNEL
            | PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL
    )
}

impl Operation {
    pub fn new(
        home: &Path,
        tx: Option<Sender<HostOutboundEvent>>,
        channel: &str,
        p: &Value,
        options: Value,
    ) -> Result<Self, IpcError> {
        Ok(Self {
            channel: channel.into(),
            tab: tab_id(channel, p)?.into(),
            request: surface_request(channel, p)?,
            options,
            selection: None,
            home: home.into(),
            tx: tx.ok_or_else(|| error(channel, "Preview disconnected"))?,
        })
    }

    pub fn pending(&self) -> Value {
        json!({"surfacePending":self.request["token"]})
    }

    pub fn start(&self) -> (&'static str, Value) {
        match self.channel.as_str() {
            PREVIEW_CAPTURE_SCREENSHOT_CHANNEL => {
                ("Page.captureScreenshot", json!({"format":"png"}))
            }
            _ => ("Page.getFrameTree", json!({})),
        }
    }

    pub fn next(&mut self, method: &str, data: &Value) -> Option<(&'static str, Value)> {
        match method {
            "Page.getFrameTree" => {
                let frame = data["frameTree"]["frame"]["id"].as_str()?;
                let params = if matches!(
                    self.channel.as_str(),
                    PREVIEW_PICK_ELEMENT_CHANNEL | PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL
                ) {
                    picker::isolated_world_params(frame)
                } else {
                    json!({"frameId":frame,"worldName":"coop-preview-tools"})
                };
                Some(("Page.createIsolatedWorld", params))
            }
            "Page.createIsolatedWorld" => {
                let context = data["executionContextId"].as_i64()?;
                let params = match self.channel.as_str() {
                    PREVIEW_PICK_ELEMENT_CHANNEL => picker::evaluate(context, false),
                    PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL => picker::evaluate(context, true),
                    _ => {
                        let expression = format!("({FIND})({})", self.options);
                        json!({"contextId":context,"expression":expression,
                        "awaitPromise":true,"returnByValue":true,"timeout":3000})
                    }
                };
                Some(("Runtime.evaluate", params))
            }
            "Runtime.evaluate"
                if self.channel == PREVIEW_PICK_ELEMENT_CHANNEL
                    && self.selection.is_none()
                    && data.get("exceptionDetails").is_none() =>
            {
                let raw = &data["result"]["value"];
                let params = picker::framework_params(raw)?;
                self.selection = Some(raw.clone());
                Some(("Runtime.evaluate", params))
            }
            _ => None,
        }
    }

    fn emit(&self, channel: &str, payload: Value) {
        if self
            .tx
            .try_send(HostOutboundEvent {
                channel: channel.into(),
                payload,
            })
            .is_err()
        {
            tracing::warn!(channel, "Preview output disconnected or full");
        }
        crate::native_host::signal_ui_wake();
    }

    pub fn finish(mut self, result: Value) {
        let value = if self.channel == PREVIEW_CAPTURE_SCREENSHOT_CHANNEL {
            screenshot(&self.home, &self.tab, &Value::Null, &result["data"]).ok()
        } else if self.channel == PREVIEW_PICK_ELEMENT_CHANNEL {
            let raw = if let Some(mut selection) = self.selection.take() {
                picker::apply_framework_hints(&mut selection, result);
                Ok(selection)
            } else {
                picker::value(result)
            };
            raw.and_then(|raw| pick_result(&raw)).ok()
        } else if self.channel == PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL {
            picker::value(result).ok().map(|_| Value::Null)
        } else {
            picker::value(result).ok()
        };
        let mut reply = self.request.clone();
        if let Some(mut value) = value {
            if matches!(
                self.channel.as_str(),
                PREVIEW_FIND_IN_PAGE_CHANNEL | PREVIEW_STOP_FIND_IN_PAGE_CHANNEL
            ) && value.is_object()
            {
                value["tabId"] = json!(self.tab);
                self.emit(PREVIEW_FIND_RESULT_CHANNEL, value);
                value = Value::Null;
            }
            reply["value"] = value;
        } else {
            reply["error"] = json!("Preview operation failed");
        }
        self.emit("desktop:surface-result", reply);
    }
}
