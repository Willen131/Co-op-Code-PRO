//! Commands pass through the stream reader so matching, task exit and stop acknowledgements are ordered.
use crate::{ClaudeProviderError, control::malformed};
use tokio::sync::{mpsc, oneshot};

pub(crate) enum Request {
    Wait {
        native: String,
        ids: Vec<String>,
        waiting: bool,
        reply: oneshot::Sender<Option<Vec<String>>>,
    },
    Stop {
        native: String,
        task: String,
        reply: oneshot::Sender<bool>,
    },
}

#[derive(Clone)]
pub struct ClaudeTaskControl(pub(crate) mpsc::Sender<Request>);

fn closed() -> ClaudeProviderError {
    malformed("Claude session unavailable").into()
}

impl ClaudeTaskControl {
    pub async fn await_background_tasks(
        &self,
        native: &str,
        ids: &[String],
        waiting: bool,
    ) -> Result<Vec<String>, ClaudeProviderError> {
        let (reply, response) = oneshot::channel();
        self.0
            .send(Request::Wait {
                native: native.into(),
                ids: ids.to_vec(),
                waiting,
                reply,
            })
            .await
            .map_err(|_| closed())?;
        response.await.map_err(|_| closed())?.ok_or_else(closed)
    }

    pub async fn stop_task(&self, native: &str, task: &str) -> Result<(), ClaudeProviderError> {
        let (reply, response) = oneshot::channel();
        self.0
            .send(Request::Stop {
                native: native.into(),
                task: task.into(),
                reply,
            })
            .await
            .map_err(|_| closed())?;
        if response.await.map_err(|_| closed())? {
            Ok(())
        } else {
            Err(malformed("Claude rejected workflow stop").into())
        }
    }
}
