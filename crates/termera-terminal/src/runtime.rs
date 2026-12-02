// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::BTreeMap,
    future::pending,
    io,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll},
    thread,
    time::Duration,
};

use termera_domain::{
    Capability, CapabilityFuture, ConnectionProfile, ConnectionTarget, Error, Owner, Session,
    SessionId,
};
use termera_session::{CHUNK_BYTES, ConnectMode, Connector, MAX_SESSIONS, Transport};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf},
    runtime::Builder,
    sync::{mpsc, oneshot, watch},
    task::{JoinSet, LocalSet},
    time::{Instant, sleep_until, timeout},
};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::{
    Screen, Viewport,
    ghostty::{Error as VtError, Limits},
};

const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

type Frames = watch::Sender<Option<Arc<Viewport>>>;
type Sessions = Arc<Mutex<BTreeMap<(Owner, SessionId), Entry>>>;

struct Entry {
    frames: Frames,
    active: Weak<()>,
}

/// Owns the terminal state independently of a rendering surface.
/// The thread keeps all Ghostty handles on their creating thread.
pub struct TerminalRuntime {
    sessions: Sessions,
    register: mpsc::Sender<Registration>,
    stop: CancellationToken,
    thread: Option<thread::JoinHandle<()>>,
}

impl TerminalRuntime {
    pub fn new() -> io::Result<Self> {
        let sessions = Sessions::default();
        let (register, registrations) = mpsc::channel(MAX_SESSIONS);
        let stop = CancellationToken::new();
        let runtime = Builder::new_current_thread().enable_time().build()?;
        let registry = sessions.clone();
        let shutdown = stop.clone();
        let thread = thread::Builder::new()
            .name("termera-terminal".into())
            .spawn(move || {
                LocalSet::new().block_on(&runtime, run(registrations, registry, shutdown));
            })?;
        Ok(Self {
            sessions,
            register,
            stop,
            thread: Some(thread),
        })
    }

    pub fn connector(&self, source: Arc<dyn Connector>) -> impl Connector + use<> {
        TerminalConnector {
            source,
            register: self.register.clone(),
        }
    }

    /// Subscribe to the current viewport. Call after the session becomes active.
    pub fn attach(
        &self,
        owner: Owner,
        id: SessionId,
    ) -> Result<watch::Receiver<Option<Arc<Viewport>>>, Error> {
        self.sessions
            .lock()
            .map_err(|_| Error::Internal)?
            .get(&(owner, id))
            .map(|entry| entry.frames.subscribe())
            .ok_or(Error::NotFound)
    }

    pub fn shutdown(mut self) -> thread::Result<()> {
        self.stop_thread()
    }

    fn stop_thread(&mut self) -> thread::Result<()> {
        self.stop.cancel();
        self.thread.take().map_or(Ok(()), |thread| thread.join())
    }
}

impl Drop for TerminalRuntime {
    fn drop(&mut self) {
        let _ = self.stop_thread();
    }
}

struct TerminalConnector {
    source: Arc<dyn Connector>,
    register: mpsc::Sender<Registration>,
}

impl Connector for TerminalConnector {
    fn capabilities(&self, target: &ConnectionTarget) -> &[Capability] {
        self.source.capabilities(target)
    }

    fn connect<'a>(
        &'a self,
        session: Session,
        profile: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>> {
        Box::pin(async move {
            let source = self.source.connect(session, profile, mode).await?;
            if session.capability != Capability::Terminal {
                return Ok(source);
            }
            let (io, manager) = tokio::io::duplex(CHUNK_BYTES * 2);
            let (ready, admission) = oneshot::channel();
            let stop = CancellationToken::new();
            let release = stop.clone().drop_guard();
            self.register
                .try_send(Registration {
                    session,
                    ready,
                    source,
                    manager,
                    stop,
                })
                .map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => Error::ResourceExhausted,
                    mpsc::error::TrySendError::Closed(_) => Error::Unavailable,
                })?;
            admission.await.map_err(|_| Error::Unavailable)??;
            Ok(Box::new(ManagedTransport {
                io,
                _release: release,
            }) as Box<dyn Transport>)
        })
    }
}

struct Registration {
    session: Session,
    ready: oneshot::Sender<Result<(), Error>>,
    source: Box<dyn Transport>,
    manager: DuplexStream,
    stop: CancellationToken,
}

async fn run(
    mut registrations: mpsc::Receiver<Registration>,
    sessions: Sessions,
    stop: CancellationToken,
) {
    let mut workers = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = workers.join_next(), if !workers.is_empty() => {},
            registration = registrations.recv() => match registration {
                Some(registration) => register(registration, &sessions, &mut workers),
                None => break,
            },
        }
    }
    workers.shutdown().await;
    if let Ok(mut registry) = sessions.lock() {
        registry.clear();
    }
}

fn register(registration: Registration, sessions: &Sessions, workers: &mut JoinSet<()>) {
    let Registration {
        session,
        ready,
        source,
        manager,
        stop,
    } = registration;
    if stop.is_cancelled() {
        return;
    }
    let opened = Screen::new(80, 24, Limits::default())
        .map_err(|_| Error::Unavailable)
        .and_then(|screen| {
            let (frames, active) = admit(sessions, session)?;
            Ok((screen, frames, active))
        });
    match opened {
        Ok((screen, frames, active)) => {
            if ready.send(Ok(())).is_err() {
                return;
            }
            workers.spawn_local(async move {
                let _active = active;
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => {},
                    _ = drive(screen, frames, source, manager) => {},
                }
            });
        }
        Err(error) => {
            let _ = ready.send(Err(error));
        }
    }
}

fn admit(sessions: &Sessions, session: Session) -> Result<(Frames, Arc<()>), Error> {
    let mut entries = sessions.lock().map_err(|_| Error::Internal)?;
    let id = (session.owner, session.id);
    let active = Arc::new(());
    if let Some(entry) = entries.get_mut(&id) {
        if entry.active.upgrade().is_some() {
            return Err(Error::Unavailable);
        }
        entry.active = Arc::downgrade(&active);
        entry.frames.send_replace(None);
        return Ok((entry.frames.clone(), active));
    }
    if entries.len() == MAX_SESSIONS {
        entries.retain(|_, entry| entry.active.upgrade().is_some());
        if entries.len() == MAX_SESSIONS {
            return Err(Error::ResourceExhausted);
        }
    }
    let (frames, _) = watch::channel(None);
    entries.insert(
        id,
        Entry {
            frames: frames.clone(),
            active: Arc::downgrade(&active),
        },
    );
    Ok((frames, active))
}

async fn drive(
    mut screen: Screen,
    frames: Frames,
    source: Box<dyn Transport>,
    manager: DuplexStream,
) -> io::Result<()> {
    let (mut output, mut input) = tokio::io::split(source);
    let (mut manager_input, mut manager_output) = tokio::io::split(manager);
    let mut output_bytes = [0; CHUNK_BYTES];
    let mut input_bytes = [0; CHUNK_BYTES];
    let mut next_frame = Instant::now();
    loop {
        tokio::select! {
            read = output.read(&mut output_bytes) => {
                let size = read?;
                if size == 0 {
                    let now = Instant::now().into_std();
                    let last_frame = screen.synchronized_deadline().map_or(now, |deadline| deadline.max(now));
                    let _ = publish(&mut screen, &frames, last_frame)?;
                    return Ok(());
                }
                let bytes = &output_bytes[..size];
                match screen.ingest(bytes, Instant::now().into_std()) {
                    Ok(replies) => write(&mut input, &replies).await?,
                    Err(VtError::ReplyLimit) => {},
                    Err(_) => return Err(io::ErrorKind::InvalidData.into()),
                }
                manager_output.write_all(bytes).await?;
            }
            read = manager_input.read(&mut input_bytes) => {
                let size = read?;
                if size == 0 { return Ok(()); }
                write(&mut input, &input_bytes[..size]).await?;
            }
            _ = wait_for_frame(screen.next_frame(next_frame.into_std()).map(Instant::from_std)) => {
                let now = Instant::now();
                if publish(&mut screen, &frames, now.into_std())? {
                    next_frame = now + FRAME_INTERVAL;
                }
            }
        }
    }
}

fn publish(screen: &mut Screen, frames: &Frames, now: std::time::Instant) -> io::Result<bool> {
    let viewport = screen
        .viewport(now)
        .map_err(|_| io::ErrorKind::InvalidData)?;
    if let Some(viewport) = viewport {
        frames.send_replace(Some(Arc::new(viewport)));
        Ok(true)
    } else {
        Ok(false)
    }
}

async fn wait_for_frame(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => pending().await,
    }
}

async fn write(input: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    timeout(WRITE_TIMEOUT, async {
        input.write_all(bytes).await?;
        input.flush().await
    })
    .await?
}

struct ManagedTransport {
    io: DuplexStream,
    _release: DropGuard,
}

impl AsyncRead for ManagedTransport {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buffer)
    }
}

impl AsyncWrite for ManagedTransport {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
