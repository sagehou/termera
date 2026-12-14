// SPDX-License-Identifier: GPL-3.0-only

//! P22 regression scenarios for session counts, output bounds and reconnect storms.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use termera_domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error, Owner,
    RequestContext, Session, SessionId, SessionProvider, SessionState, TenantId, UserId,
};
use termera_session::{
    CHUNK_BYTES, ConnectMode, Connector, OUTPUT_CAPACITY, OutputError, SessionManager,
    SessionPolicy, Subscription, Transport,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    runtime::Handle,
    time::{sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(10);

enum Attempt {
    Open(DuplexStream),
}

struct Fixture {
    attempts: Mutex<VecDeque<Attempt>>,
    opens: AtomicUsize,
}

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
            self.opens.fetch_add(1, Ordering::SeqCst);
            match self
                .attempts
                .lock()
                .map_err(|_| Error::Internal)?
                .pop_front()
            {
                Some(Attempt::Open(stream)) => Ok(Box::new(stream) as Box<dyn Transport>),
                None => Err(Error::Unavailable),
            }
        })
    }
}

fn pair() -> (Attempt, DuplexStream) {
    let (transport, peer) = duplex(CHUNK_BYTES);
    (Attempt::Open(transport), peer)
}

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn profile() -> ConnectionProfile {
    ConnectionProfile::new(
        ConnectionId::new(1).unwrap(),
        "Regression".into(),
        ConnectionTarget::LocalShell {
            shell: termera_domain::LocalShellKind::Default,
        },
        None,
    )
    .unwrap()
}

fn policy(max_retries: u8) -> SessionPolicy {
    SessionPolicy {
        connect_timeout: Duration::from_millis(100),
        write_timeout: Duration::from_millis(100),
        retry_delay: Duration::from_millis(1),
        max_retries,
    }
}

async fn start(manager: &SessionManager) -> SessionId {
    let never = || false;
    let request = RequestContext::new(owner(), Instant::now() + WAIT, &never);
    manager
        .start(request, profile(), Capability::Terminal)
        .await
        .unwrap()
        .id
}

async fn wait_state(subscription: &mut Subscription, expected: SessionState) {
    timeout(WAIT, async {
        if subscription.state.current().state == expected {
            return;
        }
        while let Some(event) = subscription.state.recv().await {
            if event.state == expected {
                return;
            }
        }
        assert_eq!(subscription.state.current().state, expected);
    })
    .await
    .unwrap();
}

async fn wait_output(manager: &SessionManager, id: SessionId, expected: u64) {
    timeout(WAIT, async {
        while manager.metrics(owner(), id).unwrap().output_bytes < expected {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn session_counts_and_output_bursts_stay_bounded() {
    const BURSTS: usize = OUTPUT_CAPACITY + 8;

    for count in [1usize, 10, 30] {
        let (attempts, mut peers): (Vec<_>, Vec<_>) = (0..count).map(|_| pair()).unzip();
        let connector = Arc::new(Fixture {
            attempts: Mutex::new(attempts.into()),
            opens: AtomicUsize::new(0),
        });
        let manager = SessionManager::new(Handle::current(), connector.clone(), policy(0));
        let mut ids = Vec::new();
        let mut subscriptions = Vec::new();
        for _ in 0..count {
            let id = start(&manager).await;
            ids.push(id);
            subscriptions.push(manager.subscribe(owner(), id).unwrap());
        }
        for subscription in &mut subscriptions {
            wait_state(subscription, SessionState::Active).await;
        }

        for peer in &mut peers {
            for _ in 0..BURSTS {
                peer.write_all(&[b'x'; CHUNK_BYTES]).await.unwrap();
            }
        }
        let expected = (BURSTS * CHUNK_BYTES) as u64;
        for id in &ids {
            wait_output(&manager, *id, expected).await;
        }
        for id in &ids {
            let metrics = manager.metrics(owner(), *id).unwrap();
            assert_eq!(metrics.output_bytes, expected);
            assert!(metrics.output_high_water_chunks <= OUTPUT_CAPACITY as u64);
            assert_eq!(metrics.reconnect_attempts, 0);
        }

        // The subscribers deliberately did not drain their bounded queues.
        for subscription in &mut subscriptions {
            let Err(OutputError::Lagged(lag)) = subscription.output.recv().await else {
                panic!("a slow subscriber must observe a discontinuity");
            };
            assert!(lag > 0);
        }
        drop(subscriptions);

        manager.shutdown().await.unwrap();
        for id in &ids {
            assert_eq!(
                manager.snapshot(owner(), *id).unwrap().state,
                SessionState::Closed
            );
        }
        for peer in &mut peers {
            let mut byte = [0_u8; 1];
            assert_eq!(
                timeout(WAIT, peer.read(&mut byte)).await.unwrap().unwrap(),
                0
            );
        }

        let never = || false;
        let request = RequestContext::new(owner(), Instant::now() + WAIT, &never);
        assert_eq!(
            manager
                .start(request, profile(), Capability::Terminal)
                .await,
            Err(Error::Unavailable)
        );
        assert_eq!(connector.opens.load(Ordering::SeqCst), count);
    }
}

#[tokio::test]
async fn reconnect_storm_stays_within_the_retry_budget() {
    const SESSIONS: usize = 30;
    const RETRIES: u8 = 3;
    const ATTEMPTS: usize = RETRIES as usize + 1;

    let (attempts, peers): (Vec<_>, Vec<_>) = (0..SESSIONS * ATTEMPTS).map(|_| pair()).unzip();
    // Every transport loses its peer immediately, so each open ends at EOF.
    drop(peers);
    let connector = Arc::new(Fixture {
        attempts: Mutex::new(attempts.into()),
        opens: AtomicUsize::new(0),
    });
    let manager = SessionManager::new(Handle::current(), connector.clone(), policy(RETRIES));
    let mut ids = Vec::new();
    let mut subscriptions = Vec::new();
    for _ in 0..SESSIONS {
        let id = start(&manager).await;
        ids.push(id);
        subscriptions.push(manager.subscribe(owner(), id).unwrap());
    }
    for subscription in &mut subscriptions {
        wait_state(subscription, SessionState::Failed(Error::Unavailable)).await;
    }
    assert_eq!(connector.opens.load(Ordering::SeqCst), SESSIONS * ATTEMPTS);
    for id in &ids {
        assert_eq!(
            manager.metrics(owner(), *id).unwrap().reconnect_attempts,
            RETRIES as u64
        );
    }
    manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn ten_sessions_soak_keeps_output_bounded() {
    let seconds = std::env::var("TERMERA_SOAK_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(5_u64);
    const SESSIONS: usize = 10;
    let line = b"0123456789".repeat(8);

    let (attempts, mut peers): (Vec<_>, Vec<_>) = (0..SESSIONS).map(|_| pair()).unzip();
    let connector = Arc::new(Fixture {
        attempts: Mutex::new(attempts.into()),
        opens: AtomicUsize::new(0),
    });
    let manager = SessionManager::new(Handle::current(), connector, policy(0));
    let mut ids = Vec::new();
    let mut subscriptions = Vec::new();
    for _ in 0..SESSIONS {
        let id = start(&manager).await;
        ids.push(id);
        subscriptions.push(manager.subscribe(owner(), id).unwrap());
    }
    for subscription in &mut subscriptions {
        wait_state(subscription, SessionState::Active).await;
    }

    for _ in 0..seconds {
        for peer in &mut peers {
            peer.write_all(&line).await.unwrap();
        }
        for id in &ids {
            assert!(
                manager
                    .metrics(owner(), *id)
                    .unwrap()
                    .output_high_water_chunks
                    <= OUTPUT_CAPACITY as u64
            );
        }
        sleep(Duration::from_secs(1)).await;
    }

    let expected = seconds * line.len() as u64;
    for id in &ids {
        wait_output(&manager, *id, expected).await;
        let metrics = manager.metrics(owner(), *id).unwrap();
        assert_eq!(metrics.output_bytes, expected);
        assert!(metrics.output_high_water_chunks <= OUTPUT_CAPACITY as u64);
    }
    drop(subscriptions);
    manager.shutdown().await.unwrap();
    for id in &ids {
        assert_eq!(
            manager.snapshot(owner(), *id).unwrap().state,
            SessionState::Closed
        );
    }
}
