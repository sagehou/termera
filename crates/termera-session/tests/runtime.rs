// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::VecDeque,
    future::pending,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use termera_domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error, Owner,
    RequestContext, Session, SessionId, SessionProvider, SessionState, TenantId, UserId,
};
use termera_session::{
    CHUNK_BYTES, ConnectMode, Connector, INPUT_CAPACITY, MAX_SESSIONS, OUTPUT_CAPACITY,
    OutputError, SessionManager, SessionPolicy, Subscription, Transport,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, DuplexStream, ReadBuf, duplex, join, sink},
    net::{TcpListener, TcpStream},
    runtime::Handle,
    sync::mpsc,
    time::{sleep, timeout},
};

enum Attempt {
    Open(Box<dyn Transport>),
    Reject(Error),
    Stall,
}

struct Script {
    attempts: Mutex<VecDeque<Attempt>>,
    observed: mpsc::Sender<(SessionId, ConnectMode)>,
    dropped: AtomicUsize,
}

impl Connector for Script {
    fn capabilities(&self, _: &ConnectionTarget) -> &[Capability] {
        &[Capability::Terminal]
    }

    fn connect<'a>(
        &'a self,
        session: Session,
        _: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>> {
        Box::pin(async move {
            let _ = self.observed.try_send((session.id, mode));
            let attempt = self.attempts.lock().unwrap().pop_front();
            match attempt {
                Some(Attempt::Open(stream)) => Ok(stream),
                Some(Attempt::Reject(error)) => Err(error),
                Some(Attempt::Stall) => {
                    struct CountDrop<'a>(&'a AtomicUsize);
                    impl Drop for CountDrop<'_> {
                        fn drop(&mut self) {
                            self.0.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    let _drop = CountDrop(&self.dropped);
                    pending().await
                }
                None => panic!("unexpected connection attempt"),
            }
        })
    }
}

fn script(
    attempts: impl IntoIterator<Item = Attempt>,
) -> (Arc<Script>, mpsc::Receiver<(SessionId, ConnectMode)>) {
    let (observed, events) = mpsc::channel(2 * MAX_SESSIONS + 1);
    (
        Arc::new(Script {
            attempts: Mutex::new(attempts.into_iter().collect()),
            observed,
            dropped: AtomicUsize::new(0),
        }),
        events,
    )
}

fn pair(capacity: usize) -> (Attempt, DuplexStream) {
    let (transport, peer) = duplex(capacity);
    (Attempt::Open(Box::new(transport)), peer)
}

fn owner(n: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(n).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

async fn start(manager: &SessionManager) -> Result<SessionId, Error> {
    let profile = ConnectionProfile::new(
        ConnectionId::new(1).unwrap(),
        "Fixture".into(),
        ConnectionTarget::LocalShell {
            shell: termera_domain::LocalShellKind::Default,
        },
        None,
    )?;
    let request = RequestContext::new(owner(1), Instant::now() + Duration::from_secs(5), &|| false);
    let started = manager
        .start(request, profile, Capability::Terminal)
        .await?;
    assert_eq!(started.state, SessionState::Created);
    Ok(started.id)
}

fn policy(retries: u8) -> SessionPolicy {
    SessionPolicy {
        connect_timeout: Duration::from_millis(100),
        write_timeout: Duration::from_millis(100),
        retry_delay: Duration::from_millis(20),
        max_retries: retries,
    }
}

async fn wait_state(subscription: &mut Subscription, expected: SessionState) {
    timeout(Duration::from_secs(2), async {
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

async fn until(mut predicate: impl FnMut() -> bool) {
    timeout(Duration::from_secs(5), async {
        while !predicate() {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn close_before_connect_and_cancel_during_connect_release_workers() {
    let (connector, mut attempts) = script([Attempt::Stall]);
    let manager = SessionManager::new(Handle::current(), connector.clone(), policy(0));
    let early = start(&manager).await.unwrap();
    manager.close(owner(1), early).await.unwrap();
    assert_eq!(
        manager.snapshot(owner(1), early).unwrap().state,
        SessionState::Closed
    );
    assert!(attempts.try_recv().is_err());

    let connecting = start(&manager).await.unwrap();
    assert_eq!(
        attempts.recv().await,
        Some((connecting, ConnectMode::Start))
    );
    assert_eq!(
        manager.snapshot(owner(1), connecting).unwrap().state,
        SessionState::Connecting
    );
    assert_eq!(
        manager.close(owner(2), connecting).await,
        Err(Error::NotFound)
    );
    let (initiator, duplicate) = tokio::join!(
        manager.close(owner(1), connecting),
        manager.close(owner(1), connecting)
    );
    assert_eq!((initiator, duplicate), (Ok(()), Ok(())));
    assert_eq!(connector.dropped.load(Ordering::Relaxed), 1);
    assert_eq!(
        manager.snapshot(owner(1), connecting).unwrap().state,
        SessionState::Closed
    );
}

#[tokio::test(start_paused = true)]
async fn timeout_is_reported_once_and_reconnect_obeys_the_limit() {
    let (connector, mut attempts) = script([Attempt::Stall, Attempt::Stall]);
    let manager = SessionManager::new(Handle::current(), connector.clone(), policy(1));
    let id = start(&manager).await.unwrap();
    let mut subscription = manager.subscribe(owner(1), id).unwrap();
    wait_state(
        &mut subscription,
        SessionState::Failed(Error::DeadlineExceeded),
    )
    .await;
    assert_eq!(attempts.try_recv(), Ok((id, ConnectMode::Start)));
    assert_eq!(attempts.try_recv(), Ok((id, ConnectMode::Start)));
    assert!(attempts.try_recv().is_err());
    assert_eq!(connector.dropped.load(Ordering::Relaxed), 2);
    assert_eq!(manager.metrics(owner(1), id).unwrap().reconnect_attempts, 1);
    assert!(matches!(
        subscription.output.recv().await,
        Err(OutputError::Closed)
    ));
    manager.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn resume_with_a_new_queue_does_not_replay_old_input() {
    let (first, first_peer) = pair(1);
    let (resume, mut second_peer) = pair(CHUNK_BYTES);
    let (connector, mut attempts) = script([first, resume]);
    let manager = SessionManager::new(Handle::current(), connector, policy(1));
    let id = start(&manager).await.unwrap();
    let mut subscription = manager.subscribe(owner(1), id).unwrap();
    wait_state(&mut subscription, SessionState::Active).await;
    assert_eq!(attempts.try_recv(), Ok((id, ConnectMode::Start)));

    let size = termera_session::PtySize {
        columns: 100,
        rows: 32,
        width_px: 0,
        height_px: 0,
    };
    assert_eq!(manager.resize(owner(2), id, size), Err(Error::NotFound));
    assert_eq!(
        manager.resize(
            owner(1),
            id,
            termera_session::PtySize { columns: 0, ..size }
        ),
        Err(Error::InvalidInput)
    );
    for _ in 0..INPUT_CAPACITY {
        manager.send_input(owner(1), id, b"old").unwrap();
    }
    assert_eq!(
        manager.send_input(owner(1), id, b"full"),
        Err(Error::ResourceExhausted)
    );
    assert_eq!(
        manager.metrics(owner(1), id).unwrap().input_rejected_full,
        1
    );
    drop(first_peer);
    wait_state(&mut subscription, SessionState::Reconnecting).await;
    assert_eq!(
        manager.send_input(owner(1), id, b"offline"),
        Err(Error::Unavailable)
    );
    wait_state(&mut subscription, SessionState::Active).await;
    assert_eq!(attempts.try_recv(), Ok((id, ConnectMode::Resume)));

    let mut input = [0; 3];
    assert!(
        timeout(
            Duration::from_millis(25),
            second_peer.read_exact(&mut input)
        )
        .await
        .is_err()
    );
    manager.send_input(owner(1), id, b"new").unwrap();
    second_peer.read_exact(&mut input).await.unwrap();
    assert_eq!(&input, b"new");
    second_peer.write_all(b"ok").await.unwrap();
    let output = subscription.output.recv().await.unwrap();
    assert_eq!(output.generation, 2);
    assert_eq!(output.bytes(), b"ok");
    manager.close(owner(1), id).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn provider_can_decline_resume_and_fail_the_original_session() {
    let (first, peer) = pair(16);
    let (connector, mut attempts) = script([first, Attempt::Reject(Error::Unsupported)]);
    let manager = SessionManager::new(Handle::current(), connector, policy(3));
    let id = start(&manager).await.unwrap();
    let mut subscription = manager.subscribe(owner(1), id).unwrap();
    wait_state(&mut subscription, SessionState::Active).await;
    drop(peer);
    wait_state(&mut subscription, SessionState::Failed(Error::Unsupported)).await;
    assert_eq!(attempts.try_recv(), Ok((id, ConnectMode::Start)));
    assert_eq!(attempts.try_recv(), Ok((id, ConnectMode::Resume)));
    assert!(attempts.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn close_cancels_pending_reconnect_delay() {
    let (first, peer) = pair(16);
    let (connector, mut attempts) = script([first]);
    let manager = SessionManager::new(Handle::current(), connector, policy(3));
    let id = start(&manager).await.unwrap();
    let mut subscription = manager.subscribe(owner(1), id).unwrap();
    wait_state(&mut subscription, SessionState::Active).await;
    drop(peer);
    wait_state(&mut subscription, SessionState::Reconnecting).await;
    manager.close(owner(1), id).await.unwrap();
    assert_eq!(attempts.try_recv(), Ok((id, ConnectMode::Start)));
    assert!(attempts.try_recv().is_err());
    assert_eq!(manager.metrics(owner(1), id).unwrap().reconnect_attempts, 0);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_writer_times_out_while_output_can_still_arrive() {
    let (first, mut peer) = pair(1);
    let (connector, _) = script([first]);
    let manager = SessionManager::new(Handle::current(), connector, policy(0));
    let id = start(&manager).await.unwrap();
    let mut subscription = manager.subscribe(owner(1), id).unwrap();
    wait_state(&mut subscription, SessionState::Active).await;
    manager.send_input(owner(1), id, b"held").unwrap();
    peer.write_all(b"o").await.unwrap();
    assert_eq!(subscription.output.recv().await.unwrap().bytes(), b"o");
    wait_state(
        &mut subscription,
        SessionState::Failed(Error::DeadlineExceeded),
    )
    .await;
}

#[tokio::test]
async fn detach_is_non_destructive_and_shutdown_closes_a_loopback_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (transport, (mut peer, _)) = tokio::try_join!(
        TcpStream::connect(listener.local_addr().unwrap()),
        listener.accept(),
    )
    .unwrap();
    let (connector, _) = script([Attempt::Open(Box::new(transport))]);
    let manager = SessionManager::new(Handle::current(), connector, policy(0));
    let id = start(&manager).await.unwrap();
    let mut subscription = manager.subscribe(owner(1), id).unwrap();
    wait_state(&mut subscription, SessionState::Active).await;
    drop(subscription);
    peer.write_all(b"detached").await.unwrap();
    until(|| {
        manager
            .metrics(owner(1), id)
            .unwrap()
            .output_without_subscribers
            > 0
    })
    .await;
    let mut reattached = manager.subscribe(owner(1), id).unwrap();
    assert_eq!(reattached.state.current().state, SessionState::Active);
    assert_eq!(reattached.state.current().session_id, id);
    peer.write_all(b"x").await.unwrap();
    let output = timeout(Duration::from_secs(2), reattached.output.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.bytes(), b"x");

    let (first, second) = tokio::join!(manager.shutdown(), manager.shutdown());
    assert_eq!((first, second), (Ok(()), Ok(())));
    assert_eq!(
        manager.snapshot(owner(1), id).unwrap().state,
        SessionState::Closed
    );
    assert_eq!(
        timeout(Duration::from_secs(2), peer.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(start(&manager).await, Err(Error::Unavailable));
}

#[tokio::test(start_paused = true)]
async fn a_continuously_ready_transport_does_not_starve_close() {
    struct BufferedReads(usize);

    impl AsyncRead for BufferedReads {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.0 > 0 {
                self.0 -= 1;
                buffer.put_slice(b"x");
            }
            Poll::Ready(Ok(()))
        }
    }

    const READS: usize = 16_384;
    let transport = join(BufferedReads(READS), sink());
    let (connector, mut attempts) = script([Attempt::Open(Box::new(transport))]);
    let manager = SessionManager::new(Handle::current(), connector, policy(0));
    let id = start(&manager).await.unwrap();
    assert_eq!(attempts.recv().await, Some((id, ConnectMode::Start)));
    manager.close(owner(1), id).await.unwrap();

    assert_eq!(
        manager.snapshot(owner(1), id).unwrap().state,
        SessionState::Closed
    );
    let received = manager.metrics(owner(1), id).unwrap().output_bytes;
    assert!(received > 0 && received < READS as u64);
}

#[tokio::test]
async fn output_soak_stays_bounded_for_a_slow_reader() {
    let (transport, mut peer) = pair(CHUNK_BYTES);
    let (connector, _) = script([transport]);
    let manager = SessionManager::new(Handle::current(), connector, policy(0));
    let id = start(&manager).await.unwrap();
    let mut subscriber = manager.subscribe(owner(1), id).unwrap();
    wait_state(&mut subscriber, SessionState::Active).await;

    const BURSTS: usize = 16_384;
    let chunk = [b'x'; CHUNK_BYTES];
    for _ in 0..BURSTS {
        peer.write_all(&chunk).await.unwrap();
    }
    until(|| manager.metrics(owner(1), id).unwrap().output_bytes == (BURSTS * CHUNK_BYTES) as u64)
        .await;
    let metrics = manager.metrics(owner(1), id).unwrap();
    assert_eq!(metrics.output_high_water_chunks, OUTPUT_CAPACITY as u64);
    let Err(OutputError::Lagged(lag)) = subscriber.output.recv().await else {
        panic!("a stalled subscriber must observe a discontinuity");
    };
    assert!(lag > 0);
    assert_eq!(
        manager
            .metrics(owner(1), id)
            .unwrap()
            .subscriber_lagged_chunks,
        lag
    );
    let next = subscriber.output.recv().await.unwrap();
    assert!(next.bytes().len() <= CHUNK_BYTES);
    manager.close(owner(1), id).await.unwrap();
}

#[tokio::test]
async fn live_registry_is_bounded_and_completed_slots_can_be_reused() {
    let (attempts, mut peers): (Vec<_>, Vec<_>) = (0..=MAX_SESSIONS).map(|_| pair(1)).unzip();
    let (connector, _) = script(attempts);
    let manager = SessionManager::new(Handle::current(), connector, policy(0));
    let mut ids = Vec::new();
    for _ in 0..MAX_SESSIONS {
        ids.push(start(&manager).await.unwrap());
    }
    assert_eq!(start(&manager).await, Err(Error::ResourceExhausted));
    let id = ids[0];
    let mut subscriber = manager.subscribe(owner(1), id).unwrap();
    wait_state(&mut subscriber, SessionState::Active).await;
    manager.close(owner(1), id).await.unwrap();
    assert_eq!(peers[0].read(&mut [0]).await.unwrap(), 0);
    let next = start(&manager).await.unwrap();
    assert!(!ids.contains(&next));
    assert_eq!(manager.snapshot(owner(1), id), Err(Error::NotFound));
    manager.shutdown().await.unwrap();
}
