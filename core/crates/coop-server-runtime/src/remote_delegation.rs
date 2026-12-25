//! @layer L3
//! @purpose RemoteDelegation request validation and persistent follower reconnect loop (2s->5m backoff, 3-defect cap)
//! @invariants Rejects isolation='worktree'; forces approval_delegation='user'; terminates immediately on final errors
//! @public-surface FOLLOW_INITIAL_BACKOFF_MS, FOLLOW_MAX_BACKOFF_MS, FOLLOW_MAX_CONSECUTIVE_DEFECTS, RemoteDelegationRequest, ValidatedRemoteDelegation, RemoteWaitResult, RemoteFinalError, RemoteWaitError, RemoteDelegationTransport, RemoteFollowOutcome, RemoteDelegation, BoxWaitFuture, BoxSleepFuture

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use crate::RuntimeError;
use crate::peer_http::namespace_client_request_id;

pub const FOLLOW_INITIAL_BACKOFF_MS: u64 = 2_000;
pub const FOLLOW_MAX_BACKOFF_MS: u64 = 300_000;
pub const FOLLOW_MAX_CONSECUTIVE_DEFECTS: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDelegationRequest {
    pub local_task_id: String,
    pub environment_id: String,
    pub isolation: String,
    pub approval_delegation: String,
    pub client_request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedRemoteDelegation {
    pub local_task_id: String,
    pub environment_id: String,
    pub approval_delegation: String,
    pub forwarded_client_request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteWaitResult {
    StillRunning,
    Completed { summary: String },
    Failed { reason: String },
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteFinalError {
    CapabilityDenied,
    ThreadNotFound,
    RunNotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteWaitError {
    Transient(String),
    Final(RemoteFinalError),
}

pub type BoxWaitFuture<'a> =
    Pin<Box<dyn Future<Output = Result<RemoteWaitResult, RemoteWaitError>> + Send + 'a>>;

pub trait RemoteDelegationTransport: Send + Sync {
    fn wait_thread<'a>(
        &'a self,
        environment_id: &'a str,
        remote_thread_id: &'a str,
    ) -> BoxWaitFuture<'a>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteFollowOutcome {
    Completed { summary: String },
    Failed { reason: String },
    Cancelled,
    TerminatedByFinalError(RemoteFinalError),
    AbandonedAfterDefects { consecutive_defects: u32, last_error: String },
}

pub type BoxSleepFuture<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Remote delegation validator & persistent follower reconnect loop (`2s -> 5m`, max 3 consecutive defects).
pub struct RemoteDelegation {
    transport: Arc<dyn RemoteDelegationTransport>,
    initial_backoff_ms: u64,
    max_backoff_ms: u64,
    max_consecutive_defects: u32,
}

impl RemoteDelegation {
    pub fn new(transport: Arc<dyn RemoteDelegationTransport>) -> Self {
        Self {
            transport,
            initial_backoff_ms: FOLLOW_INITIAL_BACKOFF_MS,
            max_backoff_ms: FOLLOW_MAX_BACKOFF_MS,
            max_consecutive_defects: FOLLOW_MAX_CONSECUTIVE_DEFECTS,
        }
    }

    pub fn validate_request(
        req: &RemoteDelegationRequest,
        namespace: &str,
    ) -> Result<ValidatedRemoteDelegation, RuntimeError> {
        if req.isolation.eq_ignore_ascii_case("worktree") {
            return Err(RuntimeError::PeerLink {
                reason: String::from("remote delegation does not support isolation='worktree'"),
            });
        }
        Ok(ValidatedRemoteDelegation {
            local_task_id: req.local_task_id.clone(),
            environment_id: req.environment_id.clone(),
            approval_delegation: String::from("user"),
            forwarded_client_request_id: namespace_client_request_id(
                namespace,
                &req.client_request_id,
            ),
        })
    }

    pub async fn follow_until_settled<F>(
        &self,
        environment_id: &str,
        remote_thread_id: &str,
        mut sleep_fn: F,
    ) -> RemoteFollowOutcome
    where
        F: FnMut(Duration) -> BoxSleepFuture<'static>,
    {
        let mut consecutive_defects = 0u32;
        let mut backoff_ms = self.initial_backoff_ms;
        loop {
            match self
                .transport
                .wait_thread(environment_id, remote_thread_id)
                .await
            {
                Ok(RemoteWaitResult::StillRunning) => {
                    consecutive_defects = 0;
                    backoff_ms = self.initial_backoff_ms;
                }
                Ok(RemoteWaitResult::Completed { summary }) => {
                    return RemoteFollowOutcome::Completed { summary };
                }
                Ok(RemoteWaitResult::Failed { reason }) => {
                    return RemoteFollowOutcome::Failed { reason };
                }
                Ok(RemoteWaitResult::Cancelled) => {
                    return RemoteFollowOutcome::Cancelled;
                }
                Err(RemoteWaitError::Final(err)) => {
                    return RemoteFollowOutcome::TerminatedByFinalError(err);
                }
                Err(RemoteWaitError::Transient(msg)) => {
                    consecutive_defects = consecutive_defects.saturating_add(1);
                    if consecutive_defects >= self.max_consecutive_defects {
                        return RemoteFollowOutcome::AbandonedAfterDefects {
                            consecutive_defects,
                            last_error: msg,
                        };
                    }
                    sleep_fn(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = backoff_ms.saturating_mul(2).min(self.max_backoff_ms);
                }
            }
        }
    }
}
