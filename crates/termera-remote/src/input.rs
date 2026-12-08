// SPDX-License-Identifier: GPL-3.0-only

//! Protocol-neutral input commands and the bounded command queue.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{Failure, frame::Size};

/// Input commands are small, but a full queue means the view is no longer
/// keeping up with the remote desktop. The session is closed rather than
/// dropping a key or button release.
pub const INPUT_CAPACITY: usize = 64;
pub const MAX_CLIPBOARD_BYTES: usize = 16 * 1024;
pub const MAX_TEXT_CHARS: usize = 4096;

/// Pointer button bits used by [`Input::Pointer`]. The provider translates
/// them to its protocol flags.
pub mod buttons {
    pub const LEFT: u8 = 1;
    pub const MIDDLE: u8 = 2;
    pub const RIGHT: u8 = 4;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Input {
    /// An X11 keysym. VNC consumes it directly; RDP maps common keys to
    /// PC/AT Set-1 scancodes.
    Key { keysym: u32, down: bool },
    /// Printable text for providers with a Unicode input channel. VNC does
    /// not support it and ignores the command.
    Text { text: String, down: bool },
    /// Pointer position and held button mask in desktop pixels.
    Pointer { x: u16, y: u16, buttons: u8 },
    /// A wheel step: positive scrolls away from the user.
    Wheel {
        x: u16,
        y: u16,
        delta: i16,
        buttons: u8,
    },
    /// Releases every held key and pointer button.
    Release,
    /// Sends text to the remote clipboard.
    Clipboard(String),
    /// Requests a new remote desktop size.
    Resize(Size),
    /// Reconnects after a failure or a deliberate disconnect.
    Reconnect,
}

impl Input {
    fn validate(&self) -> Result<(), Failure> {
        match self {
            Self::Clipboard(text) if !valid_clipboard(text) => Err(Failure::Clipboard),
            Self::Text { text, .. } if text.chars().count() > MAX_TEXT_CHARS => Err(Failure::Input),
            _ => Ok(()),
        }
    }
}

pub fn valid_clipboard(text: &str) -> bool {
    text.len() <= MAX_CLIPBOARD_BYTES && !text.contains('\0')
}

/// The view's handle to a running session. Cloning is cheap and scoped to the
/// same command queue.
#[derive(Clone)]
pub struct Commands {
    queue: mpsc::Sender<Input>,
    stop: CancellationToken,
}

impl Commands {
    pub(crate) fn new(queue: mpsc::Sender<Input>, stop: CancellationToken) -> Self {
        Self { queue, stop }
    }

    pub fn send(&self, input: Input) -> Result<(), Failure> {
        input.validate()?;
        match self.queue.try_send(input) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.stop.cancel();
                Err(Failure::InputQueue)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(Failure::Disconnected),
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.is_cancelled()
    }
}

/// The clipboard exchanged with the remote desktop. Local edits increment the
/// sequence so an RDP clipboard channel can publish them on its next tick;
/// remote text is queued once for the view.
pub(crate) struct ClipboardState {
    text: Mutex<String>,
    sequence: AtomicU32,
    remote: Mutex<Option<String>>,
}

impl ClipboardState {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            text: Mutex::new(String::new()),
            sequence: AtomicU32::new(0),
            remote: Mutex::new(None),
        })
    }

    pub(crate) fn set_local(&self, text: &str) {
        let mut current = self.text.lock().unwrap_or_else(|error| error.into_inner());
        if current.as_str() == text {
            return;
        }
        current.clear();
        current.push_str(text);
        drop(current);
        self.sequence.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn read(&self) -> Option<String> {
        let text = self.text.lock().unwrap_or_else(|error| error.into_inner());
        (!text.is_empty()).then(|| text.clone())
    }

    pub(crate) fn sequence(&self) -> u32 {
        self.sequence.load(Ordering::Acquire)
    }

    pub(crate) fn write_remote(&self, text: &str) {
        let text = text.to_owned();
        *self.text.lock().unwrap_or_else(|error| error.into_inner()) = text.clone();
        *self
            .remote
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(text);
    }

    pub(crate) fn take_remote(&self) -> Option<String> {
        self.remote
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(capacity: usize) -> (Commands, mpsc::Receiver<Input>, CancellationToken) {
        let (queue, receiver) = mpsc::channel(capacity);
        let stop = CancellationToken::new();
        (Commands::new(queue, stop.clone()), receiver, stop)
    }

    #[test]
    fn invalid_clipboard_never_consumes_capacity() {
        let (commands, mut receiver, stop) = commands(1);
        for text in ["a\0b".to_owned(), "x".repeat(MAX_CLIPBOARD_BYTES + 1)] {
            assert_eq!(
                commands.send(Input::Clipboard(text)),
                Err(Failure::Clipboard)
            );
        }
        assert!(receiver.try_recv().is_err());
        assert!(!stop.is_cancelled());
        assert_eq!(commands.send(Input::Release), Ok(()));
    }

    #[test]
    fn a_full_queue_cancels_instead_of_dropping_a_release() {
        let (commands, _receiver, stop) = commands(1);
        assert_eq!(
            commands.send(Input::Key {
                keysym: 0x61,
                down: true
            }),
            Ok(())
        );
        assert_eq!(commands.send(Input::Release), Err(Failure::InputQueue));
        assert!(stop.is_cancelled());
    }

    #[test]
    fn clipboard_sequences_only_change_for_new_local_text() {
        let clipboard = ClipboardState::new();
        assert_eq!(clipboard.read(), None);
        clipboard.set_local("first");
        assert_eq!(clipboard.sequence(), 1);
        clipboard.set_local("first");
        assert_eq!(clipboard.sequence(), 1);
        clipboard.set_local("second");
        assert_eq!(clipboard.sequence(), 2);
        assert_eq!(clipboard.read().as_deref(), Some("second"));
        clipboard.write_remote("remote");
        assert_eq!(clipboard.take_remote().as_deref(), Some("remote"));
        assert_eq!(clipboard.take_remote(), None);
        assert_eq!(clipboard.read().as_deref(), Some("remote"));
    }
}
