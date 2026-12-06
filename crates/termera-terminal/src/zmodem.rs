// SPDX-License-Identifier: GPL-3.0-only

//! Batch ZMODEM transfer capability for explicitly armed terminal sessions.

mod wire;

use std::{
    borrow::Cow,
    future::pending,
    mem,
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::Duration,
};

use termera_domain::{CapabilityFuture, Error, Owner, RequestContext, files::FileReader};
use tokio::{
    sync::watch,
    time::{Instant, sleep_until},
};
use tokio_util::sync::CancellationToken;

use self::wire::{
    CAN_LIMIT, CANFC32, CANFDX, Crc, Event, Wire, ZABORT, ZACK, ZCAN, ZCBIN, ZCRCE, ZCRCG, ZCRCQ,
    ZCRCW, ZDATA, ZDLE, ZEOF, ZFERR, ZFILE, ZFIN, ZNAK, ZRINIT, ZRPOS, ZRQINIT, ZSINIT, ZSKIP,
    frame, packet, reply,
};

const START: [&[u8; 6]; 2] = [b"**\x18B00", b"**\x18B01"];
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BATCH_FILES: u32 = 1024;
const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 1024;
const MAX_NAME_BYTES: usize = 255;
const MAX_RESTARTS: u8 = 16;
const SUBPACKET_BYTES: u32 = 8 * 1024;
const FILE_MODE: &str = "100644";

/// Creates a staged destination for the sanitized basename and declared length.
/// The sink chooses the destination and applies its platform's filename rules.
pub trait ZmodemSink: Send + Sync + 'static {
    fn open<'a>(&'a self, name: &'a str, size: u64) -> CapabilityFuture<'a, Box<dyn ZmodemTarget>>;
}

/// Stores chunks in order. Dropping an unpublished target must discard the staging data.
/// Futures must yield for I/O and release unpublished data when cancelled by being dropped.
pub trait ZmodemTarget: Send + 'static {
    fn write<'a>(&'a mut self, chunk: &'a [u8]) -> CapabilityFuture<'a, ()>;

    /// Publish atomically, returning `Error::Conflict` if the destination already exists.
    fn commit(self: Box<Self>) -> CapabilityFuture<'static, ()>;
}

/// Progress of the armed batch.
///
/// Both directions start as `Waiting` and end as `Completed`, `Failed` or `Cancelled`.
/// `Receiving` and `Sending` report the peer's file, the byte offset reached in the
/// current file and the number of files already published or acknowledged in the batch;
/// a `ZRPOS` restart can move a send offset backwards.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ZmodemStatus {
    Idle,
    Waiting,
    Receiving {
        name: String,
        size: u64,
        bytes: u64,
        files: u32,
    },
    Sending {
        name: String,
        size: u64,
        bytes: u64,
        files: u32,
    },
    Completed,
    Failed(Error),
    Cancelled,
}

/// One file of an armed send batch, offered in list order.
pub struct ZmodemFile {
    pub name: String,
    pub source: Box<dyn FileReader>,
}

impl ZmodemFile {
    pub fn new(name: impl Into<String>, source: Box<dyn FileReader>) -> Self {
        Self {
            name: name.into(),
            source,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    Receive,
    Send,
}

struct Arm {
    cancel: CancellationToken,
    kind: Kind,
}

type Cancel = Arc<Mutex<Option<Arm>>>;

#[derive(Clone)]
pub(crate) struct Handle {
    pub(crate) status: watch::Receiver<ZmodemStatus>,
    cancel: Cancel,
}

impl Handle {
    /// Cancel the active arm only when it runs in the requested direction.
    pub(crate) fn disarm(&self, kind: Kind) -> Result<(), Error> {
        let active = self.cancel.lock().map_err(|_| Error::Internal)?;
        match active.as_ref() {
            Some(arm) if arm.kind == kind => {
                arm.cancel.cancel();
                Ok(())
            }
            _ => Err(Error::NotFound),
        }
    }
}

pub(crate) struct Transfer {
    status: watch::Sender<ZmodemStatus>,
    cancel: Cancel,
    attempt: Option<Attempt>,
    prefix: Vec<u8>,
    drain: Option<Drain>,
    trailer: Trailer,
}

struct Drain {
    until: Instant,
    cans: u8,
}

/// Trailer bytes of the peer's final hex header, which must not reach the screen.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Trailer {
    #[default]
    None,
    Cr,
    Lf,
}

/// Cancellation and idle deadline shared by the receive and send steps.
struct Control {
    cancel: CancellationToken,
    deadline: Instant,
}

impl Transfer {
    pub(crate) fn new() -> (Self, Handle) {
        let (status, watched) = watch::channel(ZmodemStatus::Idle);
        let cancel = Cancel::default();
        let handle = Handle {
            status: watched,
            cancel: cancel.clone(),
        };
        let transfer = Self {
            status,
            cancel,
            attempt: None,
            prefix: Vec::new(),
            drain: None,
            trailer: Trailer::None,
        };
        (transfer, handle)
    }

    pub(crate) fn arm(
        &mut self,
        sink: Box<dyn ZmodemSink>,
        cancel_token: CancellationToken,
    ) -> Result<watch::Receiver<ZmodemStatus>, Error> {
        self.begin(
            Kind::Receive,
            Direction::Receive(Receiving {
                sink,
                phase: Phase::AwaitFile,
                offered: 0,
                files: 0,
                last: None,
            }),
            cancel_token,
        )
    }

    pub(crate) fn arm_send(
        &mut self,
        owner: Owner,
        files: Vec<ZmodemFile>,
        cancel_token: CancellationToken,
    ) -> Result<watch::Receiver<ZmodemStatus>, Error> {
        if cancel_token.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if files.is_empty() {
            return Err(Error::InvalidInput);
        }
        if files.len() > MAX_BATCH_FILES as usize {
            return Err(Error::ResourceExhausted);
        }
        let mut prepared = Vec::with_capacity(files.len());
        for ZmodemFile { name, source } in files {
            let size = source.size().ok_or(Error::InvalidInput)?;
            if size > MAX_FILE_BYTES {
                return Err(Error::ResourceExhausted);
            }
            let name = sanitized_name(&name)?.to_owned();
            let metadata = file_metadata(&name, size);
            if metadata.len() > MAX_METADATA_BYTES {
                return Err(Error::ResourceExhausted);
            }
            prepared.push(PreparedFile {
                name,
                metadata,
                size,
                source,
            });
        }
        self.begin(
            Kind::Send,
            Direction::Send(Sender {
                owner,
                files: prepared,
                index: 0,
                completed: 0,
                phase: SendPhase::Ready,
                crc: Crc::Crc16,
                position: 0,
                header_pending: true,
                sync_pending: true,
                restarts: 0,
            }),
            cancel_token,
        )
    }

    fn begin(
        &mut self,
        kind: Kind,
        direction: Direction,
        cancel_token: CancellationToken,
    ) -> Result<watch::Receiver<ZmodemStatus>, Error> {
        if cancel_token.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let now = Instant::now();
        if self.attempt.is_some() || self.drain.as_ref().is_some_and(|drain| drain.until > now) {
            return Err(Error::Conflict);
        }
        let cancel = cancel_token.child_token();
        *self.cancel.lock().map_err(|_| Error::Internal)? = Some(Arm {
            cancel: cancel.clone(),
            kind,
        });
        self.drain = None;
        self.trailer = Trailer::None;
        self.attempt = Some(Attempt {
            cancel,
            deadline: now + IDLE_TIMEOUT,
            wire: None,
            trailer: Trailer::None,
            direction,
        });
        self.status.send_replace(ZmodemStatus::Waiting);
        Ok(self.status.subscribe())
    }

    pub(crate) async fn receive<'a>(&mut self, input: &'a [u8]) -> (Cow<'a, [u8]>, Vec<u8>) {
        let input = self.after_drain(input);
        let input = self.after_trailer(input);
        if let Some(reason) = self.attempt.as_ref().and_then(Attempt::stop_reason) {
            let (mut visible, reply) = self.stop(reason);
            visible.extend_from_slice(self.after_drain(input));
            return (Cow::Owned(visible), reply);
        }
        let Some(attempt) = &mut self.attempt else {
            return (Cow::Borrowed(input), Vec::new());
        };
        if attempt.wire.is_some() {
            attempt.deadline = Instant::now() + IDLE_TIMEOUT;
        }
        let mut visible = Vec::new();
        let mut replies = Vec::new();
        for (index, &byte) in input.iter().enumerate() {
            let Some(wire) = &mut attempt.wire else {
                self.prefix.push(byte);
                while !START.iter().any(|start| start.starts_with(&self.prefix)) {
                    visible.push(self.prefix.remove(0));
                }
                if self.prefix.len() == START[0].len() {
                    attempt.wire = Some(Wire::start(byte - b'0'));
                    attempt.deadline = Instant::now() + IDLE_TIMEOUT;
                    self.prefix.clear();
                }
                continue;
            };
            let result = match wire.push(byte) {
                Ok(Some(event)) => attempt.handle(event, &self.status, &mut replies).await,
                Ok(None) => continue,
                Err(reason) => Err(reason),
            };
            match result {
                Ok(false) => attempt.deadline = Instant::now() + IDLE_TIMEOUT,
                Ok(true) => {
                    self.trailer = attempt.trailer;
                    self.finish(ZmodemStatus::Completed);
                    visible.extend_from_slice(self.after_trailer(&input[index + 1..]));
                    break;
                }
                Err(reason) => {
                    let (_, abort) = self.stop(reason);
                    replies.extend(abort);
                    visible.extend_from_slice(self.after_drain(&input[index + 1..]));
                    break;
                }
            }
        }
        (Cow::Owned(visible), replies)
    }

    fn after_drain<'a>(&mut self, input: &'a [u8]) -> &'a [u8] {
        let now = Instant::now();
        let Some(mut drain) = self.drain.take().filter(|drain| drain.until > now) else {
            return input;
        };
        for (index, &byte) in input.iter().enumerate() {
            if drain.cans == CAN_LIMIT {
                if !matches!(byte, ZDLE | 0x08) {
                    return &input[index..];
                }
            } else if byte == ZDLE {
                drain.cans += 1;
            } else {
                drain.cans = 0;
            }
        }
        drain.until = now + IDLE_TIMEOUT;
        self.drain = Some(drain);
        &[]
    }

    fn after_trailer<'a>(&mut self, input: &'a [u8]) -> &'a [u8] {
        let mut index = 0;
        while index < input.len() {
            let byte = input[index] & 0x7f;
            match self.trailer {
                Trailer::None => break,
                Trailer::Cr => {
                    self.trailer = Trailer::Lf;
                    if byte == b'\r' {
                        index += 1;
                    } else if byte == b'\n' {
                        index += 1;
                        self.trailer = Trailer::None;
                    } else {
                        self.trailer = Trailer::None;
                    }
                }
                Trailer::Lf => {
                    self.trailer = Trailer::None;
                    if byte == b'\n' {
                        index += 1;
                    }
                }
            }
        }
        &input[index..]
    }

    pub(crate) fn take_prefix(&mut self) -> Vec<u8> {
        mem::take(&mut self.prefix)
    }

    /// Produce the next bounded run of sender output. Pending while the transfer
    /// waits for peer input or no arm is active; returns the stop reason otherwise.
    pub(crate) async fn pump(&mut self) -> Result<Vec<u8>, Error> {
        let Some(attempt) = self.attempt.as_mut() else {
            if let Some(until) = self.drain.as_ref().map(|drain| drain.until) {
                sleep_until(until).await;
                return Err(Error::DeadlineExceeded);
            }
            return pending().await;
        };
        if let Some(reason) = attempt.stop_reason() {
            return Err(reason);
        }
        let control = Control {
            cancel: attempt.cancel.clone(),
            deadline: attempt.deadline,
        };
        let output = match &mut attempt.direction {
            Direction::Send(sender) => sender.next(&control, &self.status).await?,
            Direction::Receive(_) => idle(&control).await?,
        };
        attempt.deadline = Instant::now() + IDLE_TIMEOUT;
        Ok(output)
    }

    pub(crate) fn stop(&mut self, reason: Error) -> (Vec<u8>, Vec<u8>) {
        let mut reply = Vec::new();
        if let Some(attempt) = &self.attempt {
            if let Some(wire) = &attempt.wire {
                // An aborted frame may still have payload in the transport buffers.
                self.drain = Some(Drain {
                    until: Instant::now() + IDLE_TIMEOUT,
                    cans: if wire.cancelled() { CAN_LIMIT } else { 0 },
                });
                wire::abort(&mut reply);
            }
            self.finish(if reason == Error::Cancelled {
                ZmodemStatus::Cancelled
            } else {
                ZmodemStatus::Failed(reason)
            });
        } else {
            self.drain = None;
        }
        (self.take_prefix(), reply)
    }

    fn finish(&mut self, status: ZmodemStatus) {
        self.attempt = None;
        if let Ok(mut cancel) = self.cancel.lock() {
            *cancel = None;
        }
        self.status.send_replace(status);
    }
}

struct Attempt {
    cancel: CancellationToken,
    deadline: Instant,
    wire: Option<Wire>,
    trailer: Trailer,
    direction: Direction,
}

enum Direction {
    Receive(Receiving),
    Send(Sender),
}

struct Receiving {
    sink: Box<dyn ZmodemSink>,
    phase: Phase,
    /// Files offered by the peer, bounded by `MAX_BATCH_FILES`.
    offered: u32,
    /// Files published in this batch.
    files: u32,
    /// Declared size of the most recently published file.
    last: Option<u64>,
}

enum Phase {
    AwaitFile,
    Attention,
    Metadata,
    File(File),
    Published,
    Finishing,
}

struct File {
    name: String,
    size: u64,
    bytes: u64,
    target: Box<dyn ZmodemTarget>,
}

impl File {
    fn status(&self, files: u32) -> ZmodemStatus {
        ZmodemStatus::Receiving {
            name: self.name.clone(),
            size: self.size,
            bytes: self.bytes,
            files,
        }
    }
}

impl Attempt {
    fn stop_reason(&self) -> Option<Error> {
        if self.cancel.is_cancelled() {
            Some(Error::Cancelled)
        } else if Instant::now() >= self.deadline {
            Some(Error::DeadlineExceeded)
        } else {
            None
        }
    }

    async fn handle(
        &mut self,
        event: Event,
        status: &watch::Sender<ZmodemStatus>,
        replies: &mut Vec<u8>,
    ) -> Result<bool, Error> {
        if let Some(reason) = self.stop_reason() {
            return Err(reason);
        }
        let control = Control {
            cancel: self.cancel.clone(),
            deadline: self.deadline,
        };
        match event {
            Event::Header {
                kind,
                position,
                crc,
            } => match &mut self.direction {
                Direction::Receive(receiving) => {
                    let wire = self.wire.as_mut().ok_or(Error::Internal)?;
                    let header = PeerHeader {
                        kind,
                        position,
                        crc,
                    };
                    receive_header(receiving, wire, &control, header, status, replies).await?;
                }
                Direction::Send(sender) => {
                    if sender.handle(kind, position, status, replies)? {
                        // The receiver's `ZFIN` is a hex header followed by `\r\n`.
                        self.trailer = Trailer::Cr;
                        return Ok(true);
                    }
                }
            },
            Event::Packet { bytes, end } => match &mut self.direction {
                Direction::Receive(receiving) => {
                    receive_packet(receiving, &control, &bytes, end, status, replies).await?;
                }
                Direction::Send(_) => return Err(Error::InvalidInput),
            },
            Event::Finished => match &mut self.direction {
                Direction::Receive(_) => return Ok(true),
                Direction::Send(_) => return Err(Error::InvalidInput),
            },
        }
        Ok(false)
    }
}

/// A header the peer sent, decoded by `Wire` and handed to the transfer state.
struct PeerHeader {
    kind: u8,
    position: u32,
    crc: Crc,
}

async fn receive_header(
    receiving: &mut Receiving,
    wire: &mut Wire,
    control: &Control,
    header: PeerHeader,
    status: &watch::Sender<ZmodemStatus>,
    replies: &mut Vec<u8>,
) -> Result<(), Error> {
    let PeerHeader {
        kind,
        position,
        crc,
    } = header;
    if matches!(kind, ZABORT | ZFERR) {
        return Err(if kind == ZABORT {
            Error::Cancelled
        } else {
            Error::Unavailable
        });
    }
    let ready = u32::from_le_bytes([0, 0, 0, CANFDX | CANFC32]);
    let phase = mem::replace(&mut receiving.phase, Phase::AwaitFile);
    receiving.phase = match (phase, kind) {
        (Phase::AwaitFile, ZRQINIT | ZRINIT) => {
            reply(replies, ZRINIT, ready);
            Phase::AwaitFile
        }
        (Phase::AwaitFile, ZSINIT) => {
            wire.expect_packet(crc);
            Phase::Attention
        }
        (Phase::AwaitFile | Phase::Published, ZFILE) => {
            wire.expect_packet(crc);
            Phase::Metadata
        }
        (Phase::File(file), ZDATA) if u64::from(position) == file.bytes => {
            wire.expect_packet(crc);
            Phase::File(file)
        }
        (Phase::File(file), ZEOF)
            if u64::from(position) == file.bytes && file.bytes == file.size =>
        {
            bounded(&control.cancel, control.deadline, file.target.commit()).await?;
            receiving.files += 1;
            receiving.last = Some(file.size);
            status.send_replace(ZmodemStatus::Receiving {
                name: file.name,
                size: file.size,
                bytes: file.size,
                files: receiving.files,
            });
            reply(replies, ZRINIT, ready);
            Phase::Published
        }
        (Phase::Published, ZEOF) if receiving.last == Some(u64::from(position)) => {
            reply(replies, ZRINIT, ready);
            Phase::Published
        }
        (Phase::AwaitFile | Phase::Published, ZFIN) => {
            reply(replies, ZFIN, 0);
            wire.expect_finish();
            Phase::Finishing
        }
        _ => return Err(Error::InvalidInput),
    };
    Ok(())
}

async fn receive_packet(
    receiving: &mut Receiving,
    control: &Control,
    chunk: &[u8],
    end: u8,
    status: &watch::Sender<ZmodemStatus>,
    replies: &mut Vec<u8>,
) -> Result<(), Error> {
    match &mut receiving.phase {
        Phase::Attention if end == ZCRCW => {
            // The sender's attention string has no application-side effects.
            reply(replies, ZACK, 1);
            receiving.phase = Phase::AwaitFile;
        }
        Phase::Metadata if end == ZCRCW => {
            let (name, size) = parse_metadata(chunk)?;
            if receiving.offered == MAX_BATCH_FILES {
                return Err(Error::ResourceExhausted);
            }
            receiving.offered += 1;
            let opened = bounded(
                &control.cancel,
                control.deadline,
                receiving.sink.open(name, size),
            )
            .await;
            let target = match opened {
                Ok(target) => target,
                Err(error) => {
                    if matches!(error, Error::Cancelled | Error::DeadlineExceeded) {
                        return Err(error);
                    }
                    // A destination this sink will not open is skipped and the batch continues.
                    reply(replies, ZSKIP, 0);
                    receiving.phase = Phase::AwaitFile;
                    return Ok(());
                }
            };
            let file = File {
                name: name.into(),
                size,
                bytes: 0,
                target,
            };
            status.send_replace(file.status(receiving.files));
            receiving.phase = Phase::File(file);
            reply(replies, ZRPOS, 0);
        }
        Phase::File(file) => {
            let next = file.bytes + chunk.len() as u64;
            if next > file.size {
                return Err(Error::InvalidInput);
            }
            if !chunk.is_empty() {
                bounded(&control.cancel, control.deadline, file.target.write(chunk)).await?;
                file.bytes = next;
                status.send_replace(file.status(receiving.files));
            }
            if matches!(end, ZCRCQ | ZCRCW) {
                reply(replies, ZACK, file.bytes as u32);
            }
        }
        _ => return Err(Error::InvalidInput),
    }
    Ok(())
}

/// One validated file of the armed send list.
struct PreparedFile {
    name: String,
    metadata: String,
    size: u64,
    source: Box<dyn FileReader>,
}

struct Sender {
    owner: Owner,
    files: Vec<PreparedFile>,
    /// Index of the file being sent, or `files.len()` once the batch is delivered.
    index: usize,
    /// Files acknowledged by the receiver in this batch.
    completed: u32,
    phase: SendPhase,
    crc: Crc,
    position: u64,
    header_pending: bool,
    sync_pending: bool,
    restarts: u8,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SendPhase {
    Ready,
    Position,
    Data,
    Ack,
    Eof,
    Between,
    Finish,
    AwaitFin,
}

impl Sender {
    fn handle(
        &mut self,
        kind: u8,
        position: u32,
        status: &watch::Sender<ZmodemStatus>,
        replies: &mut Vec<u8>,
    ) -> Result<bool, Error> {
        match kind {
            ZRINIT => self.on_rinit(position, status, replies)?,
            ZRPOS => self.on_position(u64::from(position), status)?,
            ZACK => self.on_ack(u64::from(position), status)?,
            ZNAK => self.on_nak(status, replies)?,
            ZRQINIT => {}
            ZABORT | ZCAN => return Err(Error::Cancelled),
            ZFERR | ZSKIP => self.skip(status, replies)?,
            ZFIN if matches!(self.phase, SendPhase::Finish | SendPhase::AwaitFin) => {
                replies.extend_from_slice(b"OO");
                return Ok(true);
            }
            // A receiver that ends the batch straight after `ZEOF`, without a `ZRINIT`.
            ZFIN if self.phase == SendPhase::Between => {
                self.complete(status);
                replies.extend_from_slice(b"OO");
                return Ok(true);
            }
            _ => return Err(Error::InvalidInput),
        }
        Ok(false)
    }

    fn on_rinit(
        &mut self,
        position: u32,
        status: &watch::Sender<ZmodemStatus>,
        replies: &mut Vec<u8>,
    ) -> Result<(), Error> {
        match self.phase {
            SendPhase::AwaitFin => return Ok(()),
            SendPhase::Between => {
                self.complete(status);
                if self.index == self.files.len() {
                    reply(replies, ZFIN, 0);
                    self.phase = SendPhase::Finish;
                } else {
                    self.start_file(replies);
                    self.report(status);
                }
                return Ok(());
            }
            SendPhase::Finish => {
                reply(replies, ZFIN, 0);
                self.phase = SendPhase::AwaitFin;
                return Ok(());
            }
            SendPhase::Ready => {}
            _ => self.restart()?,
        }
        self.crc = if ((position >> 24) as u8 & CANFC32) != 0 {
            Crc::Crc32
        } else {
            Crc::Crc16
        };
        self.start_file(replies);
        self.report(status);
        Ok(())
    }

    /// Count the file whose `ZEOF` the receiver acknowledged and advance to the next.
    fn complete(&mut self, status: &watch::Sender<ZmodemStatus>) {
        self.completed = self.completed.saturating_add(1);
        if let Some(file) = self.files.get(self.index) {
            status.send_replace(ZmodemStatus::Sending {
                name: file.name.clone(),
                size: file.size,
                bytes: file.size,
                files: self.completed,
            });
        }
        self.index += 1;
        self.restarts = 0;
    }

    /// Emit `ZFILE` for the current file and wait for its `ZRPOS`.
    fn start_file(&mut self, replies: &mut Vec<u8>) {
        self.position = 0;
        self.header_pending = true;
        self.sync_pending = true;
        self.phase = SendPhase::Position;
        self.send_file(replies);
    }

    /// Drop a file the receiver refused and continue with the next one.
    fn skip(
        &mut self,
        status: &watch::Sender<ZmodemStatus>,
        replies: &mut Vec<u8>,
    ) -> Result<(), Error> {
        if matches!(self.phase, SendPhase::Ready | SendPhase::AwaitFin)
            || self.index >= self.files.len()
        {
            return Err(Error::InvalidInput);
        }
        self.index += 1;
        self.restarts = 0;
        if self.index == self.files.len() {
            reply(replies, ZFIN, 0);
            self.phase = SendPhase::Finish;
        } else {
            self.start_file(replies);
            self.report(status);
        }
        Ok(())
    }

    fn on_position(
        &mut self,
        position: u64,
        status: &watch::Sender<ZmodemStatus>,
    ) -> Result<(), Error> {
        if position > self.size() {
            return Err(Error::InvalidInput);
        }
        match self.phase {
            SendPhase::Ready | SendPhase::AwaitFin => return Err(Error::InvalidInput),
            SendPhase::Position => {}
            _ => self.restart()?,
        }
        self.position = position;
        self.header_pending = true;
        self.sync_pending = true;
        self.phase = SendPhase::Data;
        self.report(status);
        Ok(())
    }

    fn on_ack(&mut self, position: u64, status: &watch::Sender<ZmodemStatus>) -> Result<(), Error> {
        if self.phase != SendPhase::Ack {
            return Ok(());
        }
        if position > self.position {
            return Err(Error::InvalidInput);
        }
        let behind = position < self.position;
        if behind {
            self.restart()?;
        }
        self.position = position;
        self.header_pending = true;
        self.sync_pending = behind;
        self.phase = SendPhase::Data;
        self.report(status);
        Ok(())
    }

    fn on_nak(
        &mut self,
        status: &watch::Sender<ZmodemStatus>,
        replies: &mut Vec<u8>,
    ) -> Result<(), Error> {
        match self.phase {
            SendPhase::Position => {
                self.restart()?;
                self.send_file(replies);
            }
            SendPhase::Data | SendPhase::Ack | SendPhase::Eof => {
                self.restart()?;
                self.header_pending = true;
                self.sync_pending = true;
                self.phase = SendPhase::Data;
                self.report(status);
            }
            _ => {}
        }
        Ok(())
    }

    fn restart(&mut self) -> Result<(), Error> {
        self.restarts = self.restarts.saturating_add(1);
        if self.restarts > MAX_RESTARTS {
            return Err(Error::ResourceExhausted);
        }
        Ok(())
    }

    fn send_file(&self, replies: &mut Vec<u8>) {
        if let Some(file) = self.files.get(self.index) {
            frame(replies, ZFILE, u32::from(ZCBIN) << 24, self.crc);
            packet(replies, file.metadata.as_bytes(), ZCRCW, self.crc);
        }
    }

    fn size(&self) -> u64 {
        self.files.get(self.index).map_or(0, |file| file.size)
    }

    fn report(&self, status: &watch::Sender<ZmodemStatus>) {
        if let Some(file) = self.files.get(self.index) {
            status.send_replace(ZmodemStatus::Sending {
                name: file.name.clone(),
                size: file.size,
                bytes: self.position,
                files: self.completed,
            });
        }
    }

    async fn next(
        &mut self,
        control: &Control,
        status: &watch::Sender<ZmodemStatus>,
    ) -> Result<Vec<u8>, Error> {
        match self.phase {
            SendPhase::Data => self.data(control, status).await,
            SendPhase::Eof => {
                let mut output = Vec::new();
                frame(&mut output, ZEOF, self.size() as u32, self.crc);
                self.phase = SendPhase::Between;
                Ok(output)
            }
            SendPhase::Ready
            | SendPhase::Position
            | SendPhase::Ack
            | SendPhase::Between
            | SendPhase::Finish
            | SendPhase::AwaitFin => idle(control).await,
        }
    }

    async fn data(
        &mut self,
        control: &Control,
        status: &watch::Sender<ZmodemStatus>,
    ) -> Result<Vec<u8>, Error> {
        let mut output = Vec::new();
        if self.header_pending {
            frame(&mut output, ZDATA, self.position as u32, self.crc);
            self.header_pending = false;
            return Ok(output);
        }
        let remaining = self.size() - self.position;
        if remaining == 0 {
            packet(&mut output, &[], ZCRCE, self.crc);
            self.phase = SendPhase::Eof;
            return Ok(output);
        }
        // Every declared size is bounded by `MAX_FILE_BYTES`, so it fits in `u32`.
        let limit =
            NonZeroU32::new(SUBPACKET_BYTES.min(remaining as u32)).ok_or(Error::Internal)?;
        let cancelled = || control.cancel.is_cancelled();
        let request = RequestContext::new(self.owner, control.deadline.into_std(), &cancelled);
        let position = self.position;
        let index = self.index;
        let file = self.files.get_mut(index).ok_or(Error::Internal)?;
        let read = file.source.read_range(request, position, limit);
        let chunk = bounded(&control.cancel, control.deadline, read).await?;
        if chunk.is_empty() || chunk.len() > limit.get() as usize {
            return Err(Error::SourceChanged);
        }
        let last = position + chunk.len() as u64 == self.size();
        let end = if last {
            ZCRCE
        } else if self.sync_pending {
            ZCRCW
        } else {
            ZCRCG
        };
        packet(&mut output, &chunk, end, self.crc);
        self.position += chunk.len() as u64;
        self.header_pending = false;
        self.sync_pending = false;
        match end {
            ZCRCE => self.phase = SendPhase::Eof,
            ZCRCW => self.phase = SendPhase::Ack,
            _ => {}
        }
        self.report(status);
        Ok(output)
    }
}

async fn idle(control: &Control) -> Result<Vec<u8>, Error> {
    tokio::select! {
        biased;
        _ = control.cancel.cancelled() => Err(Error::Cancelled),
        _ = sleep_until(control.deadline) => Err(Error::DeadlineExceeded),
    }
}

async fn bounded<T>(
    cancel: &CancellationToken,
    deadline: Instant,
    operation: CapabilityFuture<'_, T>,
) -> Result<T, Error> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        _ = sleep_until(deadline) => Err(Error::DeadlineExceeded),
        result = operation => result,
    }
}

fn parse_metadata(chunk: &[u8]) -> Result<(&str, u64), Error> {
    if chunk.len() > MAX_METADATA_BYTES {
        return Err(Error::ResourceExhausted);
    }
    let mut fields = chunk.split(|&byte| byte == 0);
    let (Some(path), Some(attributes), Some(_)) = (fields.next(), fields.next(), fields.next())
    else {
        return Err(Error::InvalidInput);
    };
    let path = std::str::from_utf8(path).map_err(|_| Error::InvalidInput)?;
    let name = sanitized_name(path)?;
    let size = attributes
        .split(|&byte| byte == b' ')
        .next()
        .filter(|size| size.iter().all(u8::is_ascii_digit))
        .and_then(|size| std::str::from_utf8(size).ok()?.parse::<u64>().ok())
        .ok_or(Error::InvalidInput)?;
    if size > MAX_FILE_BYTES {
        return Err(Error::ResourceExhausted);
    }
    Ok((name, size))
}

fn sanitized_name(path: &str) -> Result<&str, Error> {
    if path.chars().any(char::is_control) {
        return Err(Error::InvalidInput);
    }
    let basename = path.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = match basename.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => &basename[2..],
        _ => basename,
    };
    if matches!(name, "" | "." | "..") || name.contains(':') || name.len() > MAX_NAME_BYTES {
        return Err(Error::InvalidInput);
    }
    Ok(name)
}

fn file_metadata(name: &str, size: u64) -> String {
    format!("{name}\0{size} 0 {FILE_MODE} 0 0\0")
}
