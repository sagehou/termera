// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use termera_remote::{Event, Input, Provider, Session, SessionOptions, Size, VncConfig, buttons};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Seen {
    escape_key: AtomicBool,
    pointer: AtomicBool,
    clipboard: AtomicBool,
    raw_encoding: AtomicBool,
}

async fn read_u16(stream: &mut TcpStream) -> u16 {
    let mut bytes = [0; 2];
    stream.read_exact(&mut bytes).await.unwrap();
    u16::from_be_bytes(bytes)
}

async fn serve(mut stream: TcpStream, authentication: bool, seen: Arc<Seen>) {
    stream.write_all(b"RFB 003.008\n").await.unwrap();
    let mut version = [0; 12];
    stream.read_exact(&mut version).await.unwrap();
    assert_eq!(&version, b"RFB 003.008\n");
    if authentication {
        stream.write_all(&[1, 2]).await.unwrap();
        let selected = stream.read_u8().await.unwrap();
        assert_eq!(selected, 2);
        stream.write_all(&[0x5a; 16]).await.unwrap();
        let mut response = [0; 16];
        stream.read_exact(&mut response).await.unwrap();
        stream.write_all(&0u32.to_be_bytes()).await.unwrap();
    } else {
        stream.write_all(&[1, 1]).await.unwrap();
        let selected = stream.read_u8().await.unwrap();
        assert_eq!(selected, 1);
        stream.write_all(&0u32.to_be_bytes()).await.unwrap();
    }
    let _shared = stream.read_u8().await.unwrap();

    let mut init = Vec::new();
    init.extend_from_slice(&2u16.to_be_bytes());
    init.extend_from_slice(&2u16.to_be_bytes());
    init.extend_from_slice(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 0, 8, 16, 0, 0, 0]);
    init.extend_from_slice(&4u32.to_be_bytes());
    init.extend_from_slice(b"test");
    stream.write_all(&init).await.unwrap();

    let mut clipboard_sent = false;
    loop {
        let message = match timeout(Duration::from_millis(200), stream.read_u8()).await {
            Ok(Ok(message)) => message,
            _ => return,
        };
        match message {
            0 => {
                let mut format = [0; 19];
                stream.read_exact(&mut format).await.unwrap();
            }
            2 => {
                let mut padding = [0; 1];
                stream.read_exact(&mut padding).await.unwrap();
                let count = read_u16(&mut stream).await;
                for _ in 0..count {
                    let encoding = stream.read_i32().await.unwrap();
                    if encoding == 0 {
                        seen.raw_encoding.store(true, Ordering::Release);
                    }
                }
            }
            3 => {
                let mut request = [0; 9];
                stream.read_exact(&mut request).await.unwrap();
                if !seen.raw_encoding.load(Ordering::Acquire) {
                    continue;
                }
                stream
                    .write_all(&[
                        0, 0, 0, 1, // FramebufferUpdate, one rectangle
                        0, 0, 0, 0, 0, 2, 0, 2, // x, y, width, height
                        0, 0, 0, 0, // Raw encoding
                        255, 0, 0, 0, 0, 255, 0, 0, 0, 0, 255, 0, 255, 255, 255, 0,
                    ])
                    .await
                    .unwrap();
            }
            4 => {
                let mut event = [0; 7];
                stream.read_exact(&mut event).await.unwrap();
                if event[0] != 0 && event[3..7] == [0, 0, 0, 0x61] {
                    seen.escape_key.store(true, Ordering::Release);
                }
            }
            5 => {
                let mut event = [0; 5];
                stream.read_exact(&mut event).await.unwrap();
                if event[0] == buttons::LEFT {
                    seen.pointer.store(true, Ordering::Release);
                }
            }
            6 => {
                let mut header = [0; 7];
                stream.read_exact(&mut header).await.unwrap();
                let length = u32::from_be_bytes(header[3..7].try_into().unwrap()) as usize;
                let mut text = vec![0; length];
                stream.read_exact(&mut text).await.unwrap();
                if text == b"local" {
                    seen.clipboard.store(true, Ordering::Release);
                    if !clipboard_sent {
                        clipboard_sent = true;
                        stream
                            .write_all(&[
                                3, 0, 0, 0, 0, 0, 0, 6, b'r', b'e', b'm', b'o', b't', b'e',
                            ])
                            .await
                            .unwrap();
                    }
                }
            }
            _ => return,
        }
    }
}

async fn listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

#[tokio::test]
async fn vnc_auth_frame_input_and_clipboard_are_exercised() {
    let (listener, port) = listener().await;
    let seen = Arc::new(Seen::default());
    let server_seen = seen.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        serve(stream, true, server_seen).await;
    });
    let stop = CancellationToken::new();
    let mut session = Session::start(
        Provider::Vnc(
            VncConfig::new("127.0.0.1", port)
                .unwrap()
                .with_password("fixture"),
        ),
        SessionOptions::default(),
        stop.clone(),
    )
    .unwrap();
    let frames = session.frames();
    let mut events = session.events();
    let frame = timeout(TEST_TIMEOUT, frames.next())
        .await
        .expect("frame timed out")
        .expect("frame queue closed");
    assert_eq!(frame.size(), Size::new(2, 2).unwrap());
    assert_eq!(&frame.rgb()[..3], &[255, 0, 0]);
    assert_eq!(&frame.rgb()[3..6], &[0, 255, 0]);

    let commands = session.commands();
    commands
        .send(Input::Key {
            keysym: 0x61,
            down: true,
        })
        .unwrap();
    commands
        .send(Input::Pointer {
            x: 0,
            y: 0,
            buttons: buttons::LEFT,
        })
        .unwrap();
    commands.send(Input::Clipboard("local".into())).unwrap();
    commands.send(Input::Release).unwrap();

    timeout(TEST_TIMEOUT, async {
        loop {
            match events.recv().await {
                Ok(Event::Clipboard(text)) => {
                    assert_eq!(text, "remote");
                    break;
                }
                Ok(_) => {}
                Err(_) => panic!("event stream closed"),
            }
        }
    })
    .await
    .expect("clipboard event timed out");
    assert!(seen.escape_key.load(Ordering::Acquire));
    assert!(seen.pointer.load(Ordering::Acquire));
    assert!(seen.clipboard.load(Ordering::Acquire));
    let _ = session.shutdown();
    let _ = timeout(TEST_TIMEOUT, server).await;
}

#[tokio::test]
async fn an_unauthenticated_vnc_endpoint_still_gets_a_handshake() {
    let (listener, port) = listener().await;
    let seen = Arc::new(Seen::default());
    let server_seen = seen.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        serve(stream, false, server_seen).await;
    });
    let stop = CancellationToken::new();
    let mut session = Session::start(
        Provider::Vnc(VncConfig::new("127.0.0.1", port).unwrap()),
        SessionOptions {
            auto_reconnect: false,
            ..SessionOptions::default()
        },
        stop,
    )
    .unwrap();
    let frame = timeout(TEST_TIMEOUT, session.frames().next())
        .await
        .expect("frame timed out")
        .expect("frame queue closed");
    assert_eq!(frame.size(), Size::new(2, 2).unwrap());
    let _ = session.shutdown();
    let _ = timeout(TEST_TIMEOUT, server).await;
}
