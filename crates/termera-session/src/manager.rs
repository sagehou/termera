// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};

use termera_domain::{
    Capability, CapabilityFuture, ConnectionProfile, ConnectionTarget, Error, Owner,
    RequestContext, Session, SessionEvent, SessionId, SessionProvider, SessionStart, SessionState,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    runtime::Handle,
    sync::{broadcast, mpsc, watch},
    task::AbortHandle,
};
use tokio_util::sync::CancellationToken;

use crate::{
    SessionEvents,
    stream::{
        CHUNK_BYTES, Counters, Metrics, OUTPUT_CAPACITY, OutputChunk, OutputStream, StateStream,
        Subscription,
    },
    worker::Worker,
};

pub const MAX_SESSIONS: usize = 32;

pub trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PtySize {
    pub columns: u16,
    pub rows: u16,
    pub width_px: u32,
    pub height_px: u32,
}

pub type PtyResize = dyn Fn(PtySize) -> CapabilityFuture<'static, ()> + Send + Sync;

pub struct TerminalTransport {
    pub io: Box<dyn Transport>,
    pub resize_pty: Option<Box<PtyResize>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectMode {
    Start,
    /// Resume the same logical interaction or return `Unsupported`.
    Resume,
}

/// Adapters transfer transport ownership to the worker. Dropping a pending
/// connect future or an open transport must release its resources.
pub trait Connector: Send + Sync + 'static {
    fn capabilities(&self, target: &ConnectionTarget) -> &[Capability];

    fn connect<'a>(
        &'a self,
        session: Session,
        profile: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>>;

    /// A terminal connector may also provide out-of-band PTY resize.
    fn connect_terminal<'a>(
        &'a self,
        session: Session,
        profile: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, TerminalTransport> {
        Box::pin(async move {
            Ok(TerminalTransport {
                io: self.connect(session, profile, mode).await?,
                resize_pty: None,
            })
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SessionPolicy {
    pub connect_timeout: Duration,
    pub write_timeout: Duration,
    pub retry_delay: Duration,
    pub max_retries: u8,
}

impl Default for SessionPolicy {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(5),
            retry_delay: Duration::from_secs(1),
            max_retries: 3,
        }
    }
}

pub struct SessionManager {
    runtime: Handle,
    connector: Arc<dyn Connector>,
    policy: SessionPolicy,
    registry: Mutex<Registry>,
}

#[derive(Default)]
struct Registry {
    stopped: bool,
    last_id: u128,
    entries: BTreeMap<SessionId, Entry>,
}

pub(crate) enum Input {
    Bytes(Arc<[u8]>),
    Resize(PtySize),
}

type InputChannel = watch::Receiver<Option<mpsc::Sender<Input>>>;

struct Entry {
    session: Session,
    state: watch::Receiver<SessionEvent>,
    output: broadcast::WeakSender<OutputChunk>,
    input: InputChannel,
    stop: CancellationToken,
    task: AbortHandle,
    counters: Arc<Counters>,
}

impl Registry {
    fn entry(&self, owner: Owner, id: SessionId) -> Result<&Entry, Error> {
        self.entries
            .get(&id)
            .filter(|entry| entry.session.owner == owner)
            .ok_or(Error::NotFound)
    }
}

impl SessionManager {
    pub fn new(runtime: Handle, connector: Arc<dyn Connector>, policy: SessionPolicy) -> Self {
        Self {
            runtime,
            connector,
            policy,
            registry: Mutex::new(Registry::default()),
        }
    }

    pub fn snapshot(&self, owner: Owner, id: SessionId) -> Result<Session, Error> {
        let registry = self.registry.lock().map_err(|_| Error::Internal)?;
        let entry = registry.entry(owner, id)?;
        Ok(Session {
            state: entry.state.borrow().state,
            ..entry.session
        })
    }

    pub fn subscribe(&self, owner: Owner, id: SessionId) -> Result<Subscription, Error> {
        let registry = self.registry.lock().map_err(|_| Error::Internal)?;
        let entry = registry.entry(owner, id)?;
        Ok(Subscription {
            state: StateStream(entry.state.clone()),
            output: OutputStream {
                receiver: entry.output.upgrade().map(|sender| sender.subscribe()),
                counters: Arc::clone(&entry.counters),
            },
        })
    }

    pub fn metrics(&self, owner: Owner, id: SessionId) -> Result<Metrics, Error> {
        let registry = self.registry.lock().map_err(|_| Error::Internal)?;
        Ok(registry.entry(owner, id)?.counters.snapshot())
    }

    /// Queue bytes for the current transport. Delivery can fail on disconnect.
    pub fn send_input(&self, owner: Owner, id: SessionId, bytes: &[u8]) -> Result<(), Error> {
        self.queue(
            owner,
            id,
            || Input::Bytes(Arc::from(bytes)),
            !bytes.is_empty() && bytes.len() <= CHUNK_BYTES,
        )
    }

    /// Resize in the same bounded FIFO as input. Never replay on reconnect.
    pub fn resize(&self, owner: Owner, id: SessionId, size: PtySize) -> Result<(), Error> {
        self.queue(
            owner,
            id,
            || Input::Resize(size),
            (1..=400).contains(&size.columns) && (1..=200).contains(&size.rows),
        )
    }

    fn queue(
        &self,
        owner: Owner,
        id: SessionId,
        event: impl FnOnce() -> Input,
        valid: bool,
    ) -> Result<(), Error> {
        let registry = self.registry.lock().map_err(|_| Error::Internal)?;
        let entry = registry.entry(owner, id)?;
        if !valid {
            return Err(Error::InvalidInput);
        }
        let input = entry.input.borrow();
        let sender = input
            .as_ref()
            .filter(|_| !entry.stop.is_cancelled())
            .ok_or(Error::Unavailable)?;
        match sender.try_reserve() {
            Ok(slot) => {
                slot.send(event());
                Ok(())
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                entry.counters.input_full.fetch_add(1, Ordering::Relaxed);
                Err(Error::ResourceExhausted)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(Error::Unavailable),
        }
    }

    /// Idempotently cancel a live session and wait for transport release.
    pub async fn close(&self, owner: Owner, id: SessionId) -> Result<(), Error> {
        let state = {
            let registry = self.registry.lock().map_err(|_| Error::Internal)?;
            let entry = registry.entry(owner, id)?;
            entry.stop.cancel();
            entry.state.clone()
        };
        wait_for_exit(state).await
    }

    /// Stop accepting sessions, cancel all workers, and wait for their resources.
    pub async fn shutdown(&self) -> Result<(), Error> {
        let states = {
            let mut registry = self.registry.lock().map_err(|_| Error::Internal)?;
            registry.stopped = true;
            registry
                .entries
                .values()
                .map(|entry| {
                    entry.stop.cancel();
                    entry.state.clone()
                })
                .collect::<Vec<_>>()
        };
        let mut result = Ok(());
        for state in states {
            if let Err(error) = wait_for_exit(state).await {
                result = Err(error);
            }
        }
        result
    }

    /// Admit a single operation with a connector scoped to this login attempt.
    /// Registry ownership, quotas and shutdown remain shared across all sessions.
    pub fn start_with_connector(
        &self,
        connector: Arc<dyn Connector>,
        request: RequestContext<'_>,
        profile: ConnectionProfile,
        capability: Capability,
    ) -> Result<SessionStart, Error> {
        request.check()?;
        if !self.capabilities(profile.target()).contains(&capability)
            || !connector
                .capabilities(profile.target())
                .contains(&capability)
        {
            return Err(Error::Unsupported);
        }
        let mut registry = self.registry.lock().map_err(|_| Error::Internal)?;
        request.check()?;
        if registry.stopped {
            return Err(Error::Unavailable);
        }
        if registry.entries.len() >= MAX_SESSIONS {
            registry
                .entries
                .retain(|_, entry| entry.state.has_changed().is_ok());
        }
        if registry.entries.len() >= MAX_SESSIONS {
            return Err(Error::ResourceExhausted);
        }
        let next_id = registry
            .last_id
            .checked_add(1)
            .ok_or(Error::ResourceExhausted)?;
        let id = SessionId::new(next_id)?;
        let session = Session {
            id,
            owner: request.owner(),
            connection_id: profile.id(),
            capability,
            state: SessionState::Created,
        };
        let (out, discarded_receiver) = broadcast::channel(OUTPUT_CAPACITY);
        drop(discarded_receiver);
        let output = out.downgrade();
        let stop = CancellationToken::new();
        let mut events = SessionEvents::new(session.owner, id);
        let (states, state) = watch::channel(events.state_changed(SessionState::Created)?);
        let (inputs, input) = watch::channel(None);
        let counters = Arc::new(Counters::default());
        let worker = Worker {
            connector,
            session,
            profile,
            policy: self.policy,
            stop: stop.clone(),
            events,
            states,
            inputs,
            out,
            counters: Arc::clone(&counters),
        };
        let task = self.runtime.spawn(worker.run()).abort_handle();
        registry.last_id = next_id;
        registry.entries.insert(
            id,
            Entry {
                session,
                state,
                output,
                input,
                stop,
                task,
                counters,
            },
        );
        Ok(SessionStart {
            id,
            state: session.state,
        })
    }
}

impl SessionProvider for SessionManager {
    fn capabilities(&self, target: &ConnectionTarget) -> &[Capability] {
        self.connector.capabilities(target)
    }

    fn start<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: ConnectionProfile,
        capability: Capability,
    ) -> CapabilityFuture<'a, SessionStart> {
        Box::pin(async move {
            self.start_with_connector(self.connector.clone(), request, profile, capability)
        })
    }
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        let registry = self
            .registry
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in registry.entries.values() {
            entry.stop.cancel();
            entry.task.abort();
        }
    }
}

async fn wait_for_exit(mut state: watch::Receiver<SessionEvent>) -> Result<(), Error> {
    while state.changed().await.is_ok() {}
    if matches!(
        state.borrow().state,
        SessionState::Closed | SessionState::Failed(_)
    ) {
        Ok(())
    } else {
        Err(Error::Internal)
    }
}
