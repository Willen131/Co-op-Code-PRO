use std::collections::{HashMap, HashSet};

pub const IDLE_SUSPEND_TIMEOUT_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabControlOwner {
    CallerAgent,
    OtherAgent,
    Unclaimed,
    HumanViewer { owned_by_caller: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabAction {
    Status,
    SnapshotOrWait,
    Mutate,
    ResolveDialog,
    Close,
}

impl TabControlOwner {
    pub fn allows(self, action: TabAction, dialog_pending: bool) -> bool {
        let can_act = matches!(self, Self::CallerAgent | Self::Unclaimed);
        match action {
            TabAction::Status => true,
            TabAction::SnapshotOrWait => {
                !dialog_pending
                    && !matches!(
                        self,
                        Self::HumanViewer {
                            owned_by_caller: true
                        }
                    )
            }
            TabAction::Mutate => !dialog_pending && can_act,
            TabAction::ResolveDialog => dialog_pending && can_act,
            TabAction::Close => self == Self::CallerAgent,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SuspendEligibility {
    /// Continuous time both hidden and idle. Reset on interaction or reveal.
    pub hidden_idle_ms: u64,
    pub visible: bool,
    pub active_agent: bool,
    pub screencast: bool,
    pub picture_in_picture: bool,
    pub audio: bool,
    pub dialog: bool,
    pub download: bool,
    pub capture: bool,
    pub pending_input: bool,
    pub navigating: bool,
    pub authenticating: bool,
}

impl SuspendEligibility {
    pub fn can_try_suspend(self) -> bool {
        self.hidden_idle_ms >= IDLE_SUSPEND_TIMEOUT_MS
            && !self.visible
            && !self.active_agent
            && !self.screencast
            && !self.picture_in_picture
            && !self.audio
            && !self.dialog
            && !self.download
            && !self.capture
            && !self.pending_input
            && !self.navigating
            && !self.authenticating
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AriaRefToken(String);

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn valid_native_ref(native: &str) -> bool {
    native.split_once('e').is_some_and(|(frame, element)| {
        digits(element) && (frame.is_empty() || frame.strip_prefix('f').is_some_and(digits))
    })
}

impl AriaRefToken {
    pub fn new(generation: u64, native_ref: &str) -> Option<Self> {
        valid_native_ref(native_ref).then(|| Self(format!("coop-{generation}-{native_ref}")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn validate(token: &str, generation: u64) -> Option<&str> {
        let (prefix, native) = token.strip_prefix("coop-")?.split_once('-')?;
        if !digits(prefix) || (prefix.len() > 1 && prefix.starts_with('0')) {
            return None;
        }
        (prefix.parse::<u64>().ok()? == generation && valid_native_ref(native)).then_some(native)
    }
}

#[derive(Debug)]
struct Tab {
    generation: u64,
    published: HashSet<String>,
}

#[derive(Default, Debug)]
pub struct PreviewTabPool {
    tabs: HashMap<String, Tab>,
    last_generation: u64,
}

impl PreviewTabPool {
    pub fn open(&mut self, tab_id: &str) -> Option<u64> {
        if self.tabs.contains_key(tab_id) {
            return None;
        }
        self.last_generation = self.last_generation.checked_add(1)?;
        self.tabs.insert(
            tab_id.to_owned(),
            Tab {
                generation: self.last_generation,
                published: HashSet::new(),
            },
        );
        Some(self.last_generation)
    }

    pub fn close(&mut self, tab_id: &str, generation: u64) -> bool {
        if self.current(tab_id, generation).is_none() {
            return false;
        }
        self.tabs.remove(tab_id);
        true
    }

    fn current(&self, tab_id: &str, generation: u64) -> Option<&Tab> {
        self.tabs.get(tab_id).filter(|t| t.generation == generation)
    }

    /// Called before a new snapshot, navigation, handoff or dialog resolution.
    pub fn bump_generation(&mut self, tab_id: &str, generation: u64) -> Option<u64> {
        let tab = self
            .tabs
            .get_mut(tab_id)
            .filter(|t| t.generation == generation)?;
        self.last_generation = self.last_generation.checked_add(1)?;
        tab.generation = self.last_generation;
        tab.published.clear();
        Some(tab.generation)
    }

    pub fn publish_ref(
        &mut self,
        tab_id: &str,
        generation: u64,
        native_ref: &str,
    ) -> Option<AriaRefToken> {
        let tab = self
            .tabs
            .get_mut(tab_id)
            .filter(|t| t.generation == generation)?;
        let token = AriaRefToken::new(generation, native_ref)?;
        tab.published.insert(native_ref.to_owned());
        Some(token)
    }

    pub fn resolve_ref<'a>(&self, tab_id: &str, token: &'a str) -> Option<&'a str> {
        let tab = self.tabs.get(tab_id)?;
        let native = AriaRefToken::validate(token, tab.generation)?;
        tab.published.contains(native).then_some(native)
    }

    /// Recheck current eligibility both before TrySuspend and on completion.
    pub fn can_try_suspend(
        &self,
        tab_id: &str,
        generation: u64,
        eligibility: SuspendEligibility,
    ) -> bool {
        self.current(tab_id, generation).is_some() && eligibility.can_try_suspend()
    }
}

#[path = "runtime.rs"]
mod runtime;
pub use runtime::*;
