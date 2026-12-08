// SPDX-License-Identifier: GPL-3.0-only

//! UI-independent remote-desktop providers for P19
//! [#12](https://github.com/sagehou/termera/issues/12).
//!
//! The crate owns three boundaries:
//!
//! - a bounded, coalescing [`FrameSink`] that never lets a slow view grow a
//!   frame backlog;
//! - a bounded input queue that closes the session rather than dropping a key
//!   or button release;
//! - protocol adapters ([`vnc`], [`rdp`], [`spice`]) that publish complete
//!   images and expose their own capabilities.
//!
//! X11 forwarding is an SSH transport capability and lives in
//! `termera-protocols::ssh::x11`; [`platform`] records its platform support.
//! The crate does not depend on Slint, Svelte, a terminal engine, or a windowing
//! system.

#![forbid(unsafe_code)]

mod frame;
mod input;
pub mod keymap;
pub mod platform;
pub mod rdp;
pub mod spice;
pub mod vnc;

use std::{
    fmt,
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};

use termera_domain::Error;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

pub use frame::{Frame, FrameSink, MAX_FRAME_PIXELS, Size};
pub use input::{
    Commands, INPUT_CAPACITY, Input, MAX_CLIPBOARD_BYTES, MAX_TEXT_CHARS, buttons, valid_clipboard,
};
pub use platform::{Platform, Protocol, ProtocolCapabilities, Status};
pub use rdp::RdpConfig;
pub use spice::SpiceConfig;
pub use vnc::VncConfig;

const EVENT_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Connect,
    Timeout,
    Authentication,
    Certificate,
    Disconnected,
    Geometry,
    Protocol,
    Clipboard,
    Input,
    InputQueue,
    Resize,
    Reconnect,
    Closed,
    Unsupported,
    Internal,
}

impl Failure {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Connect => "connect_failed",
            Self::Timeout => "deadline_exceeded",
            Self::Authentication => "authentication_failed",
            Self::Certificate => "certificate_rejected",
            Self::Disconnected => "disconnected",
            Self::Geometry => "geometry_rejected",
            Self::Protocol => "protocol_error",
            Self::Clipboard => "clipboard_rejected",
            Self::Input => "input_rejected",
            Self::InputQueue => "input_queue_full",
            Self::Resize => "resize_rejected",
            Self::Reconnect => "reconnect_failed",
            Self::Closed => "closed",
            Self::Unsupported => "unsupported",
            Self::Internal => "internal",
        }
    }

    pub const fn reconnectable(self) -> bool {
        matches!(self, Self::Connect | Self::Timeout | Self::Disconnected)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Connect => "the remote desktop could not be reached",
            Self::Timeout => "the remote desktop operation timed out",
            Self::Authentication => "the remote desktop rejected the credentials",
            Self::Certificate => "the remote desktop certificate was not accepted",
            Self::Disconnected => "the remote desktop disconnected",
            Self::Geometry => "the remote desktop geometry exceeds the supported bounds",
            Self::Protocol => "the remote desktop sent unexpected protocol data",
            Self::Clipboard => "the clipboard text is not supported",
            Self::Input => "the input command is not supported",
            Self::InputQueue => "the input queue is full; the session was stopped",
            Self::Resize => "the remote desktop rejected the requested size",
            Self::Reconnect => "the bounded reconnect attempts were exhausted",
            Self::Closed => "the remote desktop ended the session",
            Self::Unsupported => "this remote-desktop capability is not available",
            Self::Internal => "the remote-desktop worker could not start",
        })
    }
}

impl std::error::Error for Failure {}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Timeout => Self::DeadlineExceeded,
            Failure::Authentication | Failure::Certificate => Self::AuthenticationFailed,
            Failure::Unsupported => Self::Unsupported,
            Failure::Internal => Self::Internal,
            Failure::Closed => Self::Unavailable,
            Failure::Disconnected | Failure::Connect => Self::Unavailable,
            Failure::Geometry
            | Failure::Protocol
            | Failure::Clipboard
            | Failure::Input
            | Failure::InputQueue
            | Failure::Resize
            | Failure::Reconnect => Self::InvalidInput,
        }
    }
}

pub const MAX_MONITORS: usize = 16;

/// One monitor in the remote desktop's virtual layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Monitor {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

#[derive(Clone, Debug)]
pub enum Event {
    Connecting,
    Connected,
    Clipboard(String),
    DesktopSize(Size),
    DesktopLayout(Vec<Monitor>),
    /// The server certificate fingerprint that needs owner approval.
    Certificate(String),
    Reconnecting {
        attempt: u8,
        limit: u8,
    },
    Disconnected {
        reconnectable: bool,
    },
    Failure(Failure),
    Closed,
}

/// How a provider should treat clipboard, reconnect, and frame pacing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionOptions {
    pub clipboard: bool,
    pub auto_reconnect: bool,
    pub max_reconnect_attempts: u8,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            clipboard: true,
            auto_reconnect: true,
            max_reconnect_attempts: 3,
        }
    }
}

impl SessionOptions {
    pub const fn validate(self) -> Result<Self, Failure> {
        if self.max_reconnect_attempts > 10 {
            return Err(Failure::Input);
        }
        Ok(self)
    }
}

/// A provider selected for one session.
pub enum Provider {
    Vnc(VncConfig),
    Rdp(RdpConfig),
    Spice(SpiceConfig),
}

/// A running worker. Dropping the session cancels it and joins the worker.
pub struct Session {
    commands: Commands,
    frames: FrameSink,
    events: broadcast::Sender<Event>,
    stop: CancellationToken,
    worker: Option<JoinHandle<()>>,
}

impl Session {
    pub fn start(
        provider: Provider,
        options: SessionOptions,
        stop: CancellationToken,
    ) -> Result<Self, Failure> {
        let options = options.validate()?;
        if stop.is_cancelled() {
            return Err(Failure::Disconnected);
        }
        if matches!(&provider, Provider::Spice(_)) {
            return Err(Failure::Unsupported);
        }
        let (queue, inputs) = mpsc::channel(INPUT_CAPACITY);
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let frames = FrameSink::new();
        let commands = Commands::new(queue, stop.clone());
        let worker_frames = frames.clone();
        let worker_events = events.clone();
        let worker_stop = stop.clone();
        let worker = thread::Builder::new()
            .name("termera-remote".into())
            .spawn(move || {
                let result = match provider {
                    Provider::Vnc(config) => run_vnc(
                        config,
                        options,
                        inputs,
                        worker_frames.clone(),
                        worker_events.clone(),
                        worker_stop.clone(),
                    ),
                    Provider::Rdp(config) => run_rdp(
                        config,
                        options,
                        inputs,
                        worker_frames.clone(),
                        worker_events.clone(),
                        worker_stop.clone(),
                    ),
                    Provider::Spice(_) => Err(Failure::Unsupported),
                };
                if let Err(failure) = result
                    && !worker_stop.is_cancelled()
                {
                    let _ = worker_events.send(Event::Failure(failure));
                }
                worker_frames.close();
                let _ = worker_events.send(Event::Closed);
            })
            .map_err(|_| Failure::Internal)?;
        Ok(Self {
            commands,
            frames,
            events,
            stop,
            worker: Some(worker),
        })
    }

    pub fn commands(&self) -> Commands {
        self.commands.clone()
    }

    pub fn frames(&self) -> FrameSink {
        self.frames.clone()
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.is_cancelled()
    }

    pub fn shutdown(&mut self) -> thread::Result<()> {
        self.stop.cancel();
        self.frames.close();
        self.worker.take().map_or(Ok(()), JoinHandle::join)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn run_vnc(
    config: VncConfig,
    options: SessionOptions,
    inputs: mpsc::Receiver<Input>,
    frames: FrameSink,
    events: broadcast::Sender<Event>,
    stop: CancellationToken,
) -> Result<(), Failure> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Failure::Internal)?;
    runtime.block_on(vnc::run(config, options, inputs, frames, events, stop))
}

fn run_rdp(
    config: RdpConfig,
    options: SessionOptions,
    inputs: mpsc::Receiver<Input>,
    frames: FrameSink,
    events: broadcast::Sender<Event>,
    stop: CancellationToken,
) -> Result<(), Failure> {
    rdp::run(config, options, inputs, frames, events, stop)
}

/// A synchronous view-side helper: waits for a kept event stream. The native
/// adapter may instead poll `try_recv` from its own event loop.
pub fn drain_events(receiver: &mut broadcast::Receiver<Event>) -> Vec<Event> {
    let mut events = Vec::new();
    loop {
        match receiver.try_recv() {
            Ok(event) => events.push(event),
            Err(broadcast::error::TryRecvError::Empty) => break,
            Err(broadcast::error::TryRecvError::Closed) => break,
            Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
        }
    }
    events
}

/// Frame pacing shared by the providers.
pub(crate) const FRAME_INTERVAL: Duration = Duration::from_millis(16);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spice_is_blocked_before_a_worker_starts() {
        let config = SpiceConfig::new("spice.example", 5930).unwrap();
        let result = Session::start(
            Provider::Spice(config),
            SessionOptions::default(),
            CancellationToken::new(),
        );
        assert!(matches!(result, Err(Failure::Unsupported)));
    }

    #[test]
    fn configuration_debug_output_never_contains_credentials() {
        let vnc = VncConfig::new("vnc.example", 5900)
            .unwrap()
            .with_password("vnc-test-credential");
        assert!(!format!("{vnc:?}").contains("vnc-test-credential"));
        let rdp = RdpConfig::new("rdp.example", 3389, "operator")
            .unwrap()
            .with_password("rdp-test-credential");
        assert!(!format!("{rdp:?}").contains("rdp-test-credential"));
    }

    #[test]
    fn failures_map_to_stable_codes_and_domain_errors() {
        assert_eq!(Failure::Authentication.code(), "authentication_failed");
        assert_eq!(Error::from(Failure::Timeout), Error::DeadlineExceeded);
        assert_eq!(Error::from(Failure::Unsupported), Error::Unsupported);
        assert!(Failure::Disconnected.reconnectable());
        assert!(!Failure::Protocol.reconnectable());
        assert_eq!(
            SessionOptions {
                max_reconnect_attempts: 11,
                ..SessionOptions::default()
            }
            .validate(),
            Err(Failure::Input)
        );
    }
}
