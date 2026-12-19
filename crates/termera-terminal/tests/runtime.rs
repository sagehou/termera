// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use termera_domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error,
    LocalShellKind, Owner, RequestContext, Session, SessionId, SessionProvider, SessionState,
    TenantId, UserId,
};
use termera_session::{ConnectMode, Connector, SessionManager, SessionPolicy, Transport};
use termera_terminal::{
    TerminalInput, TerminalRuntime, Viewport,
    ghostty::{ColorDefaults, Key, Limits, MouseButton, MouseButtonEvent, SearchMatch, Terminal},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    runtime::Handle,
    sync::watch,
    time::timeout,
};

#[path = "runtime/zmodem.rs"]
mod zmodem;

const LIMIT: Duration = Duration::from_secs(5);

struct Fixture(Mutex<Option<DuplexStream>>);

impl Connector for Fixture {
    fn capabilities(&self, _: &ConnectionTarget) -> &[Capability] {
        &[Capability::Terminal]
    }

    fn connect<'a>(
        &'a self,
        _: Session,
        _: &'a ConnectionProfile,
        _: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .take()
                .map(|stream| Box::new(stream) as Box<dyn Transport>)
                .ok_or(Error::Unsupported)
        })
    }
}

struct TerminalFixture {
    owner: Owner,
    id: SessionId,
    runtime: TerminalRuntime,
    manager: SessionManager,
    peer: DuplexStream,
}

impl TerminalFixture {
    async fn start() -> Self {
        Self::with_colors(None).await
    }

    async fn with_colors(colors: Option<watch::Receiver<ColorDefaults>>) -> Self {
        let owner = Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        };
        let runtime = TerminalRuntime::new().unwrap();
        let (peer, stream) = duplex(1024);
        let connector = runtime.connector_with_display(
            Arc::new(Fixture(Mutex::new(Some(stream)))),
            watch::channel(Limits::default()).1,
            colors,
        );
        let manager = SessionManager::new(
            Handle::current(),
            Arc::new(connector),
            SessionPolicy {
                max_retries: 0,
                ..Default::default()
            },
        );
        let profile = ConnectionProfile::new(
            ConnectionId::new(1).unwrap(),
            "Fixture".into(),
            ConnectionTarget::LocalShell {
                shell: LocalShellKind::Default,
            },
            None,
        )
        .unwrap();
        let request = RequestContext::new(owner, Instant::now() + LIMIT, &|| false);
        let id = manager
            .start(request, profile, Capability::Terminal)
            .await
            .unwrap()
            .id;
        let mut state = manager.subscribe(owner, id).unwrap().state;
        timeout(LIMIT, async {
            while state.current().state != SessionState::Active {
                state.recv().await.unwrap();
            }
        })
        .await
        .unwrap();
        Self {
            owner,
            id,
            runtime,
            manager,
            peer,
        }
    }
}

async fn latest(view: &mut watch::Receiver<Option<Arc<Viewport>>>, prefix: &str) -> Arc<Viewport> {
    timeout(LIMIT, async {
        loop {
            let frame = view.borrow_and_update().clone();
            if let Some(frame) = frame {
                let row = &frame.rows[0];
                let text = row
                    .glyphs
                    .iter()
                    .map(|glyph| glyph.text.as_str())
                    .collect::<String>();
                if text.starts_with(prefix) {
                    return frame;
                }
            }
            view.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn palette_changes_refresh_an_idle_session_and_never_write_to_its_peer() {
    let initial = ColorDefaults {
        foreground: [100, 150, 200],
        background: [1, 2, 3],
        cursor: [255; 3],
        ansi: [[0; 3]; 16],
    };
    let (tx, rx) = watch::channel(initial);
    let mut fixture = TerminalFixture::with_colors(Some(rx)).await;
    let mut view = fixture.runtime.attach(fixture.owner, fixture.id).unwrap();
    fixture.peer.write_all(b"idle").await.unwrap();
    let before = latest(&mut view, "idle").await;
    assert_eq!(before.rows[0].glyphs[0].color, initial.foreground);

    tx.send_modify(|colors| colors.foreground = [10, 20, 30]);
    timeout(LIMIT, view.changed()).await.unwrap().unwrap();
    let after = latest(&mut view, "idle").await;
    assert_eq!(after.rows[0].glyphs[0].color, [10, 20, 30]);
    assert_eq!(before.state, after.state);

    drop(tx);
    fixture.peer.write_all(b"\x1b[6n").await.unwrap();
    let mut reply = [0; 6];
    timeout(LIMIT, fixture.peer.read_exact(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&reply, b"\x1b[1;5R");
}

#[tokio::test]
async fn detached_view_rejoins_the_live_parser_and_its_protocol_replies() {
    let TerminalFixture {
        owner,
        id,
        runtime,
        manager,
        mut peer,
    } = TerminalFixture::start().await;
    let foreign = Owner {
        user_id: UserId::new(2).unwrap(),
        ..owner
    };
    assert_eq!(runtime.attach(foreign, id).err(), Some(Error::NotFound));
    let mut view = runtime.attach(owner, id).unwrap();
    peer.write_all(b"\x1b[?1h\x1b[?1000h\x1b[?1004h\x1b[?1006h\x1b[?2004hready\x1b[6n")
        .await
        .unwrap();
    let mut report = [0; 6];
    timeout(LIMIT, peer.read_exact(&mut report))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&report, b"\x1b[1;6R");
    let frame = latest(&mut view, "ready").await;
    assert_eq!(frame.state.cursor_x, 5);
    assert_eq!(
        runtime.search(owner, id, "ready".into()).await,
        Ok(Some(SearchMatch { index: 0, count: 1 }))
    );
    assert_eq!(runtime.search(owner, id, "absent".into()).await, Ok(None));
    assert_eq!(
        runtime.search(foreign, id, "ready".into()).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        runtime
            .input(foreign, id, TerminalInput::Key(Key::Up))
            .await,
        Err(Error::NotFound)
    );
    assert_eq!(
        runtime
            .input(owner, id, TerminalInput::Paste("one\ntwo".into()))
            .await,
        Err(Error::PermissionDenied)
    );
    assert_eq!(
        runtime
            .input(owner, id, TerminalInput::Commit("\x1b".into()))
            .await,
        Err(Error::InvalidInput)
    );
    for (event, expected) in [
        (TerminalInput::Key(Key::Up), b"\x1bOA".as_slice()),
        (TerminalInput::Key(Key::Down), b"\x1bOB".as_slice()),
        (
            TerminalInput::parse_key("ctrl-d").unwrap(),
            b"\x04".as_slice(),
        ),
        (
            TerminalInput::parse_key("alt-x").unwrap(),
            b"\x1bx".as_slice(),
        ),
        (
            TerminalInput::parse_key("f5").unwrap(),
            b"\x1b[15~".as_slice(),
        ),
        (TerminalInput::Focus(true), b"\x1b[I".as_slice()),
        (
            TerminalInput::MouseButton(MouseButtonEvent {
                position: [18.0, 20.0],
                button: MouseButton::Right,
                pressed: true,
                shift: true,
                control: false,
                alt: false,
            }),
            b"\x1b[<6;3;2M".as_slice(),
        ),
        (
            TerminalInput::MouseButton(MouseButtonEvent {
                position: [18.0, 20.0],
                button: MouseButton::Right,
                pressed: false,
                shift: true,
                control: false,
                alt: false,
            }),
            b"\x1b[<6;3;2m".as_slice(),
        ),
        (TerminalInput::Commit("界".into()), "界".as_bytes()),
        (
            TerminalInput::Paste("測試".into()),
            "\x1b[200~測試\x1b[201~".as_bytes(),
        ),
    ] {
        timeout(LIMIT, runtime.input(owner, id, event))
            .await
            .unwrap()
            .unwrap();
        let mut encoded = vec![0; expected.len()];
        timeout(LIMIT, peer.read_exact(&mut encoded))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(encoded, expected);
    }
    peer.write_all(b"\x1b[?2048h").await.unwrap();
    let mut geometry = vec![0; b"\x1b[48;24;80;432;720t".len()];
    timeout(LIMIT, peer.read_exact(&mut geometry))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(geometry, b"\x1b[48;24;80;432;720t");
    runtime
        .input(
            owner,
            id,
            TerminalInput::Resize {
                columns: 100,
                rows: 30,
            },
        )
        .await
        .unwrap();
    let mut geometry = vec![0; b"\x1b[48;30;100;540;900t".len()];
    timeout(LIMIT, peer.read_exact(&mut geometry))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(geometry, b"\x1b[48;30;100;540;900t");
    runtime
        .input(
            owner,
            id,
            TerminalInput::ResizeGrid {
                columns: 100,
                rows: 30,
                cell: [12, 24],
            },
        )
        .await
        .unwrap();
    let mut geometry = vec![0; b"\x1b[48;30;100;720;1200t".len()];
    timeout(LIMIT, peer.read_exact(&mut geometry))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(geometry, b"\x1b[48;30;100;720;1200t");
    runtime
        .input(owner, id, TerminalInput::MousePress { x: 18.0, y: 20.0 })
        .await
        .unwrap();
    let mut mouse = [0; 9];
    timeout(LIMIT, peer.read_exact(&mut mouse))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&mouse, b"\x1b[<0;2;1M");
    peer.write_all(b"\x1b[H\x1b]8;;https://example.invalid/docs\x1b\\link\x1b]8;;\x1b\\")
        .await
        .unwrap();
    latest(&mut view, "link").await;
    assert_eq!(
        runtime.hyperlink(owner, id, 0, 0).await,
        Ok(Some("https://example.invalid/docs".into()))
    );
    assert_eq!(runtime.hyperlink(owner, id, 5, 0).await, Ok(None));
    assert_eq!(runtime.hyperlink(owner, id, 400, 0).await, Ok(None));
    assert_eq!(
        runtime.hyperlink(foreign, id, 0, 0).await,
        Err(Error::NotFound)
    );
    drop(view);
    assert_eq!(
        runtime.snapshot(foreign, id).await.err(),
        Some(Error::NotFound)
    );
    let checkpoint = runtime.snapshot(owner, id).await.unwrap();
    let mut restored = Terminal::restore(&checkpoint).unwrap();
    assert_eq!(restored.state().unwrap().cols, 100);
    assert!(restored.extract_text().unwrap().contains("link"));

    manager.send_input(owner, id, b"ping").unwrap();
    let mut input = [0; 4];
    timeout(LIMIT, peer.read_exact(&mut input))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&input, b"ping");
    let burst = b"count\r\n".repeat(12_000);
    timeout(LIMIT, peer.write_all(&burst))
        .await
        .unwrap()
        .unwrap();
    peer.write_all(b"\x1b[?1049h\x1b[Hlast frame")
        .await
        .unwrap();
    peer.shutdown().await.unwrap();
    let mut view = runtime.attach(owner, id).unwrap();
    let frame = latest(&mut view, "last frame").await;
    assert!(frame.state.alternate_screen());
    assert_eq!(frame.state.cols, 100);
    manager.shutdown().await.unwrap();
    runtime.shutdown().unwrap();
}
