// SPDX-License-Identifier: GPL-3.0-only

//! Read-only access to one authenticated, encrypted SMB share over TCP.

mod directory;
mod transport;

use std::{
    future::Future,
    io::ErrorKind,
    net::IpAddr,
    num::{NonZeroU16, NonZeroU32},
    sync::Arc,
    time::{Duration, Instant},
};

use futures_util::{Stream, StreamExt};
use smb::{
    Connection, ConnectionConfig, CreateOptions, Dialect, Directory, FileAccessMask,
    FileBasicInformation, FileCreateArgs, GetLen, Guid, ReadAt, Resource, ShareType, Status, Tree,
    UncPath,
    connection::{AuthMethodsConfig, EncryptionMode},
};
use sspi::{AuthIdentity, Username};
use termera_domain::{
    CapabilityFuture, Error, Owner, RequestContext, SecretRef,
    files::{
        DirectoryPage, DirectoryReader, FileEntry, FileKind, FileName, FilePath, FileProvider,
        MAX_READ_BYTES,
    },
};
use termera_security::{SecretBytes, SecretStore};
use tokio::{
    net::TcpStream,
    sync::{Semaphore, mpsc, oneshot},
};
use tokio_util::sync::{CancellationToken, DropGuard};

use self::{
    directory::BoundedDirectoryInformation,
    transport::{BoundedTcp, FrameLimit, SMB_ENVELOPE_BYTES},
};

const OPERATION_LIMIT: Duration = Duration::from_secs(10);
const MAX_OPERATIONS: usize = 8;
const PAGE_ENTRIES: usize = 128;
const DIRECTORY_BUFFER: u32 = 8 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const MAX_PASSWORD_BYTES: usize = 4096;

/// A validated DNS name or IP address and a nonzero direct TCP port.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SmbEndpoint {
    host: String,
    port: NonZeroU16,
}

impl SmbEndpoint {
    pub fn new(host: &str, port: NonZeroU16) -> Result<Self, Error> {
        let host = if let Ok(address) = host.parse::<IpAddr>() {
            address.to_string()
        } else {
            let mut labels = host.strip_suffix('.').unwrap_or(host).split('.');
            if host.len() > 253
                || !labels.all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && label
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                })
            {
                return Err(Error::InvalidInput);
            }
            host.to_ascii_lowercase()
        };
        Ok(Self { host, port })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub const fn port(&self) -> u16 {
        self.port.get()
    }
}

/// The single disk share bound to a provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SmbShare(String);

impl SmbShare {
    pub fn new(name: impl Into<String>) -> Result<Self, Error> {
        let name = name.into();
        if !valid_component(&name, 80)
            || name.contains(['[', ']', '+', '=', ';', ','])
            || name.eq_ignore_ascii_case(UncPath::SMB_IPC_SHARE)
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self(name))
    }

    pub fn name(&self) -> &str {
        &self.0
    }
}

/// A named SMB account and its owner-scoped password reference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SmbAccount {
    username: Username,
    credential: SecretRef,
}

impl SmbAccount {
    pub fn new(username: impl Into<String>, credential: SecretRef) -> Result<Self, Error> {
        let username = username.into();
        if username.len() > 256 || username.chars().any(char::is_control) {
            return Err(Error::InvalidInput);
        }
        let username = Username::parse(&username).map_err(|_| Error::InvalidInput)?;
        if username.account_name().trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            username,
            credential,
        })
    }

    pub fn username(&self) -> &str {
        self.username.inner()
    }

    pub const fn credential(&self) -> SecretRef {
        self.credential
    }
}

/// SMB transport policy with signed session setup and required SMB3 encryption.
#[derive(Clone, Copy, Debug, Default)]
pub struct SmbOptions;

impl SmbOptions {
    fn connection(self) -> ConnectionConfig {
        ConnectionConfig {
            timeout: Some(OPERATION_LIMIT),
            min_dialect: Some(Dialect::Smb030),
            encryption_mode: EncryptionMode::Required,
            allow_unsigned_guest_access: false,
            compression_enabled: false,
            disable_notifications: true,
            smb2_only_negotiate: true,
            auth_methods: AuthMethodsConfig {
                ntlm: true,
                kerberos: false,
            },
            ..ConnectionConfig::default()
        }
    }
}

/// A read-only provider for one owner and one authenticated SMB share.
pub struct SmbFiles {
    target: Arc<Target>,
    stop: CancellationToken,
    slots: Arc<Semaphore>,
}

impl SmbFiles {
    pub fn new(
        credentials: Arc<dyn SecretStore>,
        owner: Owner,
        endpoint: SmbEndpoint,
        share: SmbShare,
        account: SmbAccount,
        options: SmbOptions,
        shutdown: &CancellationToken,
    ) -> Result<Self, Error> {
        let share = UncPath::new(endpoint.host())
            .and_then(|path| path.with_share(share.name()))
            .map_err(|_| Error::InvalidInput)?;
        Ok(Self {
            target: Arc::new(Target {
                credentials,
                owner,
                endpoint,
                share,
                account,
                config: options.connection(),
                credential_slots: Arc::new(Semaphore::new(MAX_OPERATIONS)),
            }),
            stop: shutdown.child_token(),
            slots: Arc::new(Semaphore::new(MAX_OPERATIONS)),
        })
    }

    fn worker<F>(
        &self,
        work: impl FnOnce(Arc<Target>) -> F + Send + 'static,
    ) -> Result<Operation, Error>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let permit = Arc::clone(&self.slots)
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let stop = self.stop.child_token();
        let guard = stop.clone().drop_guard();
        let cancel = stop.clone();
        let target = Arc::clone(&self.target);
        tokio::spawn(async move {
            let _permit = permit;
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {},
                () = work(target) => {},
            }
        });
        Ok(Operation {
            stop,
            _guard: guard,
        })
    }
}

impl Drop for SmbFiles {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl FileProvider for SmbFiles {
    fn open_directory<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
    ) -> CapabilityFuture<'a, Box<dyn DirectoryReader>> {
        Box::pin(async move {
            check_request(request, self.target.owner, &self.stop)?;
            let path = remote_path(path)?;
            let (opened, opening) = oneshot::channel();
            let (pages, requests) = mpsc::channel(1);
            let operation = self.worker(move |target| async move {
                target.list(&path, opened, requests).await;
            })?;
            wait(request, &operation.stop, opening).await?;
            Ok(Box::new(Listing {
                owner: self.target.owner,
                shutdown: self.stop.clone(),
                operation,
                pages,
                end: None,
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
            check_request(request, self.target.owner, &self.stop)?;
            let path = remote_path(path)?;
            if path.is_empty() || limit.get() > MAX_READ_BYTES {
                return Err(Error::InvalidInput);
            }
            let (reply, reading) = oneshot::channel();
            let operation = self.worker(move |target| async move {
                let _ = reply.send(target.read(&path, offset, limit).await);
            })?;
            wait(request, &operation.stop, reading).await
        })
    }
}

struct Operation {
    stop: CancellationToken,
    _guard: DropGuard,
}

struct Target {
    credentials: Arc<dyn SecretStore>,
    owner: Owner,
    endpoint: SmbEndpoint,
    share: UncPath,
    account: SmbAccount,
    config: ConnectionConfig,
    credential_slots: Arc<Semaphore>,
}

struct Peer {
    _io: DropGuard,
    connection: Connection,
    _session: smb::Session,
    tree: Tree,
    limit: FrameLimit,
}

impl Target {
    async fn connect(&self) -> Result<Peer, Error> {
        let tcp = TcpStream::connect((self.endpoint.host(), self.endpoint.port()))
            .await
            .map_err(io_error)?;
        let stop = CancellationToken::new();
        let io = stop.clone().drop_guard();
        let limit = FrameLimit::new();
        let connection = Connection::from_transport(
            Box::new(BoundedTcp::new(tcp, limit.clone(), stop)),
            self.endpoint.host(),
            Guid::generate(),
            self.config.clone(),
        )
        .await
        .map_err(|error| limit.map_error(error))?;

        let slot = self
            .credential_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let store = Arc::clone(&self.credentials);
        let owner = self.owner;
        let reference = self.account.credential();
        let password = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            store.read(owner, reference)
        })
        .await
        .map_err(|_| Error::Internal)??;
        let identity = AuthIdentity {
            username: self.account.username.clone(),
            password: valid_password(SecretBytes::as_bytes(&password))?
                .to_owned()
                .into(),
        };
        drop(password);
        let session = connection.authenticate(identity).await.map_err(|error| {
            if !limit.exceeded() && matches!(error, smb::Error::InvalidMessage(_)) {
                return Error::AuthenticationFailed;
            }
            limit.map_error(error)
        })?;
        // A direct tree connection has no referral resolution or extra shares.
        let tree = session
            .tree_connect(&self.share)
            .await
            .map_err(|error| limit.map_error(error))?;
        if tree.is_dfs_root().map_err(smb_error)? {
            return Err(Error::Unsupported);
        }
        Ok(Peer {
            _io: io,
            connection,
            _session: session,
            tree,
            limit,
        })
    }

    async fn list(
        &self,
        path: &str,
        opened: oneshot::Sender<Result<(), Error>>,
        mut requests: mpsc::Receiver<PageReply>,
    ) {
        let result = async {
            let peer = self.connect().await?;
            let Resource::Directory(directory) = peer.open(path, true).await? else {
                return Err(Error::InvalidInput);
            };
            let query_size = peer
                .connection
                .conn_info()
                .ok_or(Error::Unavailable)?
                .negotiation
                .max_transact_size
                .min(DIRECTORY_BUFFER);
            if query_size == 0 {
                return Err(Error::Unsupported);
            }
            Ok((peer, Arc::new(directory), query_size))
        }
        .await;
        let (peer, directory, query_size) = match result {
            Ok(value) => value,
            Err(error) => {
                let _ = opened.send(Err(error));
                return;
            }
        };
        if opened.send(Ok(())).is_err() {
            return;
        }
        // QUERY_DIRECTORY adds an eight-byte response header inside the SMB envelope.
        peer.limit.set(SMB_ENVELOPE_BYTES + 8 + query_size as usize);
        let Some(mut reply) = requests.recv().await else {
            return;
        };
        let mut records = match Directory::query_with_options::<BoundedDirectoryInformation>(
            &directory, "*", query_size,
        )
        .await
        {
            Ok(stream) => stream.map(directory_record),
            Err(error) => {
                let _ = reply.send(Err(peer.limit.map_error(error)));
                return;
            }
        };
        let mut lookahead = None;
        loop {
            let result = assemble_page(&mut records, &mut lookahead).await;
            let result = if peer.limit.exceeded() {
                Err(Error::ResourceExhausted)
            } else {
                result
            };
            let more = result.as_ref().is_ok_and(|page| page.has_more);
            if reply.send(result).is_err() || !more {
                break;
            }
            let Some(next) = requests.recv().await else {
                break;
            };
            reply = next;
        }
    }

    async fn read(&self, path: &str, offset: u64, limit: NonZeroU32) -> Result<Vec<u8>, Error> {
        let peer = self.connect().await?;
        let Resource::File(file) = peer.open(path, false).await? else {
            return Err(Error::InvalidInput);
        };
        let max_read = peer
            .connection
            .conn_info()
            .ok_or(Error::Unavailable)?
            .negotiation
            .max_read_size;
        let available = file
            .get_len()
            .await
            .map_err(smb_error)?
            .saturating_sub(offset);
        let count = available.min(u64::from(limit.get().min(max_read))) as usize;
        if count == 0 {
            return if available == 0 {
                Ok(Vec::new())
            } else {
                Err(Error::Unsupported)
            };
        }
        // read_at copies into the supplied slice, so cap the response to the requested payload.
        peer.limit
            .set(SMB_ENVELOPE_BYTES + smb::ReadResponse::STRUCT_SIZE - 1 + count);
        let mut buffer = vec![0; count];
        let read = file
            .read_at(&mut buffer, offset)
            .await
            .map_err(|error| peer.limit.map_error(error))?;
        buffer.truncate(read);
        Ok(buffer)
    }
}

impl Peer {
    async fn open(&self, path: &str, directory: bool) -> Result<Resource, Error> {
        let mut args =
            FileCreateArgs::make_open_existing(FileAccessMask::new().with_generic_read(true));
        args.options = CreateOptions::new()
            .with_directory_file(directory)
            .with_non_directory_file(!directory)
            .with_open_reparse_point(true);
        let resource = self
            .tree
            .create(path, &args)
            .await
            .map_err(|error| self.limit.map_error(error))?;
        let handle = match &resource {
            Resource::Directory(directory) => directory.handle(),
            Resource::File(file) => file.handle(),
            Resource::Pipe(_) => return Err(Error::Unsupported),
        };
        if handle.share_type() != ShareType::Disk {
            return Err(Error::Unsupported);
        }
        let info = handle
            .query_info::<FileBasicInformation>()
            .await
            .map_err(|error| self.limit.map_error(error))?;
        if info.file_attributes.reparse_point() {
            return Err(Error::Unsupported);
        }
        Ok(resource)
    }
}

type PageReply = oneshot::Sender<Result<DirectoryPage, Error>>;

struct Listing {
    owner: Owner,
    shutdown: CancellationToken,
    operation: Operation,
    pages: mpsc::Sender<PageReply>,
    end: Option<Result<(), Error>>,
}

impl DirectoryReader for Listing {
    fn next_page<'a>(
        &'a mut self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, DirectoryPage> {
        Box::pin(async move {
            check_request(request, self.owner, &self.shutdown)?;
            if let Some(end) = self.end {
                end?;
                return Ok(DirectoryPage {
                    entries: Vec::new(),
                    has_more: false,
                });
            }
            check_request(request, self.owner, &self.operation.stop)?;
            let cancel = self.operation.stop.clone().drop_guard();
            let (reply, page) = oneshot::channel();
            self.pages.try_send(reply).map_err(|_| Error::Unavailable)?;
            let result = wait(request, &self.operation.stop, page).await;
            match &result {
                Ok(page) => {
                    let _ = cancel.disarm();
                    if !page.has_more {
                        self.end = Some(Ok(()));
                    }
                }
                Err(error) => self.end = Some(Err(*error)),
            }
            result
        })
    }
}

enum Record {
    Entry(FileEntry),
    Skip,
    End,
}

async fn assemble_page(
    records: &mut (impl Stream<Item = Result<Record, Error>> + Unpin),
    lookahead: &mut Option<Record>,
) -> Result<DirectoryPage, Error> {
    let mut entries = Vec::with_capacity(PAGE_ENTRIES);
    for _ in 0..PAGE_ENTRIES {
        let record = match lookahead.take() {
            Some(record) => Some(record),
            None => records.next().await.transpose()?,
        };
        match record {
            Some(Record::Entry(entry)) => entries.push(entry),
            Some(Record::Skip) => {}
            Some(Record::End) | None => {
                return Ok(DirectoryPage {
                    entries,
                    has_more: false,
                });
            }
        }
    }
    *lookahead = records.next().await.transpose()?;
    Ok(DirectoryPage {
        entries,
        has_more: matches!(lookahead, Some(Record::Entry(_) | Record::Skip)),
    })
}

fn directory_record(result: smb::Result<BoundedDirectoryInformation>) -> Result<Record, Error> {
    let info = match result {
        Ok(info) => info.0,
        Err(error) if status(&error) == Some(Status::U32_NO_MORE_FILES) => return Ok(Record::End),
        Err(error) => return Err(smb_error(error)),
    };
    let Some(name) = String::try_from(info.file_name)
        .ok()
        .filter(|value| valid_component(value, 255))
        .and_then(|value| FileName::new(value).ok())
    else {
        return Ok(Record::Skip);
    };
    let kind = if info.file_attributes.reparse_point() {
        FileKind::Other
    } else if info.file_attributes.directory() {
        FileKind::Directory
    } else {
        FileKind::File
    };
    Ok(Record::Entry(FileEntry {
        name,
        kind,
        size: (kind == FileKind::File).then_some(info.end_of_file),
    }))
}

fn check_request(
    request: RequestContext<'_>,
    owner: Owner,
    stop: &CancellationToken,
) -> Result<(), Error> {
    request.check()?;
    if owner != request.owner() {
        return Err(Error::NotFound);
    }
    if stop.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

async fn wait<T>(
    request: RequestContext<'_>,
    stop: &CancellationToken,
    mut reply: oneshot::Receiver<Result<T, Error>>,
) -> Result<T, Error> {
    let deadline = request.deadline().min(Instant::now() + OPERATION_LIMIT);
    let timer = tokio::time::sleep_until(deadline.into());
    tokio::pin!(timer);
    // RequestContext exposes the caller's cancellation as a predicate without a waker.
    let mut cancelled = tokio::time::interval(Duration::from_millis(50));
    loop {
        request.check()?;
        tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(Error::Cancelled),
            _ = &mut timer => return Err(Error::DeadlineExceeded),
            result = &mut reply => {
                request.check()?;
                return result.map_err(|_| Error::Unavailable)?;
            }
            _ = cancelled.tick() => {},
        }
    }
}

fn valid_component(value: &str, max_utf16: usize) -> bool {
    !value.is_empty()
        && value.encode_utf16().count() <= max_utf16
        && !value.ends_with(['.', ' '])
        && !value.contains(['\\', '/', ':', '?', '*', '"', '<', '>', '|'])
        && !value.chars().any(char::is_control)
}

fn remote_path(path: &FilePath) -> Result<String, Error> {
    let mut joined = String::new();
    for part in path.components() {
        let value = part.as_os_str().to_str().ok_or(Error::InvalidInput)?;
        let separator = usize::from(!joined.is_empty());
        if joined.len() + separator + value.len() > MAX_PATH_BYTES || !valid_component(value, 255) {
            return Err(Error::InvalidInput);
        }
        if separator != 0 {
            joined.push('\\');
        }
        joined.push_str(value);
    }
    Ok(joined)
}

fn valid_password(bytes: &[u8]) -> Result<&str, Error> {
    if bytes.is_empty()
        || bytes.len() > MAX_PASSWORD_BYTES
        || bytes.contains(&0)
        || bytes.starts_with(str::as_bytes(sspi::NTLM_HASH_PREFIX))
    {
        return Err(Error::AuthenticationFailed);
    }
    std::str::from_utf8(bytes).map_err(|_| Error::AuthenticationFailed)
}

fn status(error: &smb::Error) -> Option<u32> {
    match error {
        smb::Error::ReceivedErrorMessage(code, _) | smb::Error::UnexpectedMessageStatus(code) => {
            Some(*code)
        }
        _ => None,
    }
}

fn smb_error(error: smb::Error) -> Error {
    match error {
        smb::Error::IoError(error) => io_error(error),
        smb::Error::MissingPermissions(_) | smb::Error::SignatureVerificationFailed => {
            Error::PermissionDenied
        }
        smb::Error::SspiError(_) => Error::AuthenticationFailed,
        smb::Error::NotFound(_) => Error::NotFound,
        smb::Error::OperationTimeout(..)
        | smb::Error::TransportError(smb::transport::TransportError::Timeout(_)) => {
            Error::DeadlineExceeded
        }
        smb::Error::Cancelled(_) => Error::Cancelled,
        smb::Error::DfsError(_)
        | smb::Error::NegotiationError(_)
        | smb::Error::UnsupportedOperation(_)
        | smb::Error::UnsupportedAuthenticationMechanism(_) => Error::Unsupported,
        smb::Error::BufferTooSmall { .. } => Error::ResourceExhausted,
        _ => match status(&error) {
            Some(
                Status::U32_OBJECT_NAME_NOT_FOUND
                | Status::U32_OBJECT_PATH_NOT_FOUND
                | Status::U32_BAD_NETWORK_NAME,
            ) => Error::NotFound,
            Some(Status::U32_ACCESS_DENIED) => Error::PermissionDenied,
            Some(Status::U32_LOGON_FAILURE | Status::U32_USER_ACCOUNT_LOCKED_OUT) => {
                Error::AuthenticationFailed
            }
            Some(
                Status::U32_INVALID_PARAMETER
                | Status::U32_OBJECT_NAME_INVALID
                | Status::U32_FILE_IS_A_DIRECTORY,
            ) => Error::InvalidInput,
            Some(
                Status::U32_NOT_SUPPORTED
                | Status::U32_NOT_IMPLEMENTED
                | Status::U32_PATH_NOT_COVERED
                | Status::U32_STOPPED_ON_SYMLINK,
            ) => Error::Unsupported,
            Some(
                Status::U32_BUFFER_TOO_SMALL
                | Status::U32_BUFFER_OVERFLOW
                | Status::U32_INFO_LENGTH_MISMATCH,
            ) => Error::ResourceExhausted,
            Some(Status::U32_CANCELLED) => Error::Cancelled,
            Some(Status::U32_IO_TIMEOUT) => Error::DeadlineExceeded,
            _ => Error::Unavailable,
        },
    }
}

fn io_error(error: std::io::Error) -> Error {
    match error.kind() {
        ErrorKind::TimedOut => Error::DeadlineExceeded,
        ErrorKind::PermissionDenied => Error::PermissionDenied,
        _ => Error::Unavailable,
    }
}

#[cfg(test)]
mod tests;
