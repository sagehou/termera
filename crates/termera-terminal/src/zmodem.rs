// SPDX-License-Identifier: GPL-3.0-only

//! Single-file receive capability for explicitly armed terminal sessions.

mod wire;

use std::{
    borrow::Cow,
    future::{Future, pending},
    mem,
    sync::{Arc, Mutex},
    time::Duration,
};

use termera_domain::{CapabilityFuture, Error};
use tokio::{
    sync::watch,
    time::{Instant, sleep_until},
};
use tokio_util::sync::CancellationToken;

use self::wire::{
    CAN_LIMIT, CANFC32, CANFDX, Crc, Event, Wire, ZABORT, ZACK, ZCRCQ, ZCRCW, ZDATA, ZDLE, ZEOF,
    ZFERR, ZFILE, ZFIN, ZRINIT, ZRPOS, ZRQINIT, ZSINIT, reply,
};

const START: [&[u8; 6]; 2] = [b"**\x18B00", b"**\x18B01"];
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 1024;
const MAX_NAME_BYTES: usize = 255;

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ZmodemStatus {
    Idle,
    Waiting,
    Receiving { name: String, size: u64, bytes: u64 },
    Completed,
    Failed(Error),
    Cancelled,
}

type Cancel = Arc<Mutex<Option<CancellationToken>>>;

#[derive(Clone)]
pub(crate) struct Handle {
    pub(crate) status: watch::Receiver<ZmodemStatus>,
    cancel: Cancel,
}

impl Handle {
    pub(crate) fn disarm(&self) -> Result<(), Error> {
        if let Some(cancel) = self.cancel.lock().map_err(|_| Error::Internal)?.as_ref() {
            cancel.cancel();
        }
        Ok(())
    }
}

pub(crate) struct Receiver {
    status: watch::Sender<ZmodemStatus>,
    cancel: Cancel,
    attempt: Option<Attempt>,
    prefix: Vec<u8>,
    drain: Option<Drain>,
}

struct Drain {
    until: Instant,
    cans: u8,
}

impl Receiver {
    pub(crate) fn new() -> (Self, Handle) {
        let (status, watched) = watch::channel(ZmodemStatus::Idle);
        let cancel = Cancel::default();
        let handle = Handle {
            status: watched,
            cancel: cancel.clone(),
        };
        let receiver = Self {
            status,
            cancel,
            attempt: None,
            prefix: Vec::new(),
            drain: None,
        };
        (receiver, handle)
    }

    pub(crate) fn arm(
        &mut self,
        sink: Box<dyn ZmodemSink>,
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
        *self.cancel.lock().map_err(|_| Error::Internal)? = Some(cancel.clone());
        self.drain = None;
        self.attempt = Some(Attempt {
            sink,
            cancel,
            deadline: now + IDLE_TIMEOUT,
            wire: None,
            phase: Phase::AwaitFile,
        });
        self.status.send_replace(ZmodemStatus::Waiting);
        Ok(self.status.subscribe())
    }

    pub(crate) fn wait(&self) -> impl Future<Output = Error> + use<> {
        let attempt = self
            .attempt
            .as_ref()
            .map(|attempt| (attempt.cancel.clone(), attempt.deadline));
        let discard_until = self.drain.as_ref().map(|drain| drain.until);
        async move {
            if let Some((cancel, deadline)) = attempt {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Error::Cancelled,
                    _ = sleep_until(deadline) => Error::DeadlineExceeded,
                }
            } else if let Some(deadline) = discard_until {
                sleep_until(deadline).await;
                Error::DeadlineExceeded
            } else {
                pending().await
            }
        }
    }

    pub(crate) async fn receive<'a>(&mut self, input: &'a [u8]) -> (Cow<'a, [u8]>, Vec<u8>) {
        let input = self.after_drain(input);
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
                    self.finish(ZmodemStatus::Completed);
                    visible.extend_from_slice(&input[index + 1..]);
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

    pub(crate) fn take_prefix(&mut self) -> Vec<u8> {
        mem::take(&mut self.prefix)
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
    sink: Box<dyn ZmodemSink>,
    cancel: CancellationToken,
    deadline: Instant,
    wire: Option<Wire>,
    phase: Phase,
}

enum Phase {
    AwaitFile,
    Attention,
    Metadata,
    File(File),
    Published(u32),
    Finishing,
}

struct File {
    name: String,
    size: u64,
    bytes: u64,
    target: Box<dyn ZmodemTarget>,
}

impl File {
    fn status(&self) -> ZmodemStatus {
        ZmodemStatus::Receiving {
            name: self.name.clone(),
            size: self.size,
            bytes: self.bytes,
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
        match event {
            Event::Header {
                kind,
                position,
                crc,
            } => self.header(kind, position, crc, replies).await?,
            Event::Packet { bytes, end } => self.packet(&bytes, end, status, replies).await?,
            Event::Finished => return Ok(true),
        }
        Ok(false)
    }

    async fn header(
        &mut self,
        kind: u8,
        position: u32,
        crc: Crc,
        replies: &mut Vec<u8>,
    ) -> Result<(), Error> {
        if matches!(kind, ZABORT | ZFERR) {
            return Err(if kind == ZABORT {
                Error::Cancelled
            } else {
                Error::Unavailable
            });
        }
        let wire = self.wire.as_mut().ok_or(Error::Internal)?;
        let ready = u32::from_le_bytes([0, 0, 0, CANFDX | CANFC32]);
        self.phase = match (mem::replace(&mut self.phase, Phase::AwaitFile), kind) {
            (Phase::AwaitFile, ZRQINIT | ZRINIT) => {
                reply(replies, ZRINIT, ready);
                Phase::AwaitFile
            }
            (Phase::AwaitFile, ZSINIT) => {
                wire.expect_packet(crc);
                Phase::Attention
            }
            (Phase::AwaitFile, ZFILE) => {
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
                bounded(&self.cancel, self.deadline, file.target.commit()).await?;
                reply(replies, ZRINIT, ready);
                Phase::Published(position)
            }
            (Phase::Published(size), ZEOF) if position == size => {
                reply(replies, ZRINIT, ready);
                Phase::Published(size)
            }
            (Phase::Published(_), ZFIN) => {
                reply(replies, ZFIN, 0);
                wire.expect_finish();
                Phase::Finishing
            }
            _ => return Err(Error::InvalidInput),
        };
        Ok(())
    }

    async fn packet(
        &mut self,
        chunk: &[u8],
        end: u8,
        status: &watch::Sender<ZmodemStatus>,
        replies: &mut Vec<u8>,
    ) -> Result<(), Error> {
        match &mut self.phase {
            Phase::Attention if end == ZCRCW => {
                // The sender's attention string has no application-side effects.
                reply(replies, ZACK, 1);
                self.phase = Phase::AwaitFile;
            }
            Phase::Metadata if end == ZCRCW => {
                let (name, size) = metadata(chunk)?;
                let target =
                    bounded(&self.cancel, self.deadline, self.sink.open(name, size)).await?;
                let file = File {
                    name: name.into(),
                    size,
                    bytes: 0,
                    target,
                };
                status.send_replace(file.status());
                self.phase = Phase::File(file);
                reply(replies, ZRPOS, 0);
            }
            Phase::File(file) => {
                let next = file.bytes + chunk.len() as u64;
                if next > file.size {
                    return Err(Error::InvalidInput);
                }
                if !chunk.is_empty() {
                    bounded(&self.cancel, self.deadline, file.target.write(chunk)).await?;
                    file.bytes = next;
                    status.send_replace(file.status());
                }
                if matches!(end, ZCRCQ | ZCRCW) {
                    reply(replies, ZACK, file.bytes as u32);
                }
            }
            _ => return Err(Error::InvalidInput),
        }
        Ok(())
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

fn metadata(chunk: &[u8]) -> Result<(&str, u64), Error> {
    if chunk.len() > MAX_METADATA_BYTES {
        return Err(Error::ResourceExhausted);
    }
    let mut fields = chunk.split(|&byte| byte == 0);
    let (Some(path), Some(attributes), Some(_)) = (fields.next(), fields.next(), fields.next())
    else {
        return Err(Error::InvalidInput);
    };
    let path = std::str::from_utf8(path).map_err(|_| Error::InvalidInput)?;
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
