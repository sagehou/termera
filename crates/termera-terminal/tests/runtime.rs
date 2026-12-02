// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use termera_domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error, Owner,
    RequestContext, Session, SessionProvider, SessionState, TenantId, UserId,
};
use termera_session::{ConnectMode, Connector, SessionManager, SessionPolicy, Transport};
use termera_terminal::{TerminalRuntime, Viewport};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    runtime::Handle,
    sync::watch,
    time::timeout,
};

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
async fn detached_view_rejoins_the_live_parser_and_its_protocol_replies() {
    let owner = Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    };
    let runtime = TerminalRuntime::new().unwrap();
    let (mut peer, stream) = duplex(1024);
    let connector = runtime.connector(Arc::new(Fixture(Mutex::new(Some(stream)))));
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
        ConnectionTarget::LocalShell,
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

    let foreign = Owner {
        user_id: UserId::new(2).unwrap(),
        ..owner
    };
    assert_eq!(runtime.attach(foreign, id).err(), Some(Error::NotFound));
    let mut view = runtime.attach(owner, id).unwrap();
    peer.write_all(b"ready\x1b[6n").await.unwrap();
    let mut report = [0; 6];
    timeout(LIMIT, peer.read_exact(&mut report))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&report, b"\x1b[1;6R");
    let frame = latest(&mut view, "ready").await;
    assert_eq!(frame.state.cursor_x, 5);
    drop(view);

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
    assert_eq!(frame.state.cols, 80);
    manager.shutdown().await.unwrap();
    runtime.shutdown().unwrap();
}
