// SPDX-License-Identifier: GPL-3.0-only

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use serde::Serialize;
use termera_core::domain::{SessionEvent, SessionId, SessionState};
use termera_session::{OutputError, Subscription};
use tokio::time::{Instant, interval_at, timeout};

use super::{Lease, Web, v1};

#[derive(serde::Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum Control {
    #[serde(rename = "terminal.resize")]
    Resize { columns: u16, rows: u16 },
}

const SEND_TIMEOUT: Duration = Duration::from_secs(3);
const PING_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Serialize)]
#[serde(tag = "kind")]
enum Notice {
    #[serde(rename = "terminal.stream_gap")]
    Gap { skipped: String },
    #[serde(rename = "error")]
    Error { code: &'static str },
}

async fn send(socket: &mut WebSocket, message: Message) -> bool {
    timeout(SEND_TIMEOUT, socket.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}

async fn event(socket: &mut WebSocket, payload: impl Serialize) -> bool {
    match serde_json::to_string(&payload) {
        Ok(text) => send(socket, Message::Text(text.into())).await,
        Err(_) => false,
    }
}

async fn state_event(
    socket: &mut WebSocket,
    lease: &Lease,
    wire_id: &str,
    state: SessionEvent,
) -> bool {
    if let Ok(mut payload) = v1::Event::for_owner(lease.owner, state) {
        payload.session_id = wire_id.to_owned();
        event(socket, payload).await
    } else {
        false
    }
}

pub(super) async fn drive(
    mut socket: WebSocket,
    web: &Web,
    lease: &Lease,
    id: SessionId,
    wire_id: &str,
    mut subscription: Subscription,
) {
    if web.stop.is_cancelled() || lease.stop.is_cancelled() {
        return;
    }
    let state = subscription.state.current();
    if !state_event(&mut socket, lease, wire_id, state).await || ended(state.state) {
        return;
    }
    let mut sequence = state.sequence;
    let mut last_pong = Instant::now();
    let mut heartbeat = interval_at(last_pong + PING_INTERVAL, PING_INTERVAL);
    loop {
        tokio::select! {
            _ = web.stop.cancelled() => break,
            _ = lease.stop.cancelled() => break,
            _ = heartbeat.tick() => {
                if last_pong.elapsed() > PING_INTERVAL * 2 || !send(&mut socket, Message::Ping("termera".into())).await {
                    break;
                }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Binary(input))) => {
                    if let Err(error) = web.sessions.send_input(lease.owner, id, &input)
                        && !event(&mut socket, Notice::Error { code: error.code() }).await {
                        break;
                    }
                }
                Some(Ok(Message::Text(text))) => {
                    let result = match serde_json::from_str(&text) {
                        Ok(Control::Resize { columns, rows }) => web.sessions.resize(
                            lease.owner,
                            id,
                            termera_session::PtySize { columns, rows, width_px: 0, height_px: 0 },
                        ),
                        Err(_) => Err(termera_core::domain::Error::InvalidInput),
                    };
                    if let Err(error) = result && !event(&mut socket, Notice::Error { code: error.code() }).await {
                        break;
                    }
                }
                Some(Ok(Message::Pong(bytes))) if bytes.as_ref() == b"termera" => {
                    last_pong = Instant::now();
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {},
                _ => return,
            },
            update = subscription.state.recv() => {
                let Some(state) = update else { break; };
                if state.sequence > sequence {
                    sequence = state.sequence;
                    if !state_event(&mut socket, lease, wire_id, state).await || ended(state.state) {
                        break;
                    }
                }
            }
            output = subscription.output.recv() => {
                let sent = match output {
                    Ok(chunk) => {
                        let mut bytes = Vec::with_capacity(2 + chunk.bytes().len());
                        bytes.extend_from_slice(&chunk.generation.to_be_bytes());
                        bytes.extend_from_slice(chunk.bytes());
                        send(&mut socket, Message::Binary(bytes.into())).await
                    }
                    Err(OutputError::Lagged(count)) => {
                        event(&mut socket, Notice::Gap { skipped: count.to_string() }).await
                    }
                    Err(OutputError::Closed) => break,
                };
                if !sent {
                    break;
                }
            }
        }
    }
    let _ = send(
        &mut socket,
        Message::Close(Some(CloseFrame {
            code: close_code::AWAY,
            reason: "stream closed".into(),
        })),
    )
    .await;
}

fn ended(state: SessionState) -> bool {
    matches!(state, SessionState::Closed | SessionState::Failed(_))
}
