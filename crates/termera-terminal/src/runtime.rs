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
use termera_session::{
    CHUNK_BYTES, ConnectMode, Connector, INPUT_CAPACITY, MAX_SESSIONS, PtyResize, PtySize,
    TerminalTransport, Transport,
};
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
    ghostty::{Error as VtError, Key, Limits, MouseButtonEvent, SearchMatch, Snapshot},
};

const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const CELL_WIDTH: u32 = 9;
const CELL_HEIGHT: u32 = 18;

type Frames = watch::Sender<Option<Arc<Viewport>>>;
type Sessions = Arc<Mutex<BTreeMap<(Owner, SessionId), Entry>>>;

#[derive(Clone)]
pub enum TerminalInput {
    Key(Key),
    Commit(String),
    Paste(String),
    Focus(bool),
    Interrupt,
    MousePress { x: f32, y: f32 },
    MouseButton(MouseButtonEvent),
    Resize { columns: u16, rows: u16 },
    Scroll { delta: i32, prompts: bool },
}

impl TerminalInput {
    pub fn can_broadcast(&self) -> bool {
        matches!(
            self,
            Self::Commit(_) | Self::Paste(_) | Self::Key(_) | Self::Interrupt
        ) && self.validate().is_ok()
    }

    fn validate(&self) -> Result<(), Error> {
        match self {
            Self::Commit(text) | Self::Paste(text)
                if text.is_empty() || text.len() > CHUNK_BYTES =>
            {
                Err(Error::InvalidInput)
            }
            Self::Commit(text) if text.chars().any(char::is_control) => Err(Error::InvalidInput),
            _ => Ok(()),
        }
    }

    pub fn parse_key(name: &str) -> Option<Self> {
        let key = match name {
            "enter" => Key::Enter,
            "backspace" => Key::Backspace,
            "delete" => Key::Delete,
            "up" => Key::Up,
            "down" => Key::Down,
            "left" => Key::Left,
            "right" => Key::Right,
            "home" => Key::Home,
            "end" => Key::End,
            "page-up" => Key::PageUp,
            "page-down" => Key::PageDown,
            "insert" => Key::Insert,
            "tab" => Key::Tab,
            "escape" => Key::Escape,
            "interrupt" => return Some(Self::Interrupt),
            _ => return None,
        };
        Some(Self::Key(key))
    }
}

struct InputRequest {
    event: TerminalInput,
    outcome: oneshot::Sender<Result<(), Error>>,
}

enum Command {
    Input(InputRequest),
    Search {
        needle: String,
        outcome: oneshot::Sender<Result<Option<SearchMatch>, Error>>,
    },
    Hyperlink {
        column: u16,
        row: u16,
        outcome: oneshot::Sender<Result<Option<String>, Error>>,
    },
    Snapshot(oneshot::Sender<Result<Snapshot, Error>>),
}

struct Entry {
    frames: Frames,
    active: Weak<()>,
    input: mpsc::Sender<Command>,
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

    /// Encode the event using the session's negotiated terminal modes.
    pub async fn input(
        &self,
        owner: Owner,
        id: SessionId,
        event: TerminalInput,
    ) -> Result<(), Error> {
        event.validate()?;
        let (outcome, result) = oneshot::channel();
        self.enqueue(owner, id, Command::Input(InputRequest { event, outcome }))?;
        result.await.map_err(|_| Error::Unavailable)?
    }

    /// Find the next older match in the bounded history and current screen.
    pub async fn search(
        &self,
        owner: Owner,
        id: SessionId,
        needle: String,
    ) -> Result<Option<SearchMatch>, Error> {
        if needle.is_empty() || needle.len() > CHUNK_BYTES || needle.chars().any(char::is_control) {
            return Err(Error::InvalidInput);
        }
        let (outcome, result) = oneshot::channel();
        self.enqueue(owner, id, Command::Search { needle, outcome })?;
        result.await.map_err(|_| Error::Unavailable)?
    }

    /// Read the OSC 8 target at a viewport cell in the owned session.
    pub async fn hyperlink(
        &self,
        owner: Owner,
        id: SessionId,
        column: u16,
        row: u16,
    ) -> Result<Option<String>, Error> {
        let (outcome, result) = oneshot::channel();
        self.enqueue(
            owner,
            id,
            Command::Hyperlink {
                column,
                row,
                outcome,
            },
        )?;
        result.await.map_err(|_| Error::Unavailable)?
    }

    /// Take an on-demand, in-memory checkpoint for replay.
    pub async fn snapshot(&self, owner: Owner, id: SessionId) -> Result<Snapshot, Error> {
        let (outcome, result) = oneshot::channel();
        self.enqueue(owner, id, Command::Snapshot(outcome))?;
        result.await.map_err(|_| Error::Unavailable)?
    }

    fn enqueue(&self, owner: Owner, id: SessionId, command: Command) -> Result<(), Error> {
        self.sessions
            .lock()
            .map_err(|_| Error::Internal)?
            .get(&(owner, id))
            .ok_or(Error::NotFound)?
            .input
            .try_send(command)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => Error::ResourceExhausted,
                mpsc::error::TrySendError::Closed(_) => Error::Unavailable,
            })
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
            if session.capability != Capability::Terminal {
                return self.source.connect(session, profile, mode).await;
            }
            let source = self.source.connect_terminal(session, profile, mode).await?;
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
    source: TerminalTransport,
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
    let (input, commands) = mpsc::channel(INPUT_CAPACITY);
    let opened = Screen::new(80, 24, Limits::default())
        .map_err(|_| Error::Unavailable)
        .and_then(|screen| {
            let (frames, active) = admit(sessions, session, input)?;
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
                    _ = drive(screen, frames, source, manager, commands) => {},
                }
            });
        }
        Err(error) => {
            let _ = ready.send(Err(error));
        }
    }
}

fn admit(
    sessions: &Sessions,
    session: Session,
    input: mpsc::Sender<Command>,
) -> Result<(Frames, Arc<()>), Error> {
    let mut entries = sessions.lock().map_err(|_| Error::Internal)?;
    let id = (session.owner, session.id);
    let active = Arc::new(());
    if let Some(entry) = entries.get_mut(&id) {
        if entry.active.upgrade().is_some() {
            return Err(Error::Unavailable);
        }
        entry.active = Arc::downgrade(&active);
        entry.input = input;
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
            input,
        },
    );
    Ok((frames, active))
}

async fn drive(
    mut screen: Screen,
    frames: Frames,
    source: TerminalTransport,
    manager: DuplexStream,
    mut commands: mpsc::Receiver<Command>,
) -> io::Result<()> {
    let (mut output, mut input) = tokio::io::split(source.io);
    let resize_pty = source.resize_pty;
    let (mut manager_input, mut manager_output) = tokio::io::split(manager);
    let (writes, mut outbound) = mpsc::channel(2);
    let can_resize = resize_pty.is_some();
    let transmit = async {
        while let Some(request) = outbound.recv().await {
            write_request(&mut input, resize_pty.as_deref(), request).await?;
        }
        Ok(())
    };
    let parse = async {
        let mut output_bytes = [0; CHUNK_BYTES];
        let mut input_bytes = [0; CHUNK_BYTES];
        let mut next_frame = Instant::now();
        loop {
            // Reserve capacity for VT replies while user input is backpressured.
            let accept_input = writes.capacity() > 1;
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
                        Ok(replies) => queue_bytes(&writes, replies).await?,
                        Err(VtError::ReplyLimit) => {},
                        Err(_) => return Err(io::ErrorKind::InvalidData.into()),
                    }
                    manager_output.write_all(bytes).await?;
                }
                read = manager_input.read(&mut input_bytes), if accept_input => {
                    let size = read?;
                    if size == 0 { return Ok(()); }
                    queue_bytes(&writes, input_bytes[..size].to_vec()).await?;
                }
                Some(command) = commands.recv(), if accept_input => match command {
                    Command::Input(command) => {
                        if let Some(request) = prepare_input(&mut screen, can_resize, command)? {
                            writes.send(request).await.map_err(|_| io::ErrorKind::BrokenPipe)?;
                        }
                    }
                    Command::Search { needle, outcome } => {
                        if !outcome.is_closed() {
                            let result = screen.find_next(&needle).map_err(|error| match error {
                                VtError::SizeLimit => Error::ResourceExhausted,
                                _ => Error::Unavailable,
                            });
                            let _ = outcome.send(result);
                        }
                    }
                    Command::Hyperlink { column, row, outcome } => {
                        if !outcome.is_closed() {
                            let terminal = screen.engine();
                            let result = terminal.state().and_then(|grid| {
                                if column < grid.cols && row < grid.rows {
                                    terminal.hyperlink(column, row)
                                } else {
                                    Ok(String::new())
                                }
                            });
                            let _ = outcome.send(result
                                .map(|url| (!url.is_empty()).then_some(url))
                                .map_err(|_| Error::Unavailable));
                        }
                    }
                    Command::Snapshot(outcome) => {
                        if !outcome.is_closed() {
                            let result = screen.engine().snapshot().map_err(|error| match error {
                                VtError::SizeLimit => Error::ResourceExhausted,
                                _ => Error::Unavailable,
                            });
                            let _ = outcome.send(result);
                        }
                    }
                },
                _ = writes.reserve_many(2), if !accept_input => {},
                _ = wait_for_frame(screen.next_frame(next_frame.into_std()).map(Instant::from_std)) => {
                    let now = Instant::now();
                    if publish(&mut screen, &frames, now.into_std())? {
                        next_frame = now + FRAME_INTERVAL;
                    }
                }
            }
        }
    };
    tokio::select! {
        result = parse => result,
        result = transmit => result,
    }
}

struct WriteRequest {
    bytes: Vec<u8>,
    size: Option<PtySize>,
    outcome: Option<oneshot::Sender<Result<(), Error>>>,
}

async fn queue_bytes(writes: &mpsc::Sender<WriteRequest>, bytes: Vec<u8>) -> io::Result<()> {
    if !bytes.is_empty() {
        writes
            .send(WriteRequest {
                bytes,
                size: None,
                outcome: None,
            })
            .await
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
    }
    Ok(())
}

fn prepare_input(
    screen: &mut Screen,
    can_resize: bool,
    command: InputRequest,
) -> io::Result<Option<WriteRequest>> {
    if command.outcome.is_closed() {
        return Ok(None);
    }
    let size = match &command.event {
        TerminalInput::Resize { columns, rows } if can_resize => {
            let current = screen
                .engine()
                .state()
                .map_err(|_| io::ErrorKind::InvalidData)?;
            ((current.cols, current.rows) != (*columns, *rows)).then_some(PtySize {
                columns: *columns,
                rows: *rows,
                width_px: u32::from(*columns) * CELL_WIDTH,
                height_px: u32::from(*rows) * CELL_HEIGHT,
            })
        }
        _ => None,
    };
    let bytes = match command.event {
        TerminalInput::Key(key) => screen.engine().key(key),
        TerminalInput::Commit(text) => Ok(text.into_bytes()),
        TerminalInput::Paste(text) => screen.engine().paste(&text),
        TerminalInput::Focus(active) => screen.engine().focus(active),
        TerminalInput::Interrupt => Ok(vec![3]),
        TerminalInput::MousePress { x, y } => {
            screen.engine().mouse_press(x, y, CELL_WIDTH, CELL_HEIGHT)
        }
        TerminalInput::MouseButton(event) => {
            screen.engine().mouse_button(event, CELL_WIDTH, CELL_HEIGHT)
        }
        TerminalInput::Resize { columns, rows } => {
            screen.resize(columns, rows, CELL_WIDTH, CELL_HEIGHT)
        }
        TerminalInput::Scroll { delta, prompts } => {
            screen.scroll(delta, prompts).map(|()| Vec::new())
        }
    };
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(error) => {
            let code = if error == VtError::PasteRejected {
                Error::PermissionDenied
            } else {
                Error::InvalidInput
            };
            let _ = command.outcome.send(Err(code));
            return Ok(None);
        }
    };
    if bytes.is_empty() && size.is_none() {
        let _ = command.outcome.send(Ok(()));
        return Ok(None);
    }
    Ok(Some(WriteRequest {
        bytes,
        size,
        outcome: Some(command.outcome),
    }))
}

async fn write_request(
    transport: &mut (impl AsyncWrite + Unpin),
    resize_pty: Option<&PtyResize>,
    request: WriteRequest,
) -> io::Result<()> {
    if let (Some(resize), Some(size)) = (resize_pty, request.size)
        && let Err(error) = timeout(WRITE_TIMEOUT, resize(size))
            .await
            .unwrap_or(Err(Error::DeadlineExceeded))
    {
        if let Some(outcome) = request.outcome {
            let _ = outcome.send(Err(error));
        }
        return Err(if error == Error::DeadlineExceeded {
            io::ErrorKind::TimedOut
        } else {
            io::ErrorKind::ConnectionAborted
        }
        .into());
    }
    let result = write(transport, &request.bytes).await;
    if let Some(outcome) = request.outcome {
        let _ = outcome.send(result.as_ref().map(|_| ()).map_err(|error| {
            if error.kind() == io::ErrorKind::TimedOut {
                Error::DeadlineExceeded
            } else {
                Error::Unavailable
            }
        }));
    }
    result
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
