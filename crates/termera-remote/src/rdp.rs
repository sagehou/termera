// SPDX-License-Identifier: GPL-3.0-only

//! RDP provider built on the pure-Rust `rdp-proto` stack.
//!
//! Supported: TLS with CredSSP/NTLMv2, bitmap updates, fast-path input,
//! clipboard redirection, Display Control resize, monitor layout, and the
//! server's auto-reconnect cookie. Legacy RDP security, GFX/H.264, UDP
//! multitransport and RD Gateway are deliberately not offered.

use std::{
    collections::BTreeSet,
    fmt,
    net::{Shutdown, TcpStream, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use rdp::{
    AutoReconnectCookie, CertificateCheck, Client, ClipboardBackend, Config, InputEvent,
    ServerCertificate,
};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::{
    Event, FRAME_INTERVAL, Failure, Input, MAX_MONITORS, Monitor, SessionOptions, buttons,
    frame::FrameSink, frame::Size, frame::Surface, input::ClipboardState, keymap,
};

pub use rdp::input::{PTRFLAGS_BUTTON1, PTRFLAGS_BUTTON2, PTRFLAGS_BUTTON3};

type ResumeToken = AutoReconnectCookie;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CertificatePolicy {
    /// Require the SHA-256 fingerprint recorded by the owner.
    Pinned([u8; 32]),
    /// Accept any certificate. This is for disposable fixtures and explicitly
    /// trusted networks only; CredSSP still binds NLA to the certificate key.
    AcceptAny,
}

/// An RDP endpoint. The `password` is redacted from `Debug`.
pub struct RdpConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub domain: String,
    pub password: Option<Zeroizing<String>>,
    pub size: Size,
    pub connect_timeout: Duration,
    pub certificate: Option<CertificatePolicy>,
}

impl RdpConfig {
    pub fn new(
        host: impl Into<String>,
        port: u16,
        username: impl Into<String>,
    ) -> Result<Self, Failure> {
        let config = Self {
            host: host.into(),
            port,
            username: username.into(),
            domain: String::new(),
            password: None,
            size: Size::new(1280, 800)?,
            connect_timeout: CONNECT_TIMEOUT,
            certificate: None,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn with_password(mut self, password: impl Into<String>) -> Self {
        self.password = Some(Zeroizing::new(password.into()));
        self
    }

    pub fn with_domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = domain.into();
        self
    }

    pub fn with_size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    pub fn with_certificate(mut self, policy: CertificatePolicy) -> Self {
        self.certificate = Some(policy);
        self
    }

    pub fn validate(&self) -> Result<(), Failure> {
        let username = self.username.trim();
        if self.host.trim().is_empty()
            || self.host.chars().any(char::is_control)
            || self.port == 0
            || username.is_empty()
            || username.chars().any(char::is_control)
            || self.domain.len() > 255
            || self.domain.chars().any(char::is_control)
            || self.connect_timeout.is_zero()
            || self.connect_timeout > Duration::from_secs(120)
        {
            return Err(Failure::Input);
        }
        Ok(())
    }
}

impl fmt::Debug for RdpConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RdpConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("domain", &self.domain)
            .field("password", &self.password.as_ref().map(|_| ".."))
            .field("size", &self.size)
            .field("connect_timeout", &self.connect_timeout)
            .field("certificate", &self.certificate)
            .finish()
    }
}

struct Clipboard {
    state: Arc<ClipboardState>,
}

impl ClipboardBackend for Clipboard {
    fn sequence(&mut self) -> u32 {
        self.state.sequence()
    }

    fn read_text(&mut self) -> Option<String> {
        self.state.read()
    }

    fn write_text(&mut self, text: &str) -> bool {
        self.state.write_remote(text);
        true
    }
}

enum End {
    Stop,
    Reconnect,
}

pub(crate) fn run(
    config: RdpConfig,
    options: SessionOptions,
    mut inputs: mpsc::Receiver<Input>,
    frames: FrameSink,
    events: broadcast::Sender<Event>,
    stop: CancellationToken,
) -> Result<(), Failure> {
    config.validate()?;
    let mut attempts = 0u8;
    let mut resume = None;
    loop {
        let result = connect_and_drive(
            &config,
            options,
            &mut inputs,
            &frames,
            &events,
            &stop,
            resume.clone(),
        );
        if stop.is_cancelled() {
            return Ok(());
        }
        let (end, next_cookie) = match result {
            Ok(value) => value,
            Err(failure) => {
                let reconnectable = failure.reconnectable() && options.auto_reconnect;
                let _ = events.send(Event::Disconnected { reconnectable });
                if reconnectable && attempts < options.max_reconnect_attempts {
                    attempts += 1;
                    let _ = events.send(Event::Reconnecting {
                        attempt: attempts,
                        limit: options.max_reconnect_attempts,
                    });
                    if sleep_cancellable(Duration::from_millis(250 * u64::from(attempts)), &stop) {
                        return Ok(());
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
        };
        resume = next_cookie;
        match end {
            End::Stop => return Ok(()),
            End::Reconnect => {
                attempts = 0;
                discard_pending(&mut inputs);
            }
        }
    }
}

fn sleep_cancellable(duration: Duration, stop: &CancellationToken) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if stop.is_cancelled() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    stop.is_cancelled()
}

fn wait_for_reconnect(
    inputs: &mut mpsc::Receiver<Input>,
    stop: &CancellationToken,
) -> Result<(), Failure> {
    loop {
        if stop.is_cancelled() {
            return Ok(());
        }
        match inputs.try_recv() {
            Ok(Input::Reconnect) => return Ok(()),
            Ok(_) => {}
            Err(mpsc::error::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(mpsc::error::TryRecvError::Disconnected) => return Err(Failure::Disconnected),
        }
    }
}

fn discard_pending(inputs: &mut mpsc::Receiver<Input>) {
    while inputs.try_recv().is_ok() {}
}

fn connect_and_drive(
    config: &RdpConfig,
    options: SessionOptions,
    inputs: &mut mpsc::Receiver<Input>,
    frames: &FrameSink,
    events: &broadcast::Sender<Event>,
    stop: &CancellationToken,
    resume: Option<ResumeToken>,
) -> Result<(End, Option<ResumeToken>), Failure> {
    let _ = events.send(Event::Connecting);
    let mut rdp_config = Config::new(
        &config.host,
        &config.username,
        config
            .password
            .as_deref()
            .map(String::as_str)
            .unwrap_or_default(),
    );
    rdp_config.port = config.port;
    rdp_config.domain = config.domain.clone();
    rdp_config.width = config.size.width();
    rdp_config.height = config.size.height();
    rdp_config.client_name = "Termera".into();
    rdp_config.color_depth = 32;
    rdp_config.timeout = config.connect_timeout;
    rdp_config.compression = rdp::Compression::Rdp5;
    rdp_config.graphics = rdp::Graphics::Bitmap;
    rdp_config.legacy_security = false;
    rdp_config.auto_reconnect = resume;
    rdp_config.connector = Some(rdp::Connector::new(
        "direct",
        direct_connector(stop.clone()),
    ));
    let rejected = Arc::new(AtomicBool::new(false));
    let policy = config.certificate;
    let certificate_events = events.clone();
    let certificate_rejected = rejected.clone();
    rdp_config.verify_certificate = Some(CertificateCheck(Arc::new(
        move |server: &ServerCertificate| {
            let accepted = match policy {
                Some(CertificatePolicy::Pinned(expected)) => server.sha256 == expected,
                Some(CertificatePolicy::AcceptAny) => true,
                None => false,
            };
            if !accepted {
                certificate_rejected.store(true, Ordering::Release);
                let _ = certificate_events.send(Event::Certificate(server.fingerprint()));
            }
            accepted
        },
    )));

    let clipboard = ClipboardState::new();
    let (clipboard_channel, clipboard_handle) = rdp::cliprdr(Box::new(Clipboard {
        state: clipboard.clone(),
    }));
    clipboard_handle.set_enabled(options.clipboard);
    let (display_channel, display_handle) = rdp::display_control();
    let handlers: Vec<Box<dyn rdp::StaticChannel>> = vec![
        Box::new(clipboard_channel),
        Box::new(rdp::Drdynvc::new(vec![Box::new(display_channel)])),
    ];
    if stop.is_cancelled() {
        return Ok((End::Stop, None));
    }
    let client = match Client::connect_with(&rdp_config, handlers) {
        Ok(client) => client,
        Err(error) => {
            return Err(if rejected.load(Ordering::Acquire) {
                Failure::Certificate
            } else {
                classify_connect(error)
            });
        }
    };
    let _ = events.send(Event::Connected);
    let (end, resume) = drive(
        client,
        options,
        inputs,
        frames,
        events,
        stop,
        clipboard,
        display_handle,
    )?;
    Ok((end, resume))
}

fn direct_connector(
    stop: CancellationToken,
) -> impl Fn(&str, u16, Instant) -> Result<rdp::ConnectorStream, rdp::Error> + Send + Sync + 'static
{
    move |host, port, deadline| {
        if stop.is_cancelled() {
            return Err(rdp::Error::Timeout);
        }
        let addresses: Vec<_> = (host, port)
            .to_socket_addrs()
            .map_err(rdp::Error::Io)?
            .collect();
        if addresses.is_empty() {
            return Err(rdp::Error::Protocol("the RDP host did not resolve".into()));
        }
        let mut last = None;
        let mut socket = None;
        for address in &addresses {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(rdp::Error::Timeout);
            }
            match TcpStream::connect_timeout(address, remaining) {
                Ok(stream) => {
                    socket = Some(stream);
                    break;
                }
                Err(error) => last = Some(error),
            }
        }
        let Some(stream) = socket else {
            return Err(rdp::Error::Io(last.unwrap_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotConnected, "no RDP address")
            })));
        };
        let _ = stream.set_nodelay(true);
        let read = stream.try_clone().map_err(rdp::Error::Io)?;
        let write = stream.try_clone().map_err(rdp::Error::Io)?;
        let shutdown = stream.try_clone().map_err(rdp::Error::Io)?;
        let watch = stop.clone();
        std::thread::Builder::new()
            .name("rdp-cancel".into())
            .spawn(move || {
                while !watch.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(50));
                }
                let _ = shutdown.shutdown(Shutdown::Both);
            })
            .map_err(rdp::Error::Io)?;
        Ok(rdp::ConnectorStream {
            write: Box::new(write),
            read: Box::new(read),
        })
    }
}

fn classify_connect(error: rdp::Error) -> Failure {
    match error {
        rdp::Error::Timeout => Failure::Timeout,
        rdp::Error::Auth(_) => Failure::Authentication,
        rdp::Error::Tls(_) => Failure::Certificate,
        rdp::Error::Unsupported(_) => Failure::Unsupported,
        rdp::Error::Io(_) | rdp::Error::ConnectionLost(_) => Failure::Connect,
        rdp::Error::Disconnected(_) | rdp::Error::Protocol(_) => Failure::Protocol,
    }
}

fn classify_poll(error: rdp::Error) -> Failure {
    if error.is_network_drop() {
        Failure::Disconnected
    } else {
        match error {
            rdp::Error::Disconnected(_) => Failure::Closed,
            rdp::Error::Auth(_) => Failure::Authentication,
            rdp::Error::Unsupported(_) => Failure::Unsupported,
            _ => Failure::Protocol,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn drive(
    mut client: Client,
    options: SessionOptions,
    inputs: &mut mpsc::Receiver<Input>,
    frames: &FrameSink,
    events: &broadcast::Sender<Event>,
    stop: &CancellationToken,
    clipboard: Arc<ClipboardState>,
    display: rdp::DisplayHandle,
) -> Result<(End, Option<ResumeToken>), Failure> {
    let size = Size::from_u32(
        client.framebuffer().width as u32,
        client.framebuffer().height as u32,
    )?;
    let mut surface = Surface::new(size);
    let mut dirty = false;
    let mut keys = BTreeSet::new();
    let mut pointer = (0u16, 0u16, 0u8);
    let mut held_buttons = 0u8;
    let mut tick = Instant::now();
    loop {
        if stop.is_cancelled() {
            let resume = client.auto_reconnect_cookie();
            client.disconnect();
            return Ok((End::Stop, resume));
        }
        loop {
            match inputs.try_recv() {
                Ok(Input::Reconnect) => {
                    let resume = client.auto_reconnect_cookie();
                    client.disconnect();
                    return Ok((End::Reconnect, resume));
                }
                Ok(input) => apply_input(
                    &mut client,
                    input,
                    options,
                    &clipboard,
                    &display,
                    &mut keys,
                    &mut pointer,
                    &mut held_buttons,
                    events,
                )?,
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => return Err(Failure::Disconnected),
            }
        }
        let outcome = client.poll(FRAME_INTERVAL).map_err(classify_poll)?;
        if outcome.resized {
            let size = Size::from_u32(
                client.framebuffer().width as u32,
                client.framebuffer().height as u32,
            )?;
            surface.resize(size);
            let _ = events.send(Event::DesktopSize(size));
            dirty = true;
        }
        if let Some(monitors) = outcome.monitors.as_ref()
            && !monitors.is_empty()
        {
            let layout: Vec<Monitor> = monitors
                .iter()
                .take(MAX_MONITORS)
                .map(|monitor| Monitor {
                    x: monitor.left,
                    y: monitor.top,
                    width: monitor.width(),
                    height: monitor.height(),
                    primary: monitor.primary,
                })
                .collect();
            let _ = events.send(Event::DesktopLayout(layout));
        }
        for damage in &outcome.damage {
            let x = u16::try_from(damage.x).map_err(|_| Failure::Geometry)?;
            let y = u16::try_from(damage.y).map_err(|_| Failure::Geometry)?;
            let width = u16::try_from(damage.w).map_err(|_| Failure::Geometry)?;
            let height = u16::try_from(damage.h).map_err(|_| Failure::Geometry)?;
            let framebuffer = client.framebuffer();
            let first = damage.y * framebuffer.width + damage.x;
            surface.apply_rrggbb(
                x,
                y,
                width,
                height,
                &framebuffer.pixels[first..],
                framebuffer.width,
            )?;
            dirty = true;
        }
        if outcome.updated {
            dirty = true;
        }
        if let Some(text) = clipboard.take_remote() {
            if options.clipboard {
                let _ = events.send(Event::Clipboard(text));
            }
        }
        if dirty && tick.elapsed() >= FRAME_INTERVAL {
            if !frames.offer(surface.frame(Instant::now())) {
                let resume = client.auto_reconnect_cookie();
                client.disconnect();
                return Ok((End::Stop, resume));
            }
            dirty = false;
            tick = Instant::now();
        }
        if let Some(closed) = outcome.closed {
            return if closed.reconnectable {
                Err(Failure::Disconnected)
            } else {
                Err(Failure::Closed)
            };
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_input(
    client: &mut Client,
    input: Input,
    options: SessionOptions,
    clipboard: &ClipboardState,
    display: &rdp::DisplayHandle,
    keys: &mut BTreeSet<u32>,
    pointer: &mut (u16, u16, u8),
    held_buttons: &mut u8,
    events: &broadcast::Sender<Event>,
) -> Result<(), Failure> {
    match input {
        Input::Key { keysym, down } => {
            if let Some(code) = keymap::scancode(keysym) {
                client
                    .send_input(&[InputEvent::Key {
                        scancode: code.code,
                        extended: code.extended,
                        down,
                    }])
                    .map_err(classify_poll)?;
                if down {
                    keys.insert(keysym);
                } else {
                    keys.remove(&keysym);
                }
            }
        }
        Input::Text { text, down } if down => {
            if client.info().unicode_input() {
                let events: Vec<InputEvent> = text
                    .encode_utf16()
                    .flat_map(|code| {
                        [
                            InputEvent::Unicode { code, down: true },
                            InputEvent::Unicode { code, down: false },
                        ]
                    })
                    .collect();
                if !events.is_empty() {
                    client.send_input(&events).map_err(classify_poll)?;
                }
            } else {
                for character in text.chars() {
                    let Some(keysym) = keymap::keysym_from_char(character) else {
                        continue;
                    };
                    let Some(code) = keymap::scancode(keysym) else {
                        continue;
                    };
                    client
                        .send_input(&[
                            InputEvent::Key {
                                scancode: code.code,
                                extended: code.extended,
                                down: true,
                            },
                            InputEvent::Key {
                                scancode: code.code,
                                extended: code.extended,
                                down: false,
                            },
                        ])
                        .map_err(classify_poll)?;
                }
            }
        }
        Input::Text { .. } => {}
        Input::Pointer {
            x,
            y,
            buttons: next,
        } => {
            send_pointer_buttons(client, *held_buttons, next, x, y)?;
            *held_buttons = next;
            client
                .send_input(&[InputEvent::mouse_move(x, y)])
                .map_err(classify_poll)?;
            *pointer = (x, y, next);
        }
        Input::Wheel {
            x,
            y,
            delta,
            buttons: next,
        } => {
            send_pointer_buttons(client, *held_buttons, next, x, y)?;
            *held_buttons = next;
            client
                .send_input(&[InputEvent::wheel(delta, x, y)])
                .map_err(classify_poll)?;
            *pointer = (x, y, next);
        }
        Input::Release => {
            for keysym in std::mem::take(keys) {
                if let Some(code) = keymap::scancode(keysym) {
                    client
                        .send_input(&[InputEvent::Key {
                            scancode: code.code,
                            extended: code.extended,
                            down: false,
                        }])
                        .map_err(classify_poll)?;
                }
            }
            send_pointer_buttons(client, *held_buttons, 0, pointer.0, pointer.1)?;
            *held_buttons = 0;
            pointer.2 = 0;
        }
        Input::Clipboard(text) => {
            if options.clipboard {
                clipboard.set_local(&text);
            }
        }
        Input::Resize(size) => {
            if !display.ready() {
                let _ = events.send(Event::Failure(Failure::Resize));
            }
            display.request_resize(u32::from(size.width()), u32::from(size.height()));
        }
        Input::Reconnect => {}
    }
    Ok(())
}

fn send_pointer_buttons(
    client: &mut Client,
    previous: u8,
    next: u8,
    x: u16,
    y: u16,
) -> Result<(), Failure> {
    let changed = previous ^ next;
    for (mask, flag) in [
        (buttons::LEFT, PTRFLAGS_BUTTON1),
        (buttons::MIDDLE, PTRFLAGS_BUTTON3),
        (buttons::RIGHT, PTRFLAGS_BUTTON2),
    ] {
        if changed & mask != 0 {
            let down = next & mask != 0;
            client
                .send_input(&[InputEvent::mouse_button(flag, down, x, y)])
                .map_err(classify_poll)?;
        }
    }
    Ok(())
}
