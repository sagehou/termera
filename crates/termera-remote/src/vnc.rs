// SPDX-License-Identifier: GPL-3.0-only

//! VNC/RFB provider built on the proven `vnc-rs` transport and decoder.
//!
//! Supported: RFB 3.3/3.7/3.8, `None` and `VncAuth` security, Raw, CopyRect,
//! ZRLE and TRLE encodings, DesktopSize/ExtendedDesktopSize, Latin-1
//! clipboard, pointer/keyboard input, negotiated resize, and bounded
//! reconnect. VeNCrypt/TLS, Apple ARD and JPEG Tight tiles are not offered.

use std::{
    fmt,
    future::pending,
    time::{Duration, Instant},
};

use tokio::{
    net::TcpStream,
    sync::{broadcast, mpsc},
    time,
};
use tokio_util::sync::CancellationToken;
use vnc::{
    PixelFormat, VncClient, VncConnector, VncEncoding, VncError, VncEvent, X11Event,
};
use zeroize::Zeroizing;

use crate::{
    Event, Failure, FRAME_INTERVAL, Input, MAX_MONITORS, Monitor, SessionOptions, frame::FrameSink,
    frame::Surface, frame::Size, valid_clipboard,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
const REFRESH_INTERVAL: Duration = Duration::from_millis(50);

/// A VNC endpoint. The `password` is only kept for the connection
/// attempt and is redacted from `Debug`.
pub struct VncConfig {
    pub host: String,
    pub port: u16,
    pub password: Option<Zeroizing<String>>,
    pub shared: bool,
    pub connect_timeout: Duration,
}

impl VncConfig {
    pub fn new(host: impl Into<String>, port: u16) -> Result<Self, Failure> {
        let config = Self {
            host: host.into(),
            port,
            password: None,
            shared: true,
            connect_timeout: CONNECT_TIMEOUT,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn with_password(mut self, password: impl Into<String>) -> Self {
        self.password = Some(Zeroizing::new(password.into()));
        self
    }

    pub fn validate(&self) -> Result<(), Failure> {
        if self.host.trim().is_empty()
            || self.host.chars().any(char::is_control)
            || self.port == 0
            || self.connect_timeout.is_zero()
            || self.connect_timeout > Duration::from_secs(60)
        {
            return Err(Failure::Input);
        }
        Ok(())
    }
}

impl fmt::Debug for VncConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VncConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("password", &self.password.as_ref().map(|_| ".."))
            .field("shared", &self.shared)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

enum End {
    Stop,
    Reconnect,
}

pub(crate) async fn run(
    config: VncConfig,
    options: SessionOptions,
    mut inputs: mpsc::Receiver<Input>,
    frames: FrameSink,
    events: broadcast::Sender<Event>,
    stop: CancellationToken,
) -> Result<(), Failure> {
    config.validate()?;
    let mut attempts = 0u8;
    loop {
        let end = connect_once(
            &config,
            options,
            &mut inputs,
            &frames,
            &events,
            &stop,
        )
        .await;
        if stop.is_cancelled() {
            return Ok(());
        }
        let failure = match end {
            Ok(End::Stop) => return Ok(()),
            Ok(End::Reconnect) => {
                attempts = 0;
                discard_pending(&mut inputs);
                continue;
            }
            Err(failure) => failure,
        };
        let reconnectable = failure.reconnectable() && options.auto_reconnect;
        let _ = events.send(Event::Disconnected { reconnectable });
        if reconnectable && attempts < options.max_reconnect_attempts {
            attempts += 1;
            let _ = events.send(Event::Reconnecting {
                attempt: attempts,
                limit: options.max_reconnect_attempts,
            });
            let delay = Duration::from_millis(250 * u64::from(attempts));
            tokio::select! {
                _ = stop.cancelled() => return Ok(()),
                _ = time::sleep(delay) => {}
            }
            discard_pending(&mut inputs);
            continue;
        }
        if failure == Failure::Disconnected || failure.reconnectable() {
            let _ = events.send(Event::Failure(failure));
            wait_for_reconnect(&mut inputs, &stop)?;
            attempts = 0;
            continue;
        }
        return Err(failure);
    }
}

async fn wait_for_reconnect(
    inputs: &mut mpsc::Receiver<Input>,
    stop: &CancellationToken,
) -> Result<(), Failure> {
    loop {
        tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            input = inputs.recv() => match input {
                Some(Input::Reconnect) => return Ok(()),
                Some(_) => {}
                None => return Err(Failure::Disconnected),
            }
        }
    }
}

fn discard_pending(inputs: &mut mpsc::Receiver<Input>) {
    while inputs.try_recv().is_ok() {}
}

async fn connect_once(
    config: &VncConfig,
    options: SessionOptions,
    inputs: &mut mpsc::Receiver<Input>,
    frames: &FrameSink,
    events: &broadcast::Sender<Event>,
    stop: &CancellationToken,
) -> Result<End, Failure> {
    let _ = events.send(Event::Connecting);
    let stream = tokio::select! {
        _ = stop.cancelled() => return Ok(End::Stop),
        result = time::timeout(config.connect_timeout, TcpStream::connect((config.host.as_str(), config.port))) => {
            match result {
                Err(_) => return Err(Failure::Timeout),
                Ok(Err(_)) => return Err(Failure::Connect),
                Ok(Ok(stream)) => stream,
            }
        }
    };
    let _ = stream.set_nodelay(true);
    let password = config
        .password
        .as_ref()
        .map(|value| value.to_string());
    let connector = VncConnector::new(stream)
        .set_auth_method(std::future::ready(password.ok_or(VncError::NoPassword)))
        .set_pixel_format(PixelFormat::rgba())
        .allow_shared(config.shared)
        .add_encoding(VncEncoding::CopyRect)
        .add_encoding(VncEncoding::Zrle)
        .add_encoding(VncEncoding::Trle)
        .add_encoding(VncEncoding::Raw)
        .add_encoding(VncEncoding::DesktopSizePseudo)
        .add_encoding(VncEncoding::ExtendedDesktopSizePseudo)
        .build()
        .map_err(|_| Failure::Protocol)?;
    let handshake = tokio::select! {
        _ = stop.cancelled() => return Ok(End::Stop),
        result = time::timeout(config.connect_timeout, async {
            connector.try_start().await.map_err(classify_handshake)?.finish().map_err(classify_handshake)
        }) => {
            match result {
                Err(_) => return Err(Failure::Timeout),
                Ok(Err(failure)) => return Err(failure),
                Ok(Ok(client)) => client,
            }
        }
    };
    let _ = events.send(Event::Connected);
    drive(&handshake, options, inputs, frames, events, stop).await
}

fn classify_handshake(error: VncError) -> Failure {
    match error {
        VncError::NoPassword | VncError::WrongPassword | VncError::ArdAuthFailed(_) => {
            Failure::Authentication
        }
        VncError::IoError(_) | VncError::ConnectError => Failure::Connect,
        _ => Failure::Protocol,
    }
}

async fn send(client: &VncClient, event: X11Event) -> Result<(), Failure> {
    time::timeout(WRITE_TIMEOUT, client.input(event))
        .await
        .map_err(|_| Failure::Timeout)?
        .map_err(|error| match error {
            VncError::ClientNotRunning | VncError::IoError(_) => Failure::Disconnected,
            _ => Failure::Protocol,
        })
}

async fn drive(
    client: &VncClient,
    options: SessionOptions,
    inputs: &mut mpsc::Receiver<Input>,
    frames: &FrameSink,
    events: &broadcast::Sender<Event>,
    stop: &CancellationToken,
) -> Result<End, Failure> {
    let mut surface = None::<Surface>;
    let mut dirty = false;
    let mut refresh = true;
    let mut last_refresh = Instant::now() - REFRESH_INTERVAL;
    let mut keys = std::collections::BTreeSet::new();
    let mut pointer = (0u16, 0u16, 0u8);
    let mut resize_request: Option<tokio::task::JoinHandle<Result<(), Failure>>> = None;
    let mut tick = time::interval(FRAME_INTERVAL);
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => {
                if let Some(task) = resize_request.take() {
                    task.abort();
                }
                let _ = time::timeout(WRITE_TIMEOUT, client.close()).await;
                return Ok(End::Stop);
            }
            message = client.recv_event() => {
                let event = message.map_err(|error| match error {
                    VncError::ClientNotRunning | VncError::IoError(_) => Failure::Disconnected,
                    _ => Failure::Protocol,
                })?;
                let mut geometry = None;
                match event {
                    VncEvent::SetResolution(screen) => {
                        geometry = Some(Size::new(screen.width, screen.height)?);
                    }
                    VncEvent::DesktopUpdate(update) => {
                        if let Some(layout) = update.layout {
                            geometry = Some(Size::new(layout.width, layout.height)?);
                            let monitors: Vec<Monitor> = layout
                                .screens
                                .iter()
                                .take(MAX_MONITORS)
                                .map(|screen| Monitor {
                                    x: i32::from(screen.x),
                                    y: i32::from(screen.y),
                                    width: u32::from(screen.width),
                                    height: u32::from(screen.height),
                                    primary: screen.flags & 1 != 0,
                                })
                                .collect();
                            if !monitors.is_empty() {
                                let _ = events.send(Event::DesktopLayout(monitors));
                            }
                        }
                    }
                    VncEvent::RawImage(rect, pixels) => {
                        let surface = surface.as_mut().ok_or(Failure::Protocol)?;
                        surface.apply_rgbx(rect.x, rect.y, rect.width, rect.height, &pixels)?;
                        dirty = true;
                        refresh = true;
                    }
                    VncEvent::Copy(target, source) => {
                        let surface = surface.as_mut().ok_or(Failure::Protocol)?;
                        surface.copy(
                            target.x,
                            target.y,
                            source.x,
                            source.y,
                            target.width,
                            target.height,
                        )?;
                        dirty = true;
                        refresh = true;
                    }
                    VncEvent::Text(text) if options.clipboard && valid_clipboard(&text) => {
                        let _ = events.send(Event::Clipboard(text));
                        refresh = true;
                    }
                    VncEvent::Text(_) => refresh = true,
                    VncEvent::JpegImage(_, _) => return Err(Failure::Protocol),
                    VncEvent::Error(_) => return Err(Failure::Protocol),
                    VncEvent::SetPixelFormat(_)
                    | VncEvent::SetCursor(_, _)
                    | VncEvent::Bell => refresh = true,
                }
                if let Some(size) = geometry {
                    if let Some(surface) = surface.as_mut() {
                        if surface.resize(size) {
                            dirty = false;
                        }
                    } else {
                        surface = Some(Surface::new(size));
                    }
                    let _ = events.send(Event::DesktopSize(size));
                    refresh = true;
                }
            }
            input = inputs.recv() => match input {
                Some(Input::Reconnect) => {
                    let _ = time::timeout(WRITE_TIMEOUT, client.close()).await;
                    return Ok(End::Reconnect);
                }
                Some(Input::Key { keysym, down }) => {
                    if down || keys.contains(&keysym) {
                        send(client, X11Event::KeyEvent((keysym, down).into())).await?;
                        if down { keys.insert(keysym); } else { keys.remove(&keysym); }
                    }
                }
                Some(Input::Text { .. }) => {}
                Some(Input::Pointer { x, y, buttons }) => {
                    pointer = (x, y, buttons);
                    send(client, X11Event::PointerEvent((x, y, buttons).into())).await?;
                }
                Some(Input::Wheel { x, y, delta, buttons }) => {
                    let (button, steps) = if delta < 0 { (5u8, delta.unsigned_abs()) } else { (4u8, delta as u16) };
                    for _ in 0..u16::min(steps / 120 + u16::from(steps % 120 != 0), 20) {
                        send(client, X11Event::PointerEvent((x, y, buttons | button).into())).await?;
                        send(client, X11Event::PointerEvent((x, y, buttons).into())).await?;
                    }
                    pointer = (x, y, buttons);
                }
                Some(Input::Release) => {
                    for keysym in std::mem::take(&mut keys) {
                        send(client, X11Event::KeyEvent((keysym, false).into())).await?;
                    }
                    if pointer.2 != 0 {
                        pointer.2 = 0;
                        send(client, X11Event::PointerEvent(pointer.into())).await?;
                    }
                }
                Some(Input::Clipboard(text)) => {
                    if options.clipboard {
                        if !text.chars().all(|character| u32::from(character) <= 0xff) {
                            let _ = events.send(Event::Failure(Failure::Clipboard));
                        } else if let Err(failure) = send(client, X11Event::CopyText(text)).await {
                            let _ = events.send(Event::Failure(failure));
                        }
                    }
                }
                Some(Input::Resize(size)) if resize_request.is_none() => {
                    let client = client.clone();
                    resize_request = Some(tokio::spawn(async move {
                        time::timeout(WRITE_TIMEOUT, client.resize_desktop(size.width(), size.height()))
                            .await
                            .map_err(|_| Failure::Timeout)?
                            .map(|_| ())
                            .map_err(|_| Failure::Resize)
                    }));
                }
                Some(Input::Resize(_)) => {}
                None => return Err(Failure::Disconnected),
            },
            result = async {
                match resize_request.as_mut() {
                    Some(task) => task.await.map_err(|_| Failure::Resize).and_then(|result| result),
                    None => pending().await,
                }
            } => {
                resize_request = None;
                if let Err(failure) = result {
                    let _ = events.send(Event::Failure(failure));
                }
                refresh = true;
            }
            _ = tick.tick(), if dirty || (refresh && last_refresh.elapsed() >= REFRESH_INTERVAL) => {
                if dirty {
                    if let Some(surface) = &surface {
                        if !frames.offer(surface.frame(Instant::now())) {
                            let _ = time::timeout(WRITE_TIMEOUT, client.close()).await;
                            return Ok(End::Stop);
                        }
                    }
                    dirty = false;
                }
                if refresh && last_refresh.elapsed() >= REFRESH_INTERVAL {
                    send(client, X11Event::Refresh).await?;
                    refresh = false;
                    last_refresh = Instant::now();
                }
            }
        }
    }
}
