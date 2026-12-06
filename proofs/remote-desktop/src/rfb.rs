// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::BTreeSet,
    future::pending,
    net::{Ipv4Addr, SocketAddrV4},
    time::{Duration, Instant},
};
use tokio::{net::TcpStream, sync::mpsc, time};
use vnc::{PixelFormat, VncClient, VncConnector, VncEncoding, VncError, VncEvent, X11Event};

use crate::{Failure, Input, Size, Update, frame::Surface, valid_clipboard};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) async fn connect(
    port: u16,
    inputs: &mut mpsc::Receiver<Input>,
    publish: &impl Fn(Update),
) -> Result<(), Failure> {
    let client = time::timeout(CONNECT_TIMEOUT, async {
        let stream = TcpStream::connect(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|_| Failure::Connect)?;
        stream.set_nodelay(true).map_err(|_| Failure::Connect)?;
        VncConnector::<_, std::future::Ready<Result<String, VncError>>>::new(stream)
            .set_pixel_format(PixelFormat::rgba())
            .add_encoding(VncEncoding::Raw)
            .add_encoding(VncEncoding::DesktopSizePseudo)
            .add_encoding(VncEncoding::ExtendedDesktopSizePseudo)
            .build()
            .map_err(|_| Failure::Protocol)?
            .try_start()
            .await
            .map_err(|_| Failure::Protocol)?
            .finish()
            .map_err(|_| Failure::Protocol)
    })
    .await
    .map_err(|_| Failure::Timeout)??;
    publish(Update::Connected);
    let result = drive(&client, inputs, publish).await;
    let _ = time::timeout(WRITE_TIMEOUT, client.close()).await;
    result
}

async fn send(client: &VncClient, event: X11Event) -> Result<(), Failure> {
    time::timeout(WRITE_TIMEOUT, client.input(event))
        .await
        .map_err(|_| Failure::Timeout)?
        .map_err(|_| Failure::Disconnected)
}

async fn drive(
    client: &VncClient,
    inputs: &mut mpsc::Receiver<Input>,
    publish: &impl Fn(Update),
) -> Result<(), Failure> {
    let mut surface = None::<Surface>;
    let mut dirty = None;
    let mut refresh = false;
    let mut layout_seen = false;
    let mut tick = time::interval(Duration::from_millis(16));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    // Resize waits on a protocol acknowledgement while the main loop drains decoder events.
    let mut resize_request = None;
    let mut keys = BTreeSet::new();
    let mut pointer = (0, 0, 0);
    loop {
        tokio::select! {
            message = client.recv_event() => {
                let update = message.map_err(|_| Failure::Disconnected)?;
                let new_geometry = match update {
                    VncEvent::SetResolution(screen) => Some((screen.width, screen.height)),
                    VncEvent::DesktopUpdate(event) => {
                        // TigerVNC can answer full requests with only a layout rectangle.
                        if !layout_seen {
                            refresh = true;
                        }
                        layout_seen = true;
                        event.layout.map(|layout| (layout.width, layout.height))
                    }
                    VncEvent::RawImage(rect, pixels) => {
                        let now = Instant::now();
                        surface.as_mut().ok_or(Failure::Protocol)?.apply(rect, &pixels)?;
                        dirty.get_or_insert(now);
                        refresh = true;
                        None
                    }
                    VncEvent::Text(text) if valid_clipboard(&text) => {
                        publish(Update::Clipboard(text));
                        None
                    }
                    VncEvent::Error(_) => return Err(Failure::Protocol),
                    _ => None,
                };
                if let Some((width, height)) = new_geometry {
                    let size = Size::new(width, height)?;
                    if let Some(surface) = &mut surface {
                        if surface.resize(size) {
                            dirty = None;
                            refresh = true;
                        }
                    } else {
                        surface = Some(Surface::new(size));
                    }
                }
            }
            event = inputs.recv() => match event {
                Some(Input::Reconnect) => return Ok(()),
                Some(Input::Key { symbol, down }) => {
                    if down || keys.contains(&symbol) {
                        send(client, X11Event::KeyEvent((symbol, down).into())).await?;
                        if down { keys.insert(symbol); } else { keys.remove(&symbol); }
                    }
                }
                Some(Input::Pointer { x, y, buttons }) => {
                    send(client, X11Event::PointerEvent((x, y, buttons).into())).await?;
                    pointer = (x, y, buttons);
                }
                Some(Input::Release) => {
                    for symbol in std::mem::take(&mut keys) {
                        send(client, X11Event::KeyEvent((symbol, false).into())).await?;
                    }
                    if pointer.2 != 0 {
                        pointer.2 = 0;
                        send(client, X11Event::PointerEvent(pointer.into())).await?;
                    }
                }
                Some(Input::Clipboard(text)) => send(client, X11Event::CopyText(text)).await?,
                Some(Input::Resize(size)) if resize_request.is_none() => {
                    resize_request = Some(Box::pin(resize_desktop(client, size)));
                }
                Some(Input::Resize(_)) => {}
                None => return Err(Failure::Disconnected),
            },
            result = async {
                match resize_request.as_mut() {
                    Some(request) => request.await,
                    None => pending().await,
                }
            } => {
                resize_request = None;
                if let Err(error) = result { publish(Update::Failure(error)); }
            }
            _ = tick.tick(), if dirty.is_some() || refresh => {
                if let Some(ready) = dirty.take() && let Some(surface) = &surface {
                    publish(Update::Frame(surface.frame(ready)));
                }
                if std::mem::take(&mut refresh) {
                    send(client, X11Event::Refresh).await?;
                }
            }
        }
    }
}

async fn resize_desktop(client: &VncClient, size: Size) -> Result<(), Failure> {
    client
        .resize_desktop(size.width(), size.height())
        .await
        .map(|_| ())
        .map_err(|_| Failure::Resize)
}
