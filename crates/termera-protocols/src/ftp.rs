// SPDX-License-Identifier: GPL-3.0-only

//! Read-only FTP and explicit FTPS access for one account.
//!
//! Explicit TLS is the default. Plain FTP requires an explicit
//! [`FtpSecurity::Plaintext`] option and never results from a TLS failure.

mod control;
mod mlsd;
mod util;

pub use control::FtpTls;

use std::{
    collections::VecDeque,
    ffi::OsStr,
    net::IpAddr,
    num::{NonZeroU16, NonZeroU32},
    sync::Arc,
    time::Instant,
};

use termera_domain::{
    CapabilityFuture, Error, Owner, RequestContext, SecretRef,
    files::{
        DirectoryPage, DirectoryReader, FileEntry, FilePath, FileProvider, FileReader,
        MAX_READ_BYTES,
    },
};
use termera_security::{SecretBytes, SecretStore};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
};
use tokio_util::sync::{CancellationToken, DropGuard};

use self::{
    control::{Control, DataStream, close_data},
    util::{IO_TIMEOUT, bounded, check_owner, within},
};

const MAX_CONNECTIONS: usize = 8;
const CREDENTIAL_WORKERS: usize = 8;
const MAX_REMOTE_PATH: usize = 4096;
const MAX_CREDENTIAL_BYTES: usize = 4096;
const DIRECTORY_BUFFER: usize = 8 * 1024;
const MAX_DIRECTORY_LINES: usize = 1024 * 1024;

/// A validated FTP host and port. The host is normalized like an SSH endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FtpEndpoint {
    host: String,
    port: NonZeroU16,
}

impl FtpEndpoint {
    pub fn new(host: &str, port: NonZeroU16) -> Result<Self, Error> {
        if host.len() > 253 || !valid_host(host) {
            return Err(Error::InvalidInput);
        }
        let host = host
            .parse::<IpAddr>()
            .map_or_else(|_| host.to_ascii_lowercase(), |address| address.to_string());
        Ok(Self { host, port })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub const fn port(&self) -> u16 {
        self.port.get()
    }
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        && !host.contains(['@', '/', '?', '#', '\\'])
        && (!host.contains(':') || host.parse::<std::net::Ipv6Addr>().is_ok())
}

/// The FTP account. The password is resolved from the owner-scoped secret store
/// only after the control channel is protected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FtpAccount {
    username: String,
    credential: SecretRef,
}

impl FtpAccount {
    pub fn new(username: impl Into<String>, credential: SecretRef) -> Result<Self, Error> {
        let username = username.into();
        if username.is_empty()
            || username.len() > 256
            || username
                .bytes()
                .any(|byte| matches!(byte, 0 | b'\r' | b'\n'))
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            username,
            credential,
        })
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub const fn credential(&self) -> SecretRef {
        self.credential
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FtpSecurity {
    /// `AUTH TLS`, then `PBSZ 0` and `PROT P`, before any credential is sent.
    ExplicitTls,
    /// Clear-text FTP. Use only when the caller explicitly accepts that the
    /// password and file contents are unencrypted.
    Plaintext,
}

/// Transport settings. The default is explicit FTPS with verified certificates.
#[derive(Clone, Debug)]
pub struct FtpOptions {
    security: FtpSecurity,
    tls: FtpTls,
}

impl FtpOptions {
    pub fn explicit_tls() -> Self {
        Self {
            security: FtpSecurity::ExplicitTls,
            tls: FtpTls::webpki(),
        }
    }

    /// Select clear-text FTP explicitly. This never happens as a fallback from
    /// a failed TLS handshake.
    pub fn plaintext() -> Self {
        Self {
            security: FtpSecurity::Plaintext,
            tls: FtpTls::webpki(),
        }
    }

    /// Replace the trust anchors used for the control and data channels.
    pub fn with_tls(mut self, tls: FtpTls) -> Self {
        self.tls = tls;
        self
    }

    pub const fn security(&self) -> FtpSecurity {
        self.security
    }
}

impl Default for FtpOptions {
    fn default() -> Self {
        Self::explicit_tls()
    }
}

/// Read-only file access for one FTP account.
pub struct FtpFiles {
    context: Arc<Context>,
}

impl FtpFiles {
    pub fn new(
        credentials: Arc<dyn SecretStore>,
        owner: Owner,
        endpoint: FtpEndpoint,
        account: FtpAccount,
        options: FtpOptions,
        shutdown: &CancellationToken,
    ) -> Result<Self, Error> {
        Ok(Self {
            context: Arc::new(Context {
                credentials,
                owner,
                endpoint,
                account,
                options,
                lifetime: shutdown.child_token(),
                slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
                credential_slots: Arc::new(Semaphore::new(CREDENTIAL_WORKERS)),
            }),
        })
    }

    /// Open one regular file for bounded range reads.
    pub async fn open_read(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<FtpFile, Error> {
        let context = Arc::clone(&self.context);
        context.open_file(request, path).await
    }
}

impl Drop for FtpFiles {
    fn drop(&mut self) {
        self.context.lifetime.cancel();
    }
}

struct Context {
    credentials: Arc<dyn SecretStore>,
    owner: Owner,
    endpoint: FtpEndpoint,
    account: FtpAccount,
    options: FtpOptions,
    lifetime: CancellationToken,
    slots: Arc<Semaphore>,
    credential_slots: Arc<Semaphore>,
}

impl Context {
    async fn open_file(
        self: &Arc<Self>,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<FtpFile, Error> {
        check_owner(self.owner, request)?;
        if path.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        let path = remote_path(path)?;
        let mut peer = self.connect(request).await?;
        let stop = peer.stop.clone();
        let size = within(&stop, request, async {
            peer.control.size(&path, &stop).await
        })
        .await?;
        let peer = if size == Some(0) { None } else { Some(peer) };
        Ok(FtpFile {
            context: Arc::clone(self),
            path,
            size,
            stream: None,
            peer,
            offset: 0,
            eof: size == Some(0),
        })
    }

    async fn connect(self: &Arc<Self>, request: RequestContext<'_>) -> Result<Peer, Error> {
        check_owner(self.owner, request)?;
        let stop = self.lifetime.child_token();
        let guard = stop.clone().drop_guard();
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let control = within(&stop, request, async {
            let mut control = Control::open(
                &self.endpoint,
                self.options.security,
                &self.options.tls,
                &stop,
            )
            .await?;
            // Credentials are only read after AUTH TLS/PBSZ/PROT P succeeded.
            let password = self.read_password(&stop, request).await?;
            if !valid_credential(password.as_bytes()) {
                return Err(Error::AuthenticationFailed);
            }
            control
                .login(self.account.username.as_bytes(), password.as_bytes(), &stop)
                .await?;
            control.binary(&stop).await?;
            Ok(control)
        })
        .await?;
        Ok(Peer {
            control,
            stop,
            _guard: guard,
            _permit: permit,
        })
    }

    async fn read_password(
        &self,
        stop: &CancellationToken,
        request: RequestContext<'_>,
    ) -> Result<SecretBytes, Error> {
        request.check()?;
        let slot = self
            .credential_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let credentials = Arc::clone(&self.credentials);
        let owner = self.owner;
        let reference = self.account.credential();
        let work = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            credentials.read(owner, reference)
        });
        tokio::select! {
            biased;
            _ = stop.cancelled() => Err(Error::Cancelled),
            result = work => result.map_err(|_| Error::Internal)?,
        }
    }
}

struct Peer {
    control: Control,
    stop: CancellationToken,
    _guard: DropGuard,
    _permit: OwnedSemaphorePermit,
}

/// An open regular file. Reads are served from one `RETR` stream while the
/// caller keeps requesting the next offset; a different offset reconnects and
/// uses `REST`.
pub struct FtpFile {
    context: Arc<Context>,
    path: Vec<u8>,
    size: Option<u64>,
    stream: Option<DataStream>,
    peer: Option<Peer>,
    offset: u64,
    eof: bool,
}

impl FileReader for FtpFile {
    fn size(&self) -> Option<u64> {
        self.size
    }

    fn read_range<'a>(
        &'a mut self,
        request: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let context = Arc::clone(&self.context);
            check_owner(context.owner, request)?;
            if context.lifetime.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if limit.get() > MAX_READ_BYTES {
                return Err(Error::InvalidInput);
            }
            if self.size.is_some_and(|size| offset >= size) {
                return Ok(Vec::new());
            }
            if self.eof && self.stream.is_none() && offset >= self.offset {
                return Ok(Vec::new());
            }
            if self.stream.is_some() && self.offset != offset {
                // A live transfer cannot be resumed at another offset safely.
                self.stream = None;
                self.peer = None;
            }
            if self.peer.is_none() {
                self.peer = Some(context.connect(request).await?);
                self.stream = None;
                self.eof = false;
            }
            if self.stream.is_none() {
                let mut peer = self.peer.take().ok_or(Error::Unavailable)?;
                let stop = peer.stop.clone();
                let started = within(&stop, request, async {
                    peer.control.retr(&self.path, offset, &stop).await
                })
                .await;
                match started {
                    Ok(Some(stream)) => {
                        self.stream = Some(stream);
                        self.offset = offset;
                        self.eof = false;
                        self.peer = Some(peer);
                    }
                    Ok(None) => {
                        if self.size.is_some() {
                            return Err(Error::SourceChanged);
                        }
                        self.offset = offset;
                        self.eof = true;
                        return Ok(Vec::new());
                    }
                    Err(error) => return Err(error),
                }
            }

            let mut peer = self.peer.take().ok_or(Error::Unavailable)?;
            let mut stream = self.stream.take().ok_or(Error::Unavailable)?;
            let mut want = u64::from(limit.get());
            if let Some(size) = self.size {
                want = want.min(size - offset);
            }
            let want = want as usize;
            let mut output = Vec::with_capacity(want.min(16 * 1024));
            let mut buffer = [0u8; 16 * 1024];
            let mut eof = false;
            while output.len() < want {
                let chunk = (want - output.len()).min(buffer.len());
                let read =
                    read_data(request, &peer.stop, &mut stream, &mut buffer[..chunk]).await?;
                if read == 0 {
                    eof = true;
                    break;
                }
                output.extend_from_slice(&buffer[..read]);
                self.offset = self
                    .offset
                    .checked_add(read as u64)
                    .ok_or(Error::Unavailable)?;
            }
            if self.size == Some(self.offset) {
                if read_data(request, &peer.stop, &mut stream, &mut buffer[..1]).await? != 0 {
                    return Err(Error::SourceChanged);
                }
                eof = true;
            }
            if eof {
                let stop = peer.stop.clone();
                within(&stop, request, close_data(&mut peer.control, stream, &stop)).await?;
                if self.size.is_some_and(|size| self.offset != size) {
                    return Err(Error::SourceChanged);
                }
                self.eof = true;
            } else {
                self.stream = Some(stream);
                self.peer = Some(peer);
            }
            Ok(output)
        })
    }
}

async fn read_data(
    request: RequestContext<'_>,
    stop: &CancellationToken,
    stream: &mut DataStream,
    buffer: &mut [u8],
) -> Result<usize, Error> {
    request.check()?;
    let budget = request.deadline().saturating_duration_since(Instant::now());
    let bytes = bounded(stop, budget.min(IO_TIMEOUT), async {
        stream.read(buffer).await.map_err(|_| Error::Unavailable)
    })
    .await?;
    request.check()?;
    Ok(bytes)
}

impl FileProvider for FtpFiles {
    fn open_directory<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
    ) -> CapabilityFuture<'a, Box<dyn DirectoryReader>> {
        Box::pin(async move {
            check_owner(self.context.owner, request)?;
            let path = remote_path(path)?;
            let mut peer = self.context.connect(request).await?;
            let stop = peer.stop.clone();
            let stream = within(&stop, request, async {
                peer.control.mlsd(&path, &stop).await
            })
            .await?;
            let (stream, eof) = match stream {
                Some(stream) => (
                    Some(BufReader::with_capacity(DIRECTORY_BUFFER, stream)),
                    false,
                ),
                None => (None, true),
            };
            Ok(Box::new(FtpDirectory {
                owner: self.context.owner,
                stop: self.context.lifetime.child_token(),
                state: Mutex::new(DirectoryState {
                    stream,
                    peer: (!eof).then_some(peer),
                    pending: VecDeque::new(),
                    line: Vec::new(),
                    eof,
                    bytes: 0,
                    lines: 0,
                    entries: 0,
                    error: None,
                }),
            }) as Box<dyn DirectoryReader>)
        })
    }

    fn read_range<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            check_owner(self.context.owner, request)?;
            if limit.get() > MAX_READ_BYTES {
                return Err(Error::InvalidInput);
            }
            let mut file = self.open_read(request, path).await?;
            file.read_range(request, offset, limit).await
        })
    }
}

struct DirectoryState {
    stream: Option<BufReader<DataStream>>,
    peer: Option<Peer>,
    pending: VecDeque<FileEntry>,
    line: Vec<u8>,
    eof: bool,
    bytes: usize,
    lines: usize,
    entries: usize,
    error: Option<Error>,
}

struct FtpDirectory {
    owner: Owner,
    stop: CancellationToken,
    state: Mutex<DirectoryState>,
}

impl DirectoryReader for FtpDirectory {
    fn next_page<'a>(
        &'a mut self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, DirectoryPage> {
        Box::pin(async move {
            check_owner(self.owner, request)?;
            if self.stop.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let state = self.state.get_mut();
            if let Some(error) = state.error {
                return Err(error);
            }
            if state.eof && state.pending.is_empty() {
                return Ok(DirectoryPage {
                    entries: Vec::new(),
                    has_more: false,
                });
            }
            let stop = self.stop.clone();
            let filled = within(&stop, request, async {
                let mut read_lines = 0;
                while state.pending.len() < mlsd::PAGE_ENTRIES && !state.eof {
                    request.check()?;
                    if read_lines >= mlsd::MAX_LINES_PER_PAGE {
                        break;
                    }
                    read_lines += 1;
                    let line = next_directory_line(state, &stop).await?;
                    match line {
                        None => {
                            finish_directory(state, request).await?;
                        }
                        Some(line) => {
                            state.lines = state.lines.saturating_add(1);
                            if state.lines > MAX_DIRECTORY_LINES {
                                return Err(Error::ResourceExhausted);
                            }
                            state.bytes = state.bytes.saturating_add(line.len());
                            if state.bytes > mlsd::MAX_DIRECTORY_BYTES {
                                return Err(Error::ResourceExhausted);
                            }
                            if let Some(entry) = mlsd::parse(&line)? {
                                state.entries = state.entries.saturating_add(1);
                                if state.entries > mlsd::MAX_DIRECTORY_ENTRIES {
                                    return Err(Error::ResourceExhausted);
                                }
                                state.pending.push_back(entry);
                            }
                        }
                    }
                }
                Ok(())
            })
            .await;
            if let Err(error) = filled {
                state.stream = None;
                state.peer = None;
                state.pending.clear();
                state.eof = true;
                state.error = Some(error);
                return Err(error);
            }
            let size = state.pending.len().min(mlsd::PAGE_ENTRIES);
            let entries = state.pending.drain(..size).collect();
            let has_more = !state.eof || !state.pending.is_empty();
            Ok(DirectoryPage { entries, has_more })
        })
    }
}

async fn next_directory_line(
    state: &mut DirectoryState,
    stop: &CancellationToken,
) -> Result<Option<Vec<u8>>, Error> {
    let stream = state.stream.as_mut().ok_or(Error::Internal)?;
    let limit = (mlsd::MAX_LINE_BYTES + 2 - state.line.len()) as u64;
    let read = bounded(stop, IO_TIMEOUT, async {
        (&mut *stream)
            .take(limit)
            .read_until(b'\n', &mut state.line)
            .await
            .map_err(|_| Error::Unavailable)
    })
    .await?;
    if read == 0 && state.line.is_empty() {
        return Ok(None);
    }
    let mut line = std::mem::take(&mut state.line);
    if !line.ends_with(b"\n") {
        return Err(Error::ResourceExhausted);
    }
    line.pop();
    if line.ends_with(b"\r") {
        line.pop();
    }
    if line.len() > mlsd::MAX_LINE_BYTES {
        return Err(Error::ResourceExhausted);
    }
    Ok(Some(line))
}

async fn finish_directory(
    state: &mut DirectoryState,
    request: RequestContext<'_>,
) -> Result<(), Error> {
    if let Some(stream) = state.stream.take() {
        let data = stream.into_inner();
        let mut peer = state.peer.take().ok_or(Error::Internal)?;
        let stop = peer.stop.clone();
        state.error = Some(Error::Unavailable);
        within(&stop, request, close_data(&mut peer.control, data, &stop)).await?;
        state.error = None;
    }
    state.eof = true;
    Ok(())
}

fn remote_path(path: &FilePath) -> Result<Vec<u8>, Error> {
    let mut result = Vec::new();
    for name in path.components() {
        let bytes = os_bytes(name.as_os_str())?;
        if bytes.is_empty()
            || (bytes.len() == 1 && bytes[0] == b'.')
            || (bytes.len() == 2 && bytes[0] == b'.' && bytes[1] == b'.')
            || bytes
                .iter()
                .any(|byte| matches!(byte, 0 | b'\r' | b'\n' | b'/' | b'\\' | 0xff))
        {
            return Err(Error::InvalidInput);
        }
        let separator = usize::from(!result.is_empty());
        if result.len() + separator + bytes.len() > MAX_REMOTE_PATH {
            return Err(Error::InvalidInput);
        }
        if separator != 0 {
            result.push(b'/');
        }
        result.extend_from_slice(bytes);
    }
    Ok(result)
}

fn os_bytes(name: &OsStr) -> Result<&[u8], Error> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(name.as_bytes())
    }
    #[cfg(not(unix))]
    {
        name.to_str().map(str::as_bytes).ok_or(Error::InvalidInput)
    }
}

fn valid_credential(password: &[u8]) -> bool {
    !password.is_empty()
        && password.len() <= MAX_CREDENTIAL_BYTES
        && !password
            .iter()
            .any(|byte| matches!(byte, 0 | b'\r' | b'\n' | 0xff))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use termera_domain::{TenantId, UserId, files::FileName};

    use super::*;

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    fn name(value: impl Into<OsString>) -> FileName {
        FileName::new(value).unwrap()
    }

    #[test]
    fn endpoints_normalize_hosts_and_reject_unsafe_text() {
        let port = NonZeroU16::new(21).unwrap();
        assert_eq!(
            FtpEndpoint::new("Example.TEST", port).unwrap().host(),
            "example.test"
        );
        assert_eq!(
            FtpEndpoint::new("2001:0db8::1", port).unwrap().host(),
            "2001:db8::1"
        );
        for host in ["", "host name", "user@host", "host:21", "host\nother"] {
            assert_eq!(FtpEndpoint::new(host, port), Err(Error::InvalidInput));
        }
    }

    #[test]
    fn remote_paths_reject_separators_controls_and_dot_components() {
        let file = FilePath::default().join(name("数据.md"));
        assert_eq!(remote_path(&file).unwrap().as_slice(), "数据.md".as_bytes());

        for value in ["line\nbreak", "line\rbreak"] {
            let file = FilePath::default().join(name(value));
            assert_eq!(remote_path(&file), Err(Error::InvalidInput), "{value:?}");
        }
        #[cfg(unix)]
        assert_eq!(
            remote_path(&FilePath::default().join(name("a\\b"))),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn credentials_are_single_bounded_command_arguments() {
        assert!(valid_credential(b"correct horse battery staple"));
        for password in [b"".as_slice(), b"line\nbreak", b"line\rbreak", b"nul\0"] {
            assert!(!valid_credential(password));
        }
        assert!(!valid_credential(&[b'x'; MAX_CREDENTIAL_BYTES + 1]));
    }

    #[test]
    fn account_usernames_are_validated_before_use() {
        let reference = SecretRef::new(1).unwrap();
        assert!(FtpAccount::new("user", reference).is_ok());
        for username in ["", "bad\nuser", "bad\ruser", "bad\0user"] {
            assert_eq!(
                FtpAccount::new(username, reference),
                Err(Error::InvalidInput),
                "{username:?}"
            );
        }
    }

    #[test]
    fn owner_mismatch_is_not_found() {
        let request = RequestContext::new(
            owner(2),
            std::time::Instant::now() + std::time::Duration::from_secs(5),
            &|| false,
        );
        assert_eq!(check_owner(owner(1), request), Err(Error::NotFound));
    }
}
