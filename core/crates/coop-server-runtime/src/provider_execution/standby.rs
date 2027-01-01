//! One Windows power request per environment, shared only by executing turns.
use coop_process_guard::AgentPowerRequest;
use parking_lot::Mutex;
use serde_json::Value;

#[derive(Default)]
pub(super) struct AgentPower {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    active: usize,
    disabled: bool,
    stopped: bool,
    request: Option<AgentPowerRequest>,
}

impl State {
    fn reconcile(&mut self) {
        if self.active == 0 || self.disabled || self.stopped {
            self.request = None;
        } else if self.request.is_none() {
            match AgentPowerRequest::acquire() {
                Ok(request) => self.request = Some(request),
                Err(error) => tracing::warn!(%error, "Windows denied the agent power request"),
            }
        }
    }
}

impl AgentPower {
    pub(super) fn configure(&self, settings: &Value) {
        let mut state = self.state.lock();
        state.disabled = settings["keepAwakeWhileAgentsWork"] == false;
        state.reconcile();
    }

    pub(super) fn begin(&self) -> ActiveRun<'_> {
        let mut state = self.state.lock();
        state.active += 1;
        state.reconcile();
        ActiveRun(self)
    }

    pub(super) fn stop(&self) {
        let mut state = self.state.lock();
        state.stopped = true;
        state.reconcile();
    }
}

pub(super) struct ActiveRun<'a>(&'a AgentPower);

impl Drop for ActiveRun<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.active -= 1;
        state.reconcile();
    }
}

#[test]
fn overlapping_runs_follow_live_settings_and_release_on_shutdown() {
    use serde_json::json;
    let power = AgentPower::default();
    let held = || power.state.lock().request.is_some();
    power.configure(&json!({}));
    assert!(!held());
    let one = power.begin();
    let two = power.begin();
    assert!(held());
    drop(one);
    assert!(held());
    power.configure(&json!({"keepAwakeWhileAgentsWork":false}));
    assert!(!held());
    let three = power.begin();
    assert!(!held());
    power.configure(&json!({"keepAwakeWhileAgentsWork":true}));
    assert!(held());
    drop((two, three));
    assert!(!held());
    let last = power.begin();
    assert!(held());
    power.stop();
    assert!(!held());
    power.configure(&json!({"keepAwakeWhileAgentsWork":true}));
    assert!(!held());
    drop(last);
    assert_eq!(power.state.lock().active, 0);
}
