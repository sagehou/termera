// SPDX-License-Identifier: GPL-3.0-only

//! Loopback FTP fixture and ProFTPD interoperability test.

#![cfg(target_os = "linux")]

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    net::SocketAddr,
    num::{NonZeroU16, NonZeroU32},
    sync::{
        Arc, Mutex as StdMutex, Once,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use termera_domain::{
    Error, Owner, RequestContext, SecretRef, TenantId, UserId,
    files::{FileName, FilePath, FileProvider, FileReader, MAX_READ_BYTES},
};
use termera_protocols::ftp::{FtpAccount, FtpEndpoint, FtpFiles, FtpOptions, FtpTls};
use termera_security::{SecretBytes, SecretStore};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

const USER: &str = "fixture-user";
const PASSWORD: &str = "fixture-password-that-must-not-be-logged";
const GREETING: &[u8] = b"220 fixture-greeting-that-must-not-be-logged\r\n";
const MISSING: &[u8] = b"fixture-remote-message-that-must-not-be-logged";

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn request(user: u128) -> RequestContext<'static> {
    RequestContext::new(
        owner(user),
        Instant::now() + Duration::from_secs(20),
        &|| false,
    )
}

fn path(value: &str) -> FilePath {
    FilePath::default().join(FileName::new(value).unwrap())
}

struct TestCredentials {
    owner: Owner,
    reference: SecretRef,
    password: Vec<u8>,
}

impl SecretStore for TestCredentials {
    fn read(&self, owner: Owner, reference: SecretRef) -> Result<SecretBytes, Error> {
        if owner != self.owner || reference != self.reference {
            return Err(Error::NotFound);
        }
        SecretBytes::new(self.password.clone())
    }

    fn write(&self, _: Owner, _: SecretRef, _: &SecretBytes) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn delete(&self, _: Owner, _: SecretRef) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
}

fn provider(server: &Server, options: FtpOptions, shutdown: &CancellationToken) -> FtpFiles {
    let reference = SecretRef::new(1).unwrap();
    let port = NonZeroU16::new(server.address.port()).unwrap();
    FtpFiles::new(
        Arc::new(TestCredentials {
            owner: owner(1),
            reference,
            password: PASSWORD.as_bytes().to_vec(),
        }),
        owner(1),
        FtpEndpoint::new("127.0.0.1", port).unwrap(),
        FtpAccount::new(USER, reference).unwrap(),
        options,
        shutdown,
    )
    .unwrap()
}

#[derive(Clone, Copy)]
enum Tls {
    Plain,
    Reject,
    AcceptThenClose,
}

struct Config {
    tls: Tls,
    files: BTreeMap<Vec<u8>, Vec<u8>>,
    listing: Vec<Vec<u8>>,
    greeting: Vec<u8>,
    missing: Vec<u8>,
    stall: bool,
}

impl Config {
    fn new() -> Self {
        Self {
            tls: Tls::Plain,
            files: BTreeMap::new(),
            listing: Vec::new(),
            greeting: GREETING.to_vec(),
            missing: MISSING.to_vec(),
            stall: false,
        }
    }

    fn file(mut self, name: &str, content: &[u8]) -> Self {
        self.files
            .insert(name.as_bytes().to_vec(), content.to_vec());
        self
    }

    fn listing(mut self, lines: Vec<Vec<u8>>) -> Self {
        self.listing = lines;
        self
    }

    fn tls(mut self, tls: Tls) -> Self {
        self.tls = tls;
        self
    }

    fn stall(mut self) -> Self {
        self.stall = true;
        self
    }
}

struct Server {
    address: SocketAddr,
    commands: Arc<StdMutex<Vec<Vec<u8>>>>,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Server {
    async fn start(config: Config) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let commands = Arc::new(StdMutex::new(Vec::new()));
        let stop = CancellationToken::new();
        let task = tokio::spawn(accept_loop(
            listener,
            Arc::new(config),
            Arc::clone(&commands),
            stop.clone(),
        ));
        Self {
            address,
            commands,
            stop,
            task,
        }
    }

    fn commands(&self) -> Vec<Vec<u8>> {
        self.commands.lock().unwrap().clone()
    }

    async fn wait_for_command(&self, prefix: &[u8]) {
        for _ in 0..100 {
            if self
                .commands()
                .iter()
                .any(|command| command.starts_with(prefix))
            {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "server did not receive {:?}",
            String::from_utf8_lossy(prefix)
        );
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
        self.task.abort();
    }
}

async fn accept_loop(
    listener: TcpListener,
    config: Arc<Config>,
    commands: Arc<StdMutex<Vec<Vec<u8>>>>,
    stop: CancellationToken,
) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            result = listener.accept() => {
                let Ok((socket, _)) = result else { break };
                let config = Arc::clone(&config);
                let commands = Arc::clone(&commands);
                let stop = stop.clone();
                connections.spawn(async move {
                    let _ = serve(socket, config, commands, stop).await;
                });
            }
            _ = connections.join_next(), if !connections.is_empty() => {}
        }
    }
    connections.abort_all();
}

async fn serve(
    socket: TcpStream,
    config: Arc<Config>,
    commands: Arc<StdMutex<Vec<Vec<u8>>>>,
    stop: CancellationToken,
) -> Result<(), ()> {
    let mut reader = BufReader::new(socket);
    reader
        .get_mut()
        .write_all(&config.greeting)
        .await
        .map_err(|_| ())?;
    let mut data: Option<TcpListener> = None;
    let mut restart = 0u64;
    loop {
        let mut line = Vec::new();
        let read = tokio::select! {
            _ = stop.cancelled() => break,
            result = timeout(Duration::from_secs(10), reader.read_until(b'\n', &mut line)) => {
                result.map_err(|_| ())?.map_err(|_| ())?
            }
        };
        if read == 0 {
            break;
        }
        if line.len() > 4096 {
            break;
        }
        commands.lock().unwrap().push(line.clone());
        let command = line
            .as_slice()
            .strip_suffix(b"\r\n".as_slice())
            .unwrap_or(line.as_slice());
        let (verb, argument) = match command.iter().position(|byte| *byte == b' ') {
            Some(index) => (&command[..index], &command[index + 1..]),
            None => (command, &[][..]),
        };
        if verb == b"AUTH".as_slice() {
            match config.tls {
                Tls::Reject | Tls::Plain => {
                    reply(&mut reader, b"502 AUTH not available\r\n").await?
                }
                Tls::AcceptThenClose => {
                    reply(&mut reader, b"234 start TLS\r\n").await?;
                    return Ok(());
                }
            }
        } else if verb == b"USER".as_slice() {
            reply(&mut reader, b"331 password required\r\n").await?;
        } else if verb == b"PASS".as_slice() {
            reply(&mut reader, b"230 logged in\r\n").await?;
        } else if verb == b"TYPE".as_slice() {
            reply(&mut reader, b"200 type set\r\n").await?;
        } else if verb == b"SIZE".as_slice() {
            match config.files.get(argument) {
                Some(content) => {
                    reply(&mut reader, format!("213 {}\r\n", content.len()).as_bytes()).await?
                }
                None => reply(&mut reader, &missing_reply(&config)).await?,
            }
        } else if verb == b"PASV".as_slice() {
            let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|_| ())?;
            let port = listener.local_addr().map_err(|_| ())?.port();
            data = Some(listener);
            reply(
                &mut reader,
                format!(
                    "227 Entering Passive Mode (203,0,113,7,{},{})\r\n",
                    port >> 8,
                    port & 0xff
                )
                .as_bytes(),
            )
            .await?;
        } else if verb == b"REST".as_slice() {
            match std::str::from_utf8(argument)
                .ok()
                .and_then(|text| text.parse::<u64>().ok())
            {
                Some(offset) => {
                    restart = offset;
                    reply(&mut reader, b"350 restart accepted\r\n").await?;
                }
                None => reply(&mut reader, b"501 bad restart\r\n").await?,
            }
        } else if verb == b"RETR".as_slice() {
            let Some(content) = config.files.get(argument).cloned() else {
                reply(&mut reader, &missing_reply(&config)).await?;
                continue;
            };
            let offset = std::mem::take(&mut restart).min(content.len() as u64) as usize;
            let Some(listener) = data.take() else {
                reply(&mut reader, b"425 use PASV first\r\n").await?;
                continue;
            };
            reply(&mut reader, b"150 opening data connection\r\n").await?;
            let Ok(Ok((mut socket, _))) = timeout(Duration::from_secs(5), listener.accept()).await
            else {
                reply(&mut reader, b"425 data connection failed\r\n").await?;
                continue;
            };
            if config.stall {
                let end = (offset + 4096).min(content.len());
                socket
                    .write_all(&content[offset..end])
                    .await
                    .map_err(|_| ())?;
                socket.flush().await.map_err(|_| ())?;
                let mut buffer = [0u8; 64];
                let _ = socket.read(&mut buffer).await;
            } else {
                socket.write_all(&content[offset..]).await.map_err(|_| ())?;
                socket.shutdown().await.map_err(|_| ())?;
            }
            drop(socket);
            let _ = reply(&mut reader, b"226 transfer complete\r\n").await;
        } else if verb == b"MLSD".as_slice() {
            let Some(listener) = data.take() else {
                reply(&mut reader, b"425 use PASV first\r\n").await?;
                continue;
            };
            reply(&mut reader, b"150 opening data connection\r\n").await?;
            let Ok(Ok((mut socket, _))) = timeout(Duration::from_secs(5), listener.accept()).await
            else {
                reply(&mut reader, b"425 data connection failed\r\n").await?;
                continue;
            };
            for line in &config.listing {
                socket.write_all(line).await.map_err(|_| ())?;
                socket.write_all(b"\r\n").await.map_err(|_| ())?;
            }
            socket.shutdown().await.map_err(|_| ())?;
            drop(socket);
            let _ = reply(&mut reader, b"226 transfer complete\r\n").await;
        } else if verb == b"QUIT".as_slice() {
            reply(&mut reader, b"221 bye\r\n").await?;
            break;
        } else {
            reply(&mut reader, b"502 command not implemented\r\n").await?;
        }
    }
    Ok(())
}

async fn reply(reader: &mut BufReader<TcpStream>, bytes: &[u8]) -> Result<(), ()> {
    reader.get_mut().write_all(bytes).await.map_err(|_| ())
}

fn missing_reply(config: &Config) -> Vec<u8> {
    let mut reply = b"550 ".to_vec();
    reply.extend_from_slice(&config.missing);
    reply.extend_from_slice(b"\r\n");
    reply
}

#[tokio::test]
async fn plain_reads_are_bounded_and_pin_passive_data_to_the_control_peer() {
    let content: Vec<u8> = (0..100_000).map(|index| (index % 251) as u8).collect();
    let server = Server::start(Config::new().file("dir/file.bin", &content)).await;
    let shutdown = CancellationToken::new();
    let files = provider(&server, FtpOptions::plaintext(), &shutdown);
    let target = path("dir").join(FileName::new("file.bin").unwrap());
    let mut file = files.open_read(request(1), &target).await.unwrap();
    assert_eq!(file.size(), Some(content.len() as u64));

    let first = file
        .read_range(request(1), 0, NonZeroU32::new(1024).unwrap())
        .await
        .unwrap();
    assert_eq!(first.as_slice(), &content[..1024]);
    let second = file
        .read_range(request(1), 1024, NonZeroU32::new(1024).unwrap())
        .await
        .unwrap();
    assert_eq!(second.as_slice(), &content[1024..2048]);
    let later = file
        .read_range(request(1), 50_000, NonZeroU32::new(4096).unwrap())
        .await
        .unwrap();
    assert_eq!(later.as_slice(), &content[50_000..54_096]);
    assert!(
        file.read_range(request(1), 100_000, NonZeroU32::new(1024).unwrap())
            .await
            .unwrap()
            .is_empty()
    );
    let last = file
        .read_range(request(1), 99_999, NonZeroU32::new(MAX_READ_BYTES).unwrap())
        .await
        .unwrap();
    assert_eq!(last.as_slice(), &content[99_999..]);
    drop(file);

    let commands = server.commands();
    assert!(commands.iter().any(|command| command.starts_with(b"PASV")));
    assert!(
        commands
            .iter()
            .any(|command| command.starts_with(b"REST 50000"))
    );
    assert!(
        commands
            .iter()
            .any(|command| command.starts_with(b"RETR dir/file.bin"))
    );
    assert!(!commands.iter().any(|command| command.starts_with(b"AUTH")));
}

#[tokio::test]
async fn explicit_tls_failure_never_sends_credentials_or_falls_back() {
    for (mode, expected) in [
        (Tls::Reject, Error::Unsupported),
        (Tls::AcceptThenClose, Error::Unavailable),
    ] {
        let server = Server::start(Config::new().tls(mode)).await;
        let shutdown = CancellationToken::new();
        let files = provider(&server, FtpOptions::default(), &shutdown);
        let error = match files.open_read(request(1), &path("file")).await {
            Err(error) => error,
            Ok(_) => panic!("a plaintext fallback must not succeed"),
        };
        assert_eq!(error, expected);
        server.wait_for_command(b"AUTH TLS").await;
        let commands = server.commands();
        assert!(
            !commands
                .iter()
                .any(|command| command.starts_with(b"USER ") || command.starts_with(b"PASS "))
        );
    }
}

#[tokio::test]
async fn directory_pages_are_bounded_and_skip_fake_entries() {
    let mut listing = vec![b"type=cdir; .".to_vec(), b"type=pdir; ..".to_vec()];
    for index in 0..130 {
        listing.push(format!("type=file;size={index}; file-{index:03}").into_bytes());
    }
    let server = Server::start(Config::new().listing(listing)).await;
    let shutdown = CancellationToken::new();
    let files = provider(&server, FtpOptions::plaintext(), &shutdown);
    let mut directory = files
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();

    let page = directory.next_page(request(1)).await.unwrap();
    assert_eq!(page.entries.len(), 128);
    assert!(page.has_more);
    assert_eq!(page.entries[0].name.as_os_str(), OsStr::new("file-000"));
    assert_eq!(page.entries[0].size, Some(0));

    let page = directory.next_page(request(1)).await.unwrap();
    assert_eq!(page.entries.len(), 2);
    assert!(!page.has_more);
    assert_eq!(page.entries[0].name.as_os_str(), OsStr::new("file-128"));
    assert_eq!(page.entries[1].name.as_os_str(), OsStr::new("file-129"));
}

#[tokio::test]
async fn oversized_listing_lines_are_rejected() {
    let server = Server::start(Config::new().listing(vec![vec![b'x'; 20 * 1024]])).await;
    let shutdown = CancellationToken::new();
    let files = provider(&server, FtpOptions::plaintext(), &shutdown);
    let mut directory = files
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();
    assert_eq!(
        directory.next_page(request(1)).await.err(),
        Some(Error::ResourceExhausted)
    );
}

#[tokio::test]
async fn invalid_paths_do_not_open_a_connection() {
    let server = Server::start(Config::new().file("file", b"content")).await;
    let shutdown = CancellationToken::new();
    let files = provider(&server, FtpOptions::plaintext(), &shutdown);
    let invalid = FilePath::default().join(FileName::new("bad\r\nDELE file").unwrap());
    let error = match files.open_read(request(1), &invalid).await {
        Err(error) => error,
        Ok(_) => panic!("line breaks must not reach the control channel"),
    };
    assert_eq!(error, Error::InvalidInput);
    sleep(Duration::from_millis(50)).await;
    assert!(server.commands().is_empty());
}

#[tokio::test]
async fn owner_and_cancellation_are_enforced_before_any_transfer() {
    let server = Server::start(Config::new().file("file", b"content")).await;
    let shutdown = CancellationToken::new();
    let files = provider(&server, FtpOptions::plaintext(), &shutdown);
    assert_eq!(
        files.open_read(request(2), &path("file")).await.err(),
        Some(Error::NotFound)
    );

    let cancelled = AtomicBool::new(true);
    let check = || cancelled.load(Ordering::Relaxed);
    let context = RequestContext::new(owner(1), Instant::now() + Duration::from_secs(5), &check);
    assert_eq!(
        files.open_read(context, &path("file")).await.err(),
        Some(Error::Cancelled)
    );

    shutdown.cancel();
    assert_eq!(
        files.open_read(request(1), &path("file")).await.err(),
        Some(Error::Cancelled)
    );
}

#[tokio::test]
async fn an_active_read_stops_when_the_provider_is_cancelled() {
    let content: Vec<u8> = (0..100_000).map(|index| (index % 251) as u8).collect();
    let server = Server::start(Config::new().file("slow", &content).stall()).await;
    let shutdown = CancellationToken::new();
    let files = Arc::new(provider(&server, FtpOptions::plaintext(), &shutdown));
    let worker = {
        let files = Arc::clone(&files);
        tokio::spawn(async move {
            let mut file = files.open_read(request(1), &path("slow")).await?;
            file.read_range(request(1), 0, NonZeroU32::new(MAX_READ_BYTES).unwrap())
                .await
        })
    };
    server.wait_for_command(b"RETR").await;
    sleep(Duration::from_millis(50)).await;
    shutdown.cancel();
    let result = timeout(Duration::from_secs(2), worker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.err(), Some(Error::Cancelled));
}

static LOGS: Logs = Logs {
    messages: StdMutex::new(Vec::new()),
};
static LOG_INIT: Once = Once::new();

struct Logs {
    messages: StdMutex<Vec<String>>,
}

impl log::Log for Logs {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        self.messages
            .lock()
            .unwrap()
            .push(record.args().to_string());
    }

    fn flush(&self) {}
}

fn install_logs() {
    LOG_INIT.call_once(|| {
        let _ = log::set_logger(&LOGS);
        log::set_max_level(log::LevelFilter::Trace);
    });
}

#[tokio::test]
async fn credentials_and_remote_text_stay_out_of_logs() {
    install_logs();
    let server = Server::start(Config::new().file("file", b"content")).await;
    let shutdown = CancellationToken::new();
    let files = provider(&server, FtpOptions::plaintext(), &shutdown);
    let mut file = files.open_read(request(1), &path("file")).await.unwrap();
    assert_eq!(
        file.read_range(request(1), 0, NonZeroU32::new(64).unwrap())
            .await
            .unwrap()
            .as_slice(),
        b"content".as_slice()
    );
    assert_eq!(
        files.open_read(request(1), &path("missing")).await.err(),
        Some(Error::NotFound)
    );
    sleep(Duration::from_millis(50)).await;
    let messages = LOGS.messages.lock().unwrap().join("\n");
    assert!(!messages.contains(PASSWORD));
    assert!(!messages.contains("fixture-greeting-that-must-not-be-logged"));
    assert!(!messages.contains("fixture-remote-message-that-must-not-be-logged"));
}

#[tokio::test]
#[ignore = "requires a running ProFTPD fixture and TERMERA_FTP_* variables"]
async fn explicit_tls_interoperates_with_proftpd() {
    let address = std::env::var("TERMERA_FTP_FIXTURE").unwrap();
    let user = std::env::var("TERMERA_FTP_USER").unwrap();
    let password = std::env::var("TERMERA_FTP_PASSWORD").unwrap();
    let root_certificate = std::env::var_os("TERMERA_FTP_ROOT_CERT").unwrap();
    let (host, port) = address.rsplit_once(':').unwrap();
    let port = NonZeroU16::new(port.parse().unwrap()).unwrap();
    let certificate = std::fs::read(root_certificate).unwrap();
    let reference = SecretRef::new(1).unwrap();
    let shutdown = CancellationToken::new();
    let credentials = Arc::new(TestCredentials {
        owner: owner(1),
        reference,
        password: password.into_bytes(),
    });
    let provider = |options| {
        FtpFiles::new(
            credentials.clone(),
            owner(1),
            FtpEndpoint::new(host, port).unwrap(),
            FtpAccount::new(user.clone(), reference).unwrap(),
            options,
            &shutdown,
        )
        .unwrap()
    };
    let untrusted = provider(FtpOptions::default());
    assert_eq!(
        untrusted
            .open_read(request(1), &path("hello.txt"))
            .await
            .err(),
        Some(Error::Unavailable)
    );

    let files = provider(
        FtpOptions::explicit_tls().with_tls(FtpTls::with_der_roots([certificate]).unwrap()),
    );

    let mut file = files
        .open_read(request(1), &path("hello.txt"))
        .await
        .unwrap();
    let mut content = Vec::new();
    loop {
        let chunk = file
            .read_range(
                request(1),
                content.len() as u64,
                NonZeroU32::new(MAX_READ_BYTES).unwrap(),
            )
            .await
            .unwrap();
        if chunk.is_empty() {
            break;
        }
        content.extend_from_slice(&chunk);
    }
    assert_eq!(content.as_slice(), b"hello from ProFTPD\n");

    let mut directory = files
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();
    let page = directory.next_page(request(1)).await.unwrap();
    assert!(
        page.entries
            .iter()
            .any(|entry| entry.name.as_os_str() == OsStr::new("hello.txt"))
    );
}
