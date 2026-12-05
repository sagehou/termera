// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::BTreeMap,
    future::pending,
    mem,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use termera_domain::{CapabilityFuture, Error, Owner, UserId};
use termera_session::OutputStream;
use termera_terminal::zmodem::{ZmodemSink, ZmodemStatus, ZmodemTarget};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    sync::{Notify, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use super::{LIMIT, TerminalFixture, latest};

const ZRINIT_FLAGS: u32 = 0x2100_0000;

#[derive(Clone, Default)]
struct Sink {
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    discarded: Arc<AtomicUsize>,
    blocked: Option<Arc<Notify>>,
}

impl ZmodemSink for Sink {
    fn open<'a>(&'a self, name: &'a str, _: u64) -> CapabilityFuture<'a, Box<dyn ZmodemTarget>> {
        Box::pin(async move {
            Ok(Box::new(Target {
                sink: self.clone(),
                name: name.into(),
                bytes: Vec::new(),
                committed: false,
            }) as Box<dyn ZmodemTarget>)
        })
    }
}

struct Target {
    sink: Sink,
    name: String,
    bytes: Vec<u8>,
    committed: bool,
}

impl ZmodemTarget for Target {
    fn write<'a>(&'a mut self, chunk: &'a [u8]) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            if let Some(blocked) = &self.sink.blocked {
                blocked.notify_one();
                pending::<()>().await;
            }
            self.bytes.extend_from_slice(chunk);
            Ok(())
        })
    }

    fn commit(mut self: Box<Self>) -> CapabilityFuture<'static, ()> {
        Box::pin(async move {
            let mut files = self.sink.files.lock().unwrap();
            if files.contains_key(&self.name) {
                return Err(Error::Conflict);
            }
            files.insert(self.name.clone(), mem::take(&mut self.bytes));
            self.committed = true;
            Ok(())
        })
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        if !self.committed {
            self.sink.discarded.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Copy)]
enum Encoding {
    Crc16,
    Crc32,
}

impl Encoding {
    fn checksum(self, bytes: &[u8]) -> Vec<u8> {
        match self {
            Self::Crc16 => {
                let mut crc = 0u16;
                for &byte in bytes {
                    for bit in (0..8).rev() {
                        let feedback = (crc >> 15) ^ u16::from((byte >> bit) & 1);
                        crc = (crc << 1) ^ (feedback * 0x1021);
                    }
                }
                crc.to_be_bytes().to_vec()
            }
            Self::Crc32 => {
                let mut crc = u32::MAX;
                for &byte in bytes {
                    for bit in 0..8 {
                        let feedback = (crc ^ u32::from(byte >> bit)) & 1;
                        crc = (crc >> 1) ^ (feedback * 0xedb8_8320);
                    }
                }
                (!crc).to_le_bytes().to_vec()
            }
        }
    }
}

fn fields(kind: u8, position: u32) -> [u8; 5] {
    let [p0, p1, p2, p3] = position.to_le_bytes();
    [kind, p0, p1, p2, p3]
}

fn hex(kind: u8, position: u32) -> Vec<u8> {
    let data = fields(kind, position);
    let mut wire = b"**\x18B".to_vec();
    for byte in data.into_iter().chain(Encoding::Crc16.checksum(&data)) {
        wire.extend(format!("{byte:02x}").bytes());
    }
    wire.extend_from_slice(b"\r\n");
    if !matches!(kind, 3 | 8) {
        wire.push(0x11);
    }
    wire
}

fn escape(bytes: &[u8], wire: &mut Vec<u8>) {
    for &byte in bytes {
        match byte {
            0x7f => wire.extend_from_slice(b"\x18l"),
            0xff => wire.extend_from_slice(b"\x18m"),
            _ if byte & 0x7f < 0x20 => wire.extend_from_slice(&[0x18, byte ^ 0x40]),
            _ => wire.push(byte),
        }
    }
}

fn binary(encoding: Encoding, kind: u8, position: u32) -> Vec<u8> {
    let data = fields(kind, position);
    let mut wire = match encoding {
        Encoding::Crc16 => b"*\x18A".to_vec(),
        Encoding::Crc32 => b"*\x18C".to_vec(),
    };
    escape(&data, &mut wire);
    escape(&encoding.checksum(&data), &mut wire);
    wire
}

fn packet(encoding: Encoding, bytes: &[u8], end: u8) -> Vec<u8> {
    let mut wire = Vec::new();
    escape(bytes, &mut wire);
    wire.extend_from_slice(&[0x18, end]);
    let mut data = bytes.to_vec();
    data.push(end);
    escape(&encoding.checksum(&data), &mut wire);
    if end == b'k' {
        wire.push(0x11);
    }
    wire
}

async fn send(peer: &mut DuplexStream, bytes: &[u8]) {
    timeout(LIMIT, peer.write_all(bytes))
        .await
        .unwrap()
        .unwrap();
}

async fn expect(peer: &mut DuplexStream, expected: &[u8]) {
    let mut wire = vec![0; expected.len()];
    timeout(LIMIT, peer.read_exact(&mut wire))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wire, expected);
}

async fn expect_output(output: &mut OutputStream, expected: &[u8]) {
    let seen = timeout(LIMIT, async {
        let mut seen = Vec::new();
        while seen.len() < expected.len() {
            seen.extend_from_slice(output.recv().await.unwrap().bytes());
        }
        seen
    })
    .await
    .unwrap();
    assert_eq!(seen, expected);
}

async fn status(
    watched: &mut watch::Receiver<ZmodemStatus>,
    expected: ZmodemStatus,
    limit: Duration,
) {
    drop(
        timeout(limit, watched.wait_for(|state| *state == expected))
            .await
            .unwrap()
            .unwrap(),
    );
}

async fn arm(
    fixture: &TerminalFixture,
    sink: &Sink,
    cancel: CancellationToken,
) -> watch::Receiver<ZmodemStatus> {
    let status = fixture
        .runtime
        .arm_zmodem(fixture.owner, fixture.id, Box::new(sink.clone()), cancel)
        .await
        .unwrap();
    assert_eq!(*status.borrow(), ZmodemStatus::Waiting);
    status
}

async fn init(peer: &mut DuplexStream, kind: u8) {
    send(peer, &hex(kind, 0)).await;
    expect(peer, &hex(1, ZRINIT_FLAGS)).await;
}

async fn offer(peer: &mut DuplexStream, encoding: Encoding, name: &str, size: usize) {
    let mut wire = binary(encoding, 4, 0);
    let metadata = format!("{name}\0{size} 0 0 0\0");
    wire.extend(packet(encoding, metadata.as_bytes(), b'k'));
    send(peer, &wire).await;
}

async fn data(peer: &mut DuplexStream, encoding: Encoding, offset: u32, bytes: &[u8]) {
    let mut wire = binary(encoding, 10, offset);
    wire.extend(packet(encoding, bytes, b'h'));
    send(peer, &wire).await;
}

async fn finish(peer: &mut DuplexStream, size: usize, trailing: &[u8]) {
    send(peer, &hex(11, size as u32)).await;
    expect(peer, &hex(1, ZRINIT_FLAGS)).await;
    send(peer, &hex(8, 0)).await;
    expect(peer, &hex(8, 0)).await;
    send(peer, b"O").await;
    let mut last = vec![b'O'];
    last.extend_from_slice(trailing);
    send(peer, &last).await;
}

async fn expect_abort(peer: &mut DuplexStream) {
    let mut reply = hex(7, 0);
    reply.extend_from_slice(&[0x18; 8]);
    expect(peer, &reply).await;
}

#[tokio::test]
async fn receives_crc32_with_a_split_start_and_hides_the_transfer() {
    let mut fixture = TerminalFixture::start().await;
    let sink = Sink::default();
    let mut watched = arm(&fixture, &sink, CancellationToken::new()).await;
    let mut view = fixture.runtime.attach(fixture.owner, fixture.id).unwrap();
    let mut output = fixture
        .manager
        .subscribe(fixture.owner, fixture.id)
        .unwrap()
        .output;
    let peer = &mut fixture.peer;

    let start = hex(0, 0);
    assert_eq!(start, b"**\x18B00000000000000\r\n\x11");
    send(peer, b"before**").await;
    expect_output(&mut output, b"before").await;
    latest(&mut view, "before").await;
    send(peer, &start[2..5]).await;
    send(peer, &start[5..]).await;
    expect(peer, &hex(1, ZRINIT_FLAGS)).await;

    let payload = b"hidden\x18\x11\x13\x7f\xff";
    offer(peer, Encoding::Crc32, "asset.bin", payload.len()).await;
    expect(peer, &hex(9, 0)).await;
    assert_eq!(
        *watched.borrow(),
        ZmodemStatus::Receiving {
            name: "asset.bin".into(),
            size: payload.len() as u64,
            bytes: 0
        }
    );
    data(peer, Encoding::Crc32, 0, payload).await;
    finish(peer, payload.len(), b"after").await;
    status(&mut watched, ZmodemStatus::Completed, LIMIT).await;
    assert!(sink.files.lock().unwrap()["asset.bin"] == payload.as_slice());
    expect_output(&mut output, b"after").await;
    assert_eq!(latest(&mut view, "beforeafter").await.state.cursor_x, 11);
    fixture.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn accepts_crc16_and_strips_both_kinds_of_path_separator() {
    let mut fixture = TerminalFixture::start().await;
    let sink = Sink::default();
    let mut watched = arm(&fixture, &sink, CancellationToken::new()).await;
    let peer = &mut fixture.peer;
    init(peer, 1).await;
    let payload = b"123456789";
    assert_eq!(Encoding::Crc16.checksum(payload), [0x31, 0xc3]);
    assert_eq!(Encoding::Crc32.checksum(payload), [0x26, 0x39, 0xf4, 0xcb]);
    offer(peer, Encoding::Crc16, r"C:\root/../note.txt", payload.len()).await;
    expect(peer, &hex(9, 0)).await;
    data(peer, Encoding::Crc16, 0, payload).await;
    finish(peer, payload.len(), b"").await;
    status(&mut watched, ZmodemStatus::Completed, LIMIT).await;
    assert!(sink.files.lock().unwrap()["note.txt"] == payload.as_slice());
    fixture.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn receives_subpackets_across_reads_and_acknowledges_stream_positions() {
    let mut fixture = TerminalFixture::start().await;
    let sink = Sink::default();
    let mut watched = arm(&fixture, &sink, CancellationToken::new()).await;
    let peer = &mut fixture.peer;
    let encoding = Encoding::Crc32;
    let payload: Vec<_> = (0..6500).map(|index| (index % 256) as u8).collect();
    init(peer, 0).await;
    offer(peer, encoding, "segments", payload.len()).await;
    expect(peer, &hex(9, 0)).await;
    send(peer, &binary(encoding, 10, 0)).await;
    send(peer, &packet(encoding, &payload[..2600], b'i')).await;
    send(peer, &packet(encoding, &payload[2600..5600], b'j')).await;
    expect(peer, &hex(3, 5600)).await;
    send(peer, &packet(encoding, &payload[5600..], b'k')).await;
    expect(peer, &hex(3, 6500)).await;
    finish(peer, payload.len(), b"").await;
    status(&mut watched, ZmodemStatus::Completed, LIMIT).await;
    assert!(sink.files.lock().unwrap()["segments"] == payload);
    fixture.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn reports_conflict_at_publish_and_keeps_the_existing_destination() {
    let mut fixture = TerminalFixture::start().await;
    let sink = Sink::default();
    sink.files
        .lock()
        .unwrap()
        .insert("file".into(), b"old".to_vec());
    let mut watched = arm(&fixture, &sink, CancellationToken::new()).await;
    let peer = &mut fixture.peer;
    init(peer, 0).await;
    offer(peer, Encoding::Crc32, "file", 3).await;
    expect(peer, &hex(9, 0)).await;
    data(peer, Encoding::Crc32, 0, b"new").await;
    send(peer, &hex(11, 3)).await;
    expect_abort(peer).await;
    status(&mut watched, ZmodemStatus::Failed(Error::Conflict), LIMIT).await;
    assert!(sink.files.lock().unwrap()["file"] == b"old".as_slice());
    assert_eq!(sink.discarded.load(Ordering::Relaxed), 1);
    fixture.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_unsafe_metadata_and_excessive_file_size() {
    for (name, size, error) in [
        ("unsafe\n/name", 1, Error::InvalidInput),
        ("file", 1024 * 1024 * 1024 + 1, Error::ResourceExhausted),
    ] {
        let mut fixture = TerminalFixture::start().await;
        let sink = Sink::default();
        let mut watched = arm(&fixture, &sink, CancellationToken::new()).await;
        let peer = &mut fixture.peer;
        init(peer, 0).await;
        offer(peer, Encoding::Crc32, name, size).await;
        expect_abort(peer).await;
        status(&mut watched, ZmodemStatus::Failed(error), LIMIT).await;
        assert!(sink.files.lock().unwrap().is_empty());
        assert_eq!(sink.discarded.load(Ordering::Relaxed), 0);
        fixture.manager.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn aborts_on_a_bad_checksum_without_publishing() {
    let mut fixture = TerminalFixture::start().await;
    let sink = Sink::default();
    let mut watched = arm(&fixture, &sink, CancellationToken::new()).await;
    let peer = &mut fixture.peer;
    init(peer, 0).await;
    offer(peer, Encoding::Crc32, "file", 3).await;
    expect(peer, &hex(9, 0)).await;
    send(peer, &binary(Encoding::Crc32, 10, 0)).await;
    let mut bad = packet(Encoding::Crc32, b"abc", b'h');
    bad[0] = b'b';
    send(peer, &bad).await;
    expect_abort(peer).await;
    status(
        &mut watched,
        ZmodemStatus::Failed(Error::InvalidInput),
        LIMIT,
    )
    .await;
    assert!(sink.files.lock().unwrap().is_empty());
    assert_eq!(sink.discarded.load(Ordering::Relaxed), 1);
    fixture.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancels_a_blocked_target_operation_and_discards_the_staged_file() {
    for disarm in [false, true] {
        let mut fixture = TerminalFixture::start().await;
        let blocked = Arc::new(Notify::new());
        let sink = Sink {
            blocked: Some(blocked.clone()),
            ..Sink::default()
        };
        let cancel = CancellationToken::new();
        let mut watched = arm(&fixture, &sink, cancel.clone()).await;
        let peer = &mut fixture.peer;
        init(peer, 0).await;
        offer(peer, Encoding::Crc32, "file", 4).await;
        expect(peer, &hex(9, 0)).await;
        data(peer, Encoding::Crc32, 0, b"data").await;
        timeout(LIMIT, blocked.notified()).await.unwrap();
        if disarm {
            fixture
                .runtime
                .disarm_zmodem(fixture.owner, fixture.id)
                .unwrap();
            assert!(!cancel.is_cancelled());
        } else {
            cancel.cancel();
        }
        expect_abort(peer).await;
        status(&mut watched, ZmodemStatus::Cancelled, LIMIT).await;
        assert!(sink.files.lock().unwrap().is_empty());
        assert_eq!(sink.discarded.load(Ordering::Relaxed), 1);
        fixture.manager.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn handles_a_peer_cancel_and_preserves_the_next_prompt() {
    let mut fixture = TerminalFixture::start().await;
    let sink = Sink::default();
    let mut watched = arm(&fixture, &sink, CancellationToken::new()).await;
    let mut output = fixture
        .manager
        .subscribe(fixture.owner, fixture.id)
        .unwrap()
        .output;
    let peer = &mut fixture.peer;
    init(peer, 0).await;
    offer(peer, Encoding::Crc32, "file", 4).await;
    expect(peer, &hex(9, 0)).await;
    send(peer, b"\x18\x18").await;
    send(peer, b"\x18\x18\x18\x18\x08\x08prompt").await;
    expect_abort(peer).await;
    status(&mut watched, ZmodemStatus::Cancelled, LIMIT).await;
    expect_output(&mut output, b"prompt").await;
    assert_eq!(sink.discarded.load(Ordering::Relaxed), 1);
    fixture.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn shuts_down_an_in_progress_receive() {
    let mut fixture = TerminalFixture::start().await;
    let sink = Sink::default();
    let mut watched = arm(&fixture, &sink, CancellationToken::new()).await;
    init(&mut fixture.peer, 0).await;
    offer(&mut fixture.peer, Encoding::Crc32, "file", 4).await;
    expect(&mut fixture.peer, &hex(9, 0)).await;
    fixture.runtime.shutdown().unwrap();
    expect_abort(&mut fixture.peer).await;
    status(&mut watched, ZmodemStatus::Cancelled, LIMIT).await;
    assert_eq!(sink.discarded.load(Ordering::Relaxed), 1);
    fixture.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn times_out_an_idle_sender_and_drops_the_staged_file() {
    let mut fixture = TerminalFixture::start().await;
    let sink = Sink::default();
    let mut watched = arm(&fixture, &sink, CancellationToken::new()).await;
    let peer = &mut fixture.peer;
    init(peer, 0).await;
    offer(peer, Encoding::Crc32, "file", 4).await;
    expect(peer, &hex(9, 0)).await;
    status(
        &mut watched,
        ZmodemStatus::Failed(Error::DeadlineExceeded),
        Duration::from_secs(15),
    )
    .await;
    expect_abort(peer).await;
    assert!(sink.files.lock().unwrap().is_empty());
    assert_eq!(sink.discarded.load(Ordering::Relaxed), 1);
    fixture.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn preserves_ordinary_output_and_requires_owner_scoped_arming() {
    let mut fixture = TerminalFixture::start().await;
    let sink = Sink::default();
    let runtime = &fixture.runtime;
    let id = fixture.id;
    let owner = fixture.owner;
    let foreign = Owner {
        user_id: UserId::new(2).unwrap(),
        ..owner
    };
    assert_eq!(
        runtime.zmodem_status(foreign, id).err(),
        Some(Error::NotFound)
    );
    assert_eq!(runtime.disarm_zmodem(foreign, id), Err(Error::NotFound));
    assert_eq!(
        runtime
            .arm_zmodem(
                foreign,
                id,
                Box::new(sink.clone()),
                CancellationToken::new()
            )
            .await
            .err(),
        Some(Error::NotFound)
    );
    let observed = runtime.zmodem_status(owner, id).unwrap();
    assert_eq!(*observed.borrow(), ZmodemStatus::Idle);

    let mut output = fixture.manager.subscribe(owner, id).unwrap().output;
    send(&mut fixture.peer, b"unarmed **\x18B00 ordinary").await;
    expect_output(&mut output, b"unarmed **\x18B00 ordinary").await;

    let mut watched = arm(&fixture, &sink, CancellationToken::new()).await;
    assert_eq!(*observed.borrow(), ZmodemStatus::Waiting);
    send(&mut fixture.peer, b"armed **").await;
    expect_output(&mut output, b"armed ").await;
    send(&mut fixture.peer, b"? ordinary**").await;
    expect_output(&mut output, b"**? ordinary").await;
    runtime.disarm_zmodem(owner, id).unwrap();
    expect_output(&mut output, b"**").await;
    status(&mut watched, ZmodemStatus::Cancelled, LIMIT).await;
    fixture.manager.shutdown().await.unwrap();
}
