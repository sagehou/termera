// SPDX-License-Identifier: GPL-3.0-only

mod frame;
mod rfb;

use std::{
    fmt, io,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    time,
};

pub use frame::{Frame, Size};

const INPUT_CAPACITY: usize = 32;
const CLIPBOARD_LIMIT: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Connect,
    Timeout,
    Disconnected,
    Geometry,
    Protocol,
    Resize,
    Clipboard,
    InputQueue,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "VNC connection failed",
            Self::Timeout => "VNC operation timed out",
            Self::Disconnected => "VNC peer disconnected",
            Self::Geometry => "Desktop geometry exceeds the proof bounds",
            Self::Protocol => "Unexpected VNC protocol data",
            Self::Resize => "Remote resize unavailable or rejected",
            Self::Clipboard => "Clipboard accepts up to 4 KiB of ASCII text",
            Self::InputQueue => "Input queue full. Restart the proof.",
        })
    }
}

impl std::error::Error for Failure {}

#[derive(Clone, Copy)]
pub enum Source {
    Synthetic,
    LoopbackVnc(u16),
}

pub enum Input {
    Key { symbol: u32, down: bool },
    Pointer { x: u16, y: u16, buttons: u8 },
    Release,
    Clipboard(String),
    Resize(Size),
    Reconnect,
}

pub enum Update {
    Connecting,
    Connected,
    Frame(Frame),
    Clipboard(String),
    Failure(Failure),
}

#[derive(Clone)]
pub struct Commands {
    queue: mpsc::Sender<Input>,
    cancel: watch::Sender<bool>,
}

impl Commands {
    pub fn send(&self, input: Input) -> Result<(), Failure> {
        if matches!(&input, Input::Clipboard(text) if !valid_clipboard(text)) {
            return Err(Failure::Clipboard);
        }
        match self.queue.try_send(input) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                // Close the session rather than lose a key or button release.
                self.cancel.send_replace(true);
                Err(Failure::InputQueue)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(Failure::Disconnected),
        }
    }
}

pub struct Session {
    commands: Commands,
    worker: Option<JoinHandle<()>>,
}

impl Session {
    pub fn start(source: Source, publish: impl Fn(Update) + Send + 'static) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (queue, mut inputs) = mpsc::channel(INPUT_CAPACITY);
        let (cancel, mut cancelled) = watch::channel(false);
        let worker = thread::Builder::new()
            .name("remote-desktop-proof".into())
            .spawn(move || {
                runtime.block_on(async {
                    tokio::select! {
                        biased;
                        _ = cancelled.changed() => {}
                        _ = run(source, &mut inputs, &publish) => {}
                    }
                });
            })?;
        Ok(Self {
            commands: Commands { queue, cancel },
            worker: Some(worker),
        })
    }

    pub fn commands(&self) -> Commands {
        self.commands.clone()
    }

    pub fn shutdown(&mut self) -> thread::Result<()> {
        self.commands.cancel.send_replace(true);
        self.worker.take().map_or(Ok(()), JoinHandle::join)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

async fn run(source: Source, inputs: &mut mpsc::Receiver<Input>, publish: &impl Fn(Update)) {
    loop {
        publish(Update::Connecting);
        let result = match source {
            Source::Synthetic => synthetic(inputs, publish).await,
            Source::LoopbackVnc(port) => rfb::connect(port, inputs, publish).await,
        };
        if let Err(error) = result {
            publish(Update::Failure(error));
            loop {
                match inputs.recv().await {
                    Some(Input::Reconnect) => break,
                    None => return,
                    _ => {}
                }
            }
        }
        // Input collected for the old desktop must not enter the new session.
        for _ in 0..inputs.len() {
            let _ = inputs.try_recv();
        }
    }
}

fn valid_clipboard(text: &str) -> bool {
    text.is_ascii() && text.len() <= CLIPBOARD_LIMIT
}

async fn synthetic(
    inputs: &mut mpsc::Receiver<Input>,
    publish: &impl Fn(Update),
) -> Result<(), Failure> {
    let mut size = Size::new(640, 480)?;
    let mut tick = time::interval(Duration::from_millis(16));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut phase = 0u8;
    let mut marker = [31, 162, 144];
    publish(Update::Connected);
    loop {
        tokio::select! {
            event = inputs.recv() => match event {
                Some(Input::Reconnect) => return Ok(()),
                Some(Input::Resize(new_size)) => size = new_size,
                Some(Input::Key { down: true, .. }) => marker = [211, 116, 38],
                Some(Input::Pointer { buttons, .. }) if buttons != 0 => marker = [38, 108, 209],
                Some(Input::Release) => marker = [135, 58, 186],
                Some(Input::Clipboard(text)) => publish(Update::Clipboard(text)),
                Some(_) => {}
                None => return Err(Failure::Disconnected),
            },
            _ = tick.tick() => {
                let ready = Instant::now();
                phase = phase.wrapping_add(1);
                let row = usize::from(size.width()) * 3;
                let mut rgb = vec![0; row * usize::from(size.height())];
                let (pixels, _) = rgb.as_chunks_mut::<3>();
                pixels.fill([28, 40, 62]);
                // Independent changing stripes and an input-responsive area.
                for y in 0..usize::from(size.height()) {
                    let stripe = (usize::from(phase) + y / 4) % usize::from(size.width());
                    let at = y * row + stripe * 3;
                    rgb[at..at + 3].copy_from_slice(&[214, 237, 244]);
                }
                let patch = (usize::from(size.width()) / 2) * 3;
                for line in rgb.chunks_exact_mut(row) {
                    let (pixels, _) = line[..patch].as_chunks_mut::<3>();
                    pixels.fill(marker);
                }
                publish(Update::Frame(Frame { size, ready, rgb }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_clipboard_leaves_capacity_for_key_releases() {
        let (queue, mut receiver) = mpsc::channel(1);
        let (cancel, cancelled) = watch::channel(false);
        let commands = Commands { queue, cancel };
        for text in ["測試".to_owned(), "x".repeat(CLIPBOARD_LIMIT + 1)] {
            assert_eq!(
                commands.send(Input::Clipboard(text)),
                Err(Failure::Clipboard)
            );
        }
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(commands.send(Input::Release), Ok(()));
        assert!(!*cancelled.borrow());
    }

    #[test]
    fn a_full_queue_cancels_without_accepting_a_partial_input_sequence() {
        let (queue, mut receiver) = mpsc::channel(1);
        let (cancel, cancelled) = watch::channel(false);
        let commands = Commands { queue, cancel };
        commands
            .send(Input::Key {
                symbol: 0x61,
                down: true,
            })
            .unwrap();
        assert_eq!(commands.send(Input::Release), Err(Failure::InputQueue));
        assert!(*cancelled.borrow());
        assert!(matches!(
            receiver.try_recv(),
            Ok(Input::Key {
                symbol: 0x61,
                down: true
            })
        ));
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
}
