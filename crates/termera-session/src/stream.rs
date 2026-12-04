// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use termera_domain::SessionEvent;
use tokio::sync::{broadcast, watch};

pub const CHUNK_BYTES: usize = 4096;
pub const INPUT_CAPACITY: usize = 16;
pub const OUTPUT_CAPACITY: usize = 32;

/// Terminal bytes from one transport. The generation increases after a resume.
#[derive(Clone)]
pub struct OutputChunk {
    pub generation: u16,
    pub(crate) bytes: Arc<[u8]>,
}

impl OutputChunk {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputError {
    /// The stream is discontinuous. Reset the consumer or request a new snapshot.
    Lagged(u64),
    Closed,
}

pub struct OutputStream {
    pub(crate) receiver: Option<broadcast::Receiver<OutputChunk>>,
    pub(crate) counters: Arc<Counters>,
}

impl OutputStream {
    pub async fn recv(&mut self) -> Result<OutputChunk, OutputError> {
        let receiver = self.receiver.as_mut().ok_or(OutputError::Closed)?;
        match receiver.recv().await {
            Ok(chunk) => Ok(chunk),
            Err(broadcast::error::RecvError::Lagged(count)) => {
                self.counters.lagged.fetch_add(count, Ordering::Relaxed);
                Err(OutputError::Lagged(count))
            }
            Err(broadcast::error::RecvError::Closed) => Err(OutputError::Closed),
        }
    }
}

/// Coalesces state changes to the latest owned event.
pub struct StateStream(pub(crate) watch::Receiver<SessionEvent>);

impl StateStream {
    pub fn current(&self) -> SessionEvent {
        *self.0.borrow()
    }

    pub async fn recv(&mut self) -> Option<SessionEvent> {
        self.0.changed().await.ok()?;
        Some(*self.0.borrow_and_update())
    }
}

pub struct Subscription {
    pub state: StateStream,
    pub output: OutputStream,
}

/// Payload-free counters. Subscriber lag counts skipped chunks per consumer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Metrics {
    pub output_bytes: u64,
    pub output_chunks: u64,
    pub output_without_subscribers: u64,
    pub subscriber_lagged_chunks: u64,
    pub output_high_water_chunks: u64,
    pub input_rejected_full: u64,
    pub reconnect_attempts: u64,
}

#[derive(Default)]
pub(crate) struct Counters {
    pub(crate) output_bytes: AtomicU64,
    pub(crate) output_chunks: AtomicU64,
    pub(crate) unattended: AtomicU64,
    pub(crate) lagged: AtomicU64,
    pub(crate) output_high_water: AtomicU64,
    pub(crate) input_full: AtomicU64,
    pub(crate) reconnects: AtomicU64,
}

impl Counters {
    pub(crate) fn snapshot(&self) -> Metrics {
        let get = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        Metrics {
            output_bytes: get(&self.output_bytes),
            output_chunks: get(&self.output_chunks),
            output_without_subscribers: get(&self.unattended),
            subscriber_lagged_chunks: get(&self.lagged),
            output_high_water_chunks: get(&self.output_high_water),
            input_rejected_full: get(&self.input_full),
            reconnect_attempts: get(&self.reconnects),
        }
    }
}
