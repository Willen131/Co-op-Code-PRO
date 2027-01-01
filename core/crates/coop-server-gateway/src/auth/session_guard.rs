use super::{AuthenticatedSession, SessionInvalidationEvent};
use crate::GatewayState;
use std::sync::Arc;
use tokio::sync::broadcast::{Receiver, error::TryRecvError};

pub(crate) struct SessionGuard {
    pub session: AuthenticatedSession,
    gateway: Option<Arc<GatewayState>>,
    events: Option<Receiver<SessionInvalidationEvent>>,
}

impl SessionGuard {
    // Subscribe before verifying credentials. A disable followed by an immediate
    // re-enable still invalidates every mobile request that observed the transition.
    pub fn authorize(
        session: AuthenticatedSession,
        gateway: Option<&Arc<GatewayState>>,
        events: Receiver<SessionInvalidationEvent>,
    ) -> Option<Self> {
        let mut guard = Self {
            gateway: gateway.filter(|_| session.is_mobile_access).cloned(),
            session,
            events: Some(events),
        };
        guard.active().then_some(guard)
    }

    pub fn active(&mut self) -> bool {
        let Some(events) = &mut self.events else {
            return false;
        };
        if self.session.is_mobile_access
            && !self
                .gateway
                .as_ref()
                .is_some_and(|state| state.allows_session(&self.session))
        {
            self.events = None;
            return false;
        }
        // A lagged receiver may have missed its own revocation.
        loop {
            match events.try_recv() {
                Ok(event) if !event.invalidates(&self.session) => {}
                Err(TryRecvError::Empty) => return true,
                _ => break,
            }
        }
        self.events = None;
        false
    }

    pub async fn invalidated(&mut self) {
        let Some(events) = &mut self.events else {
            return;
        };
        while let Ok(event) = events.recv().await {
            if event.invalidates(&self.session) {
                break;
            }
        }
        self.events = None;
    }
}

impl SessionInvalidationEvent {
    pub(crate) fn invalidates(&self, session: &AuthenticatedSession) -> bool {
        match self {
            Self::MobileDisabled => session.is_mobile_access,
            Self::SessionRevoked { session_id, jkt } => {
                session.session_id == *session_id || (jkt.is_some() && *jkt == session.jkt)
            }
        }
    }
}
