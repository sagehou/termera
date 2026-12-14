// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, atomic::Ordering};

use termera_domain::{ConnectionProfile, Error, Session, SessionEvent, SessionState};
use tokio::{
    io::{self, AsyncReadExt, AsyncWriteExt},
    sync::{broadcast, mpsc, watch},
    task::consume_budget,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{
    SessionEvents,
    manager::{ConnectMode, Connector, Input, SessionPolicy, TerminalTransport},
    stream::{CHUNK_BYTES, Counters, INPUT_CAPACITY, OutputChunk},
};

pub(crate) struct Worker {
    pub(crate) connector: Arc<dyn Connector>,
    pub(crate) session: Session,
    pub(crate) profile: ConnectionProfile,
    pub(crate) policy: SessionPolicy,
    pub(crate) stop: CancellationToken,
    pub(crate) events: SessionEvents,
    pub(crate) inputs: watch::Sender<Option<mpsc::Sender<Input>>>,
    pub(crate) out: broadcast::Sender<OutputChunk>,
    pub(crate) counters: Arc<Counters>,
    // Shutdown waits for this sender to drop, after transport and output ownership.
    pub(crate) states: watch::Sender<SessionEvent>,
}

impl Worker {
    pub(crate) async fn run(mut self) {
        let stop = self.stop.clone();
        let result = tokio::select! {
            biased;
            _ = stop.cancelled() => Ok(()),
            result = self.drive() => result,
        };
        self.inputs.send_replace(None);
        if stop.is_cancelled() || result.is_ok() {
            let _ = self
                .transition(SessionState::Closing)
                .and_then(|_| self.transition(SessionState::Closed));
        } else if let Err(error) = result {
            let _ = self.transition(SessionState::Failed(error));
        }
    }

    async fn drive(&mut self) -> Result<(), Error> {
        self.transition(SessionState::Connecting)?;
        let mut retries = 0;
        let mut generation = 0;
        loop {
            let mode = if generation == 0 {
                ConnectMode::Start
            } else {
                ConnectMode::Resume
            };
            let attempt = timeout(
                self.policy.connect_timeout,
                self.connector
                    .connect_terminal(self.session, &self.profile, mode),
            )
            .await
            .unwrap_or(Err(Error::DeadlineExceeded));
            let error = match attempt {
                Ok(transport) => {
                    generation += 1;
                    let (sender, mut receiver) = mpsc::channel(INPUT_CAPACITY);
                    self.inputs.send_replace(Some(sender));
                    self.transition(SessionState::Active)?;
                    let error = self.pump(transport, generation, &mut receiver).await;
                    self.inputs.send_replace(None);
                    error
                }
                Err(error) => error,
            };
            if retries == self.policy.max_retries
                || !matches!(error, Error::Unavailable | Error::DeadlineExceeded)
            {
                return Err(error);
            }
            if self.session.state != SessionState::Reconnecting {
                self.transition(SessionState::Reconnecting)?;
            }
            retries += 1;
            sleep(self.policy.retry_delay).await;
            self.counters.reconnects.fetch_add(1, Ordering::Relaxed);
        }
    }

    async fn pump(
        &self,
        transport: TerminalTransport,
        generation: u16,
        inputs: &mut mpsc::Receiver<Input>,
    ) -> Error {
        let (mut reader, mut writer) = io::split(transport.io);
        let receive = async {
            let mut scratch = [0; CHUNK_BYTES];
            loop {
                // Some adapters can keep returning ready reads from their own buffers.
                consume_budget().await;
                let size = match reader.read(&mut scratch).await {
                    Ok(size) if size != 0 => size,
                    _ => return Error::Unavailable,
                };
                self.counters
                    .output_bytes
                    .fetch_add(size as u64, Ordering::Relaxed);
                self.counters.output_chunks.fetch_add(1, Ordering::Relaxed);
                if self.out.receiver_count() == 0 {
                    self.counters.unattended.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                let chunk = OutputChunk {
                    generation,
                    bytes: Arc::from(&scratch[..size]),
                };
                if self.out.send(chunk).is_err() {
                    self.counters.unattended.fetch_add(1, Ordering::Relaxed);
                }
                self.counters
                    .output_high_water
                    .fetch_max(self.out.len() as u64, Ordering::Relaxed);
            }
        };
        let transmit = async {
            while let Some(event) = inputs.recv().await {
                let bytes = match event {
                    Input::Bytes(bytes) => bytes,
                    Input::Resize(size) => {
                        if let Some(resize) = &transport.resize_pty
                            && let Err(error) = timeout(self.policy.write_timeout, resize(size))
                                .await
                                .unwrap_or(Err(Error::DeadlineExceeded))
                        {
                            return error;
                        }
                        continue;
                    }
                };
                let write = timeout(self.policy.write_timeout, async {
                    writer.write_all(&bytes).await?;
                    writer.flush().await
                })
                .await;
                match write {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return Error::Unavailable,
                    Err(_) => return Error::DeadlineExceeded,
                }
            }
            Error::Unavailable
        };
        tokio::select! {
            error = receive => error,
            error = transmit => error,
        }
    }

    fn transition(&mut self, next: SessionState) -> Result<(), Error> {
        if !allows(self.session.state, next) {
            return Err(Error::Internal);
        }
        self.states.send_replace(self.events.state_changed(next)?);
        self.session.state = next;
        Ok(())
    }
}

fn allows(from: SessionState, to: SessionState) -> bool {
    use SessionState::*;
    matches!(
        (from, to),
        (Created, Connecting | Closing)
            | (Connecting | Reconnecting, Active | Closing | Failed(_))
            | (Connecting | Active, Reconnecting)
            | (Active, Closing | Failed(_))
            | (Closing, Closed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionState::*;

    #[test]
    fn terminal_and_closing_states_cannot_reopen() {
        for from in [Closed, Failed(Error::Unavailable)] {
            for to in [
                Created,
                Connecting,
                Active,
                Reconnecting,
                Closing,
                Closed,
                Failed(Error::Unavailable),
            ] {
                assert!(!allows(from, to));
            }
        }
        assert!(allows(Created, Closing));
        assert!(allows(Closing, Closed));
        assert!(!allows(Closing, Active));
        assert!(allows(Active, Reconnecting));
        assert!(allows(Reconnecting, Active));
        assert!(!allows(Active, Active));
    }
}
