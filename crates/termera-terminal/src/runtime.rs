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
    ghostty::{
        ColorDefaults, Error as VtError, Key, KeyInput, Limits, MouseButtonEvent, SearchMatch,
        Snapshot,
    },
    zmodem::{self, Kind, ZmodemFile, ZmodemSink, ZmodemStatus},
};

const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const ABORT_WRITE_GRACE: Duration = Duration::from_millis(100);

type Frames = watch::Sender<Option<Arc<Viewport>>>;
type Sessions = Arc<Mutex<BTreeMap<(Owner, SessionId), Entry>>>;

#[derive(Clone)]
pub enum TerminalInput {
    Key(Key),
    ModifiedKey {
        key: KeyInput,
        control: bool,
        alt: bool,
    },
    Commit(String),
    Paste(String),
    Focus(bool),
    Interrupt,
    MousePress {
        x: f32,
        y: f32,
    },
    MouseButton(MouseButtonEvent),
    Resize {
        columns: u16,
        rows: u16,
    },
    ResizeGrid {
        columns: u16,
        rows: u16,
        cell: [u16; 2],
    },
    Scroll {
        delta: i32,
        prompts: bool,
    },
}

impl TerminalInput {
    pub fn can_broadcast(&self) -> bool {
        matches!(
            self,
            Self::Commit(_)
                | Self::Paste(_)
                | Self::Key(_)
                | Self::ModifiedKey { .. }
                | Self::Interrupt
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
        let (control, alt, name) = if let Some(name) = name.strip_prefix("ctrl-alt-") {
            (true, true, name)
        } else if let Some(name) = name.strip_prefix("ctrl-") {
            (true, false, name)
        } else if let Some(name) = name.strip_prefix("alt-") {
            (false, true, name)
        } else {
            (false, false, name)
        };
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
            "f1" => Key::F1,
            "f2" => Key::F2,
            "f3" => Key::F3,
            "f4" => Key::F4,
            "f5" => Key::F5,
            "f6" => Key::F6,
            "f7" => Key::F7,
            "f8" => Key::F8,
            "f9" => Key::F9,
            "f10" => Key::F10,
            "f11" => Key::F11,
            "f12" => Key::F12,
            "interrupt" if !control && !alt => return Some(Self::Interrupt),
            _ if (control || alt)
                && name.len() == 1
                && name.as_bytes()[0].is_ascii_alphabetic() =>
            {
                return Some(Self::ModifiedKey {
                    key: KeyInput::Letter(name.as_bytes()[0]),
                    control,
                    alt,
                });
            }
            _ => return None,
        };
        if control || alt {
            Some(Self::ModifiedKey {
                key: KeyInput::Named(key),
                control,
                alt,
            })
        } else {
            Some(Self::Key(key))
        }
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
    ArmZmodem {
        sink: Box<dyn ZmodemSink>,
        cancel_token: CancellationToken,
        outcome: oneshot::Sender<Result<watch::Receiver<ZmodemStatus>, Error>>,
    },
    ArmZmodemSend {
        owner: Owner,
        files: Vec<ZmodemFile>,
        cancel_token: CancellationToken,
        outcome: oneshot::Sender<Result<watch::Receiver<ZmodemStatus>, Error>>,
    },
}

struct Entry {
    frames: Frames,
    active: Weak<()>,
    input: mpsc::Sender<Command>,
    zmodem: zmodem::Handle,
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
        self.connector_with_limits(source, watch::channel(Limits::default()).1)
    }

    /// Snapshot these bounds when admitting each transport. Existing screens
    /// keep their history and never have to replay the terminal stream.
    pub fn connector_with_limits(
        &self,
        source: Arc<dyn Connector>,
        limits: watch::Receiver<Limits>,
    ) -> impl Connector + use<> {
        self.connector_with_display(source, limits, None)
    }

    /// The palette subscription belongs to this connector, never to a
    /// shared runtime or the lifetime of an individual view.
    pub fn connector_with_display(
        &self,
        source: Arc<dyn Connector>,
        limits: watch::Receiver<Limits>,
        colors: Option<watch::Receiver<ColorDefaults>>,
    ) -> impl Connector + use<> {
        TerminalConnector {
            source,
            limits,
            colors,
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

    /// Allow one incoming file on the current transport and subscribe to its status.
    pub async fn arm_zmodem(
        &self,
        owner: Owner,
        id: SessionId,
        sink: Box<dyn ZmodemSink>,
        cancel_token: CancellationToken,
    ) -> Result<watch::Receiver<ZmodemStatus>, Error> {
        let (outcome, result) = oneshot::channel();
        self.enqueue(
            owner,
            id,
            Command::ArmZmodem {
                sink,
                cancel_token,
                outcome,
            },
        )?;
        result.await.map_err(|_| Error::Unavailable)?
    }

    /// Allow an ordered batch of outgoing files on the current transport and
    /// subscribe to their batch status.
    pub async fn arm_zmodem_send(
        &self,
        owner: Owner,
        id: SessionId,
        files: Vec<ZmodemFile>,
        cancel_token: CancellationToken,
    ) -> Result<watch::Receiver<ZmodemStatus>, Error> {
        let (outcome, result) = oneshot::channel();
        self.enqueue(
            owner,
            id,
            Command::ArmZmodemSend {
                owner,
                files,
                cancel_token,
                outcome,
            },
        )?;
        result.await.map_err(|_| Error::Unavailable)?
    }

    /// Signal cancellation of the current receive arm, including any pending target operation.
    pub fn disarm_zmodem(&self, owner: Owner, id: SessionId) -> Result<(), Error> {
        self.zmodem_handle(owner, id)?.disarm(Kind::Receive)
    }

    /// Signal cancellation of the current send arm, including any pending source read.
    pub fn disarm_zmodem_send(&self, owner: Owner, id: SessionId) -> Result<(), Error> {
        self.zmodem_handle(owner, id)?.disarm(Kind::Send)
    }

    /// Subscribe to the current transport's latest transfer status.
    pub fn zmodem_status(
        &self,
        owner: Owner,
        id: SessionId,
    ) -> Result<watch::Receiver<ZmodemStatus>, Error> {
        Ok(self.zmodem_handle(owner, id)?.status)
    }

    fn zmodem_handle(&self, owner: Owner, id: SessionId) -> Result<zmodem::Handle, Error> {
        self.sessions
            .lock()
            .map_err(|_| Error::Internal)?
            .get(&(owner, id))
            .map(|entry| entry.zmodem.clone())
            .ok_or(Error::NotFound)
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
    colors: Option<watch::Receiver<ColorDefaults>>,
    limits: watch::Receiver<Limits>,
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
                    limits: *self.limits.borrow(),
                    colors: self.colors.clone(),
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
    colors: Option<watch::Receiver<ColorDefaults>>,
    limits: Limits,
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
                Some(registration) => register(registration, &sessions, &mut workers, &stop),
                None => break,
            },
        }
    }
    stop.cancel();
    while workers.join_next().await.is_some() {}
    if let Ok(mut registry) = sessions.lock() {
        registry.clear();
    }
}

fn register(
    registration: Registration,
    sessions: &Sessions,
    workers: &mut JoinSet<()>,
    runtime_stop: &CancellationToken,
) {
    let Registration {
        limits,
        mut colors,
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
    let (zmodem, zmodem_handle) = zmodem::Transfer::new();
    let opened = Screen::new(80, 24, limits)
        .and_then(|mut screen| {
            if let Some(rx) = &mut colors {
                screen.set_colors(*rx.borrow_and_update())?;
            }
            Ok(screen)
        })
        .map_err(|_| Error::Unavailable)
        .and_then(|screen| {
            let (frames, active) = admit(sessions, session, input, zmodem_handle)?;
            Ok((screen, frames, active))
        });
    match opened {
        Ok((screen, frames, active)) => {
            if ready.send(Ok(())).is_err() {
                return;
            }
            let runtime_stop = runtime_stop.clone();
            workers.spawn_local(async move {
                let _active = active;
                let shutdown = async {
                    tokio::select! {
                        _ = stop.cancelled() => {},
                        _ = runtime_stop.cancelled() => {},
                    }
                };
                let _ = drive(
                    screen,
                    (frames, colors),
                    source,
                    manager,
                    commands,
                    zmodem,
                    shutdown,
                )
                .await;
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
    zmodem: zmodem::Handle,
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
        entry.zmodem = zmodem;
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
            zmodem,
        },
    );
    Ok((frames, active))
}

async fn drive(
    mut screen: Screen,
    display: (Frames, Option<watch::Receiver<ColorDefaults>>),
    source: TerminalTransport,
    manager: DuplexStream,
    mut commands: mpsc::Receiver<Command>,
    mut zmodem: zmodem::Transfer,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    let (frames, mut colors) = display;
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
            // Reserve capacity for protocol replies while user input is backpressured.
            let capacity = writes.capacity();
            let accept_input = capacity > 1;
            tokio::select! {
                change = async {
                    let Some(rx) = &mut colors else { return pending().await };
                    rx.changed().await.ok().map(|()| *rx.borrow_and_update())
                } => {
                    if let Some(palette) = change {
                        screen.set_colors(palette).map_err(io::Error::other)?;
                    } else {
                        colors = None;
                    }
                }
                read = output.read(&mut output_bytes), if capacity > 0 => {
                    let size = read?;
                    if size == 0 {
                        let prefix = zmodem.take_prefix();
                        forward_output(&mut screen, &mut manager_output, &writes, &prefix, Vec::new()).await?;
                        let now = Instant::now().into_std();
                        let last_frame = screen.synchronized_deadline().map_or(now, |deadline| deadline.max(now));
                        let _ = publish(&mut screen, &frames, last_frame)?;
                        return Ok(());
                    }
                    let (visible, replies) = zmodem.receive(&output_bytes[..size]).await;
                    forward_output(&mut screen, &mut manager_output, &writes, &visible, replies).await?;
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
                    Command::ArmZmodem { sink, cancel_token, outcome } => {
                        if !outcome.is_closed() {
                            let _ = outcome.send(zmodem.arm(sink, cancel_token));
                        }
                    }
                    Command::ArmZmodemSend { owner, files, cancel_token, outcome } => {
                        if !outcome.is_closed() {
                            let _ = outcome.send(zmodem.arm_send(owner, files, cancel_token));
                        }
                    }
                },
                produced = zmodem.pump(), if capacity > 0 => {
                    match produced {
                        Ok(bytes) => queue_bytes(&writes, bytes).await?,
                        Err(reason) => {
                            let (prefix, replies) = zmodem.stop(reason);
                            forward_output(&mut screen, &mut manager_output, &writes, &prefix, replies).await?;
                        }
                    }
                },
                _ = writes.reserve_many(capacity + 1), if !accept_input => {},
                _ = wait_for_frame(screen.next_frame(next_frame.into_std()).map(Instant::from_std)) => {
                    let now = Instant::now();
                    if publish(&mut screen, &frames, now.into_std())? {
                        next_frame = now + FRAME_INTERVAL;
                    }
                }
            }
        }
    };
    let receive = async {
        tokio::select! {
            biased;
            _ = shutdown => (Ok(()), Error::Cancelled),
            result = parse => (result, Error::Unavailable),
        }
    };
    tokio::pin!(transmit);
    let (result, reason, can_reply) = tokio::select! {
        (result, reason) = receive => (result, reason, true),
        result = &mut transmit => (result, Error::Unavailable, false),
    };
    let (_, abort) = zmodem.stop(reason);
    if can_reply && !abort.is_empty() {
        // Release the target immediately and give the ordered writer a short chance to send CAN.
        let enqueue_abort = async {
            let _ = queue_bytes(&writes, abort).await;
            drop(writes);
        };
        let flush = async { tokio::join!(enqueue_abort, transmit) };
        let _ = timeout(ABORT_WRITE_GRACE, flush).await;
    }
    result
}

async fn forward_output(
    screen: &mut Screen,
    manager_output: &mut (impl AsyncWrite + Unpin),
    writes: &mpsc::Sender<WriteRequest>,
    visible: &[u8],
    mut replies: Vec<u8>,
) -> io::Result<()> {
    if !visible.is_empty() {
        match screen.ingest(visible, Instant::now().into_std()) {
            Ok(mut vt_replies) => {
                vt_replies.append(&mut replies);
                replies = vt_replies;
            }
            Err(VtError::ReplyLimit) => {}
            Err(_) => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
    queue_bytes(writes, replies).await?;
    manager_output.write_all(visible).await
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
    let [width, height] = match &command.event {
        TerminalInput::ResizeGrid { cell, .. } => cell.map(u32::from),
        _ => screen.cell_size(),
    };
    let size = match &command.event {
        TerminalInput::Resize { columns, rows }
        | TerminalInput::ResizeGrid { columns, rows, .. }
            if can_resize =>
        {
            let current = screen
                .input_engine()
                .state()
                .map_err(|_| io::ErrorKind::InvalidData)?;
            let changed = (current.cols, current.rows) != (*columns, *rows)
                || screen.cell_size() != [width, height];
            changed.then_some(PtySize {
                columns: *columns,
                rows: *rows,
                width_px: u32::from(*columns) * width,
                height_px: u32::from(*rows) * height,
            })
        }
        _ => None,
    };
    let bytes = match command.event {
        TerminalInput::Key(key) => screen.input_engine().key(key),
        TerminalInput::ModifiedKey { key, control, alt } => {
            screen.input_engine().encode_key(key, control, alt)
        }
        TerminalInput::Commit(text) => Ok(text.into_bytes()),
        TerminalInput::Paste(text) => screen.input_engine().paste(&text),
        TerminalInput::Focus(active) => screen.input_engine().focus(active),
        TerminalInput::Interrupt => Ok(vec![3]),
        TerminalInput::MousePress { x, y } => {
            screen.input_engine().mouse_press(x, y, width, height)
        }
        TerminalInput::MouseButton(event) => {
            screen.input_engine().mouse_button(event, width, height)
        }
        TerminalInput::Resize { columns, rows }
        | TerminalInput::ResizeGrid { columns, rows, .. } => {
            screen.resize(columns, rows, width, height)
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
