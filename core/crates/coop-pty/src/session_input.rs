//! A foreground program may stop reading indefinitely on either PTY backend.
//! Admit input in order without holding the session lock during a blocking write.
use super::*;
use std::io;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};

// At most sixteen MAX_WRITE_BYTES chunks plus one write in progress, per shell.
struct InputQueue(SyncSender<Box<[u8]>>);

impl Write for InputQueue {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_WRITE_BYTES {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.0.try_send(bytes.into()).map_err(|err| match err {
            TrySendError::Full(_) => {
                io::Error::new(io::ErrorKind::WouldBlock, "terminal input queue full")
            }
            TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe.into(),
        })?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn attach(session: &SessionInner) -> Result<(), PtyError> {
    let mut slot = session.writer.lock();
    let Some(mut writer) = slot.take() else {
        return Ok(());
    };
    let (tx, rx) = sync_channel::<Box<[u8]>>(16);
    let worker = std::thread::Builder::new()
        .name(format!("coop-pty-input-{}", session.key.terminal_id))
        .spawn(move || {
            while let Ok(data) = rx.recv() {
                if writer
                    .write_all(&data)
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
        })
        .map_err(|err| PtyError::SpawnFailed {
            reason: format!("failed to start terminal writer: {err}"),
        })?;
    session.workers.lock().push(worker);
    *slot = Some(Box::new(InputQueue(tx)));
    Ok(())
}

#[test]
fn stalled_writer_rejects_whole_extra_chunks_and_disconnects() -> io::Result<()> {
    let (tx, rx) = sync_channel(1);
    let mut input = InputQueue(tx);
    input.write_all(b"accepted")?;
    assert_eq!(
        input.write_all(b"rejected").err().map(|e| e.kind()),
        Some(io::ErrorKind::WouldBlock)
    );
    assert_eq!(&*rx.recv().map_err(io::Error::other)?, b"accepted");
    drop(rx);
    assert_eq!(
        input.write_all(b"closed").err().map(|e| e.kind()),
        Some(io::ErrorKind::BrokenPipe)
    );
    Ok(())
}
