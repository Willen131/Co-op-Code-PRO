//! Fixed isolated-world picker. Runs in a dedicated CDP isolated world so untrusted
//! main-world page scripts cannot tamper with Promise, cancelCoopPicker, or forge results.
use serde_json::{Value, json};
use std::time::{Duration, Instant};

mod annotation;
pub use annotation::submission;

const INSPECT: &str = include_str!("inspect.js");
pub static PICK: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let inspector = INSPECT.trim_start_matches("export default ");
    let pick = include_str!("pick.js").trim_start_matches("export default ");
    format!("({pick})({inspector})")
});
pub const CANCEL: &str = "globalThis.cancelCoopPicker?.(); null";
pub const WORLD: &str = "coop-element-picker";
pub const TIMEOUT: Duration = Duration::from_secs(115);

pub fn isolated_world_params(frame_id: &str) -> Value {
    json!({"frameId": frame_id, "worldName": WORLD})
}

/// Visible guests have asynchronous CDP callbacks and can await the promise directly.
pub fn evaluate(context_id: i64, cancel: bool) -> Value {
    json!({
        "contextId": context_id,
        "expression": if cancel { CANCEL } else { PICK.as_str() },
        "awaitPromise": !cancel,
        "returnByValue": true,
        "timeout": if cancel { 3000 } else { TIMEOUT.as_millis() as u64 }
    })
}

pub fn value(mut response: Value) -> Result<Value, &'static str> {
    if response.get("exceptionDetails").is_some() {
        return Err("Picker script failed");
    }
    response
        .get_mut("result")
        .and_then(|result| result.get_mut("value"))
        .map(Value::take)
        .ok_or("Invalid picker response")
}

// Framework expandos are visible only in the application's JS world. Ask for
// untrusted hints after the isolated selection is final, never for a selection.
pub fn framework_params(selection: &Value) -> Option<Value> {
    let elements = selection["elements"].as_array()?;
    if !(1..=20).contains(&elements.len()) {
        return None;
    }
    let targets = elements
        .iter()
        .map(|element| {
            let selector = element["selector"]
                .as_str()
                .filter(|s| (1..=4096).contains(&s.len()))?;
            let tag = element["tagName"]
                .as_str()
                .filter(|s| (1..=128).contains(&s.len()))?;
            Some([selector, tag])
        })
        .collect::<Option<Vec<_>>>()?;
    let targets = serde_json::to_string(&targets).ok()?;
    let inspector = INSPECT.trim_start_matches("export default ");
    let lookup = include_str!("picker/framework.js").trim_start_matches("export default ");
    let expression = format!(
        "(() => {{ const inspect = {inspector}; const lookup = {lookup}; return lookup({targets}, inspect); }})()"
    );
    Some(json!({"expression":expression,"returnByValue":true,"timeout":750,"disableBreaks":true}))
}

pub fn apply_framework_hints(selection: &mut Value, response: Value) {
    let Ok(Value::Array(hints)) = value(response) else {
        return;
    };
    let Some(elements) = selection["elements"].as_array_mut() else {
        return;
    };
    if elements.len() != hints.len() {
        return;
    }
    for (element, mut hint) in elements.iter_mut().zip(hints) {
        if !element.is_object() || !hint.is_object() {
            continue;
        }
        for key in ["componentName", "source", "stack"] {
            if (element[key].is_null() || element[key].as_array().is_some_and(Vec::is_empty))
                && !hint[key].is_null()
            {
                element[key] = hint[key].take();
            }
        }
    }
}

// A synchronous browser pipe must remain available for input, frame acknowledgements
// and cancel. Keep the Promise in CDP, without installing a result mailbox on the page.
const GROUP: &str = "coop-element-picker";
type Reply = Result<Value, &'static str>;

struct Pending {
    context_id: i64,
    promise: String,
    deadline: Instant,
    next: Instant,
}

impl Pending {
    fn create_isolated_world(
        call: &mut impl FnMut(&str, Value) -> Reply,
    ) -> Result<i64, &'static str> {
        let tree =
            call("Page.getFrameTree", json!({})).map_err(|_| "Could not resolve picker frame")?;
        let frame_id = tree["frameTree"]["frame"]["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("Could not resolve picker frame")?;
        let world = call("Page.createIsolatedWorld", isolated_world_params(frame_id))
            .map_err(|_| "Could not create isolated picker world")?;
        world["executionContextId"]
            .as_i64()
            .ok_or("Could not create isolated picker world")
    }

    pub fn start(mut call: impl FnMut(&str, Value) -> Reply) -> Result<Self, &'static str> {
        let context_id = Self::create_isolated_world(&mut call)?;
        let response = call(
            "Runtime.evaluate",
            json!({
                "contextId": context_id,
                "expression": PICK.as_str(),
                "objectGroup": GROUP,
                "awaitPromise": false,
                "returnByValue": false,
                "timeout": 3000
            }),
        );
        if let Ok(data) = &response
            && data.get("exceptionDetails").is_none()
            && data["result"]["subtype"] == "promise"
            && let Some(id) = data["result"]["objectId"].as_str()
        {
            let now = Instant::now();
            return Ok(Self {
                context_id,
                promise: id.into(),
                deadline: now + TIMEOUT,
                next: now,
            });
        }
        Self::cleanup(&mut call, Some(context_id), true);
        Err("Could not start picker")
    }

    pub fn delay(&self) -> Duration {
        self.next.saturating_duration_since(Instant::now())
    }

    fn cleanup(mut call: impl FnMut(&str, Value) -> Reply, context_id: Option<i64>, cancel: bool) {
        if cancel && let Some(context_id) = context_id {
            let _ = call("Runtime.evaluate", evaluate(context_id, true));
        }
        let _ = call("Runtime.releaseObjectGroup", json!({"objectGroup":GROUP}));
    }

    /// Returns None only while the request is still live.
    pub fn check(
        &mut self,
        cancel: bool,
        mut call: impl FnMut(&str, Value) -> Reply,
    ) -> Option<Reply> {
        if cancel || Instant::now() >= self.deadline {
            Self::cleanup(call, Some(self.context_id), true);
            return Some(Ok(Value::Null));
        }
        if !self.delay().is_zero() {
            return None;
        }
        let state = call(
            "Runtime.getProperties",
            json!({"objectId":self.promise,"ownProperties":true}),
        );
        let state = state
            .as_ref()
            .ok()
            .and_then(|data| data["internalProperties"].as_array())
            .and_then(|props| props.iter().find(|v| v["name"] == "[[PromiseState]]"))
            .and_then(|prop| prop["value"]["value"].as_str());
        let mut result = match state {
            Some("pending") => {
                self.next = Instant::now() + Duration::from_millis(100);
                return None;
            }
            Some("fulfilled") => call(
                "Runtime.awaitPromise",
                json!({
                    "promiseObjectId":self.promise, "returnByValue":true
                }),
            )
            .and_then(value),
            _ => Err("Picker interrupted"),
        };
        Self::cleanup(&mut call, Some(self.context_id), result.is_err());
        if let Ok(selection) = &mut result
            && let Some(params) = framework_params(selection)
            && let Ok(response) = call("Runtime.evaluate", params)
        {
            apply_framework_hints(selection, response);
        }
        Some(result)
    }
}

/// A single in-flight request owned by a page worker. The sender stays with the
/// promise so a late result can never be delivered to a replacement caller.
pub struct Slot<S>(Option<(Pending, S)>);

impl<S> Default for Slot<S> {
    fn default() -> Self {
        Self(None)
    }
}

impl<S> Slot<S> {
    pub fn start(
        &mut self,
        sender: S,
        call: impl FnMut(&str, Value) -> Reply,
    ) -> Result<(), (S, &'static str)> {
        if self.0.is_some() {
            return Err((sender, "Picker already active"));
        }
        match Pending::start(call) {
            Ok(pending) => {
                self.0 = Some((pending, sender));
                Ok(())
            }
            Err(e) => Err((sender, e)),
        }
    }

    pub fn delay(&self) -> Option<Duration> {
        self.0.as_ref().map(|(pending, _)| pending.delay())
    }

    pub fn check(
        &mut self,
        cancelled: impl FnOnce(&S) -> bool,
        call: impl FnMut(&str, Value) -> Reply,
    ) -> Option<(S, Reply)> {
        let (pending, sender) = self.0.as_mut()?;
        let result = pending.check(cancelled(sender), call)?;
        self.0.take().map(|(_, sender)| (sender, result))
    }
}

#[cfg(test)]
mod tests;
