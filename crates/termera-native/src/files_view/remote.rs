// SPDX-License-Identifier: GPL-3.0-only

//! The remote side of the Files workspace: one saved endpoint of any supported
//! file protocol, mounted as a single provider behind the shared pane, queue and
//! cancellation paths.

use std::{
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::domain::{
    CapabilityFuture, ConnectionProfile, ConnectionTarget, Error, HostKeyStore, Owner,
    RequestContext, SecretRef, SshEndpoint, SshFingerprint,
    files::{DirectoryReader, FilePath, FileProvider, FileReader, MAX_READ_BYTES},
};
use termera_protocols::{
    ftp::{FtpAccount, FtpEndpoint, FtpFiles, FtpOptions},
    s3::{S3Config, S3Credentials, S3Files},
    ssh::{ScpFiles, SftpFiles, SshOptions, SshProvider, inspect_host_key, parse_fingerprint},
    webdav::{WebDavCredentials, WebDavFiles},
};
use termera_security::{MAX_SECRET_BYTES, OsVault, SecretBytes, SecretStore};
use tokio::{sync::watch, time::timeout_at};
use tokio_util::sync::CancellationToken;

use super::{Pane, read_pane};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct State {
    pub keys: Arc<dyn HostKeyStore>,
    pub profile: Option<ConnectionProfile>,
    pub attempt: Option<CancellationToken>,
    pub mounted: Option<Mounted>,
}

pub(super) struct Mounted {
    pub label: String,
    pub provider: Arc<RemoteProvider>,
}

impl Mounted {
    pub fn protocol(&self) -> RemoteProtocol {
        self.provider.protocol()
    }
}

impl State {
    pub fn new(keys: Arc<dyn HostKeyStore>) -> Self {
        Self {
            keys,
            profile: None,
            attempt: None,
            mounted: None,
        }
    }
}

/// The protocol of a mounted remote endpoint. Write support is recorded per
/// provider; the desktop queue only offers an upload when the endpoint can
/// refuse an existing destination, so read-only providers never receive one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RemoteProtocol {
    Sftp,
    Ftp,
    WebDav,
    S3,
}

impl RemoteProtocol {
    /// Whether the provider can refuse an existing destination, which is what
    /// every write action in the Files workspace depends on.
    pub const fn supports_changes(self) -> bool {
        matches!(self, Self::Sftp | Self::WebDav | Self::S3)
    }

    /// Whether the provider can move an entry without replacing a destination.
    /// S3 buckets have no atomic no-overwrite rename.
    pub const fn supports_rename(self) -> bool {
        matches!(self, Self::Sftp | Self::WebDav)
    }

    pub const fn supports_upload(self) -> bool {
        self.supports_changes()
    }

    /// The SCP form is only meaningful for an SSH mount.
    pub const fn supports_scp(self) -> bool {
        matches!(self, Self::Sftp)
    }

    /// The typed secret is a password for most protocols and a key for S3.
    pub const fn secret_label(self) -> &'static str {
        match self {
            Self::S3 => "files-remote-secret-key",
            Self::Sftp | Self::Ftp | Self::WebDav => "files-remote-password",
        }
    }
}

/// One mounted provider. Every variant implements the shared `FileProvider`
/// contract; adapter-specific handles are opened only through `open_read`.
pub(super) enum RemoteProvider {
    Sftp(Arc<SftpFiles>),
    Ftp(FtpFiles),
    WebDav(Arc<WebDavFiles>),
    S3(Arc<S3Files>),
}

impl RemoteProvider {
    pub fn protocol(&self) -> RemoteProtocol {
        match self {
            Self::Sftp(_) => RemoteProtocol::Sftp,
            Self::Ftp(_) => RemoteProtocol::Ftp,
            Self::WebDav(_) => RemoteProtocol::WebDav,
            Self::S3(_) => RemoteProtocol::S3,
        }
    }

    /// The SFTP adapter when this endpoint can resume an upload through its
    /// staged publication path.
    pub fn sftp(&self) -> Option<&Arc<SftpFiles>> {
        match self {
            Self::Sftp(files) => Some(files),
            _ => None,
        }
    }

    /// Whether the endpoint can change entries at all. FTP stays read-only
    /// until a server-specific no-overwrite store exists.
    pub fn supports_changes(&self) -> bool {
        self.protocol().supports_changes()
    }

    pub fn supports_rename(&self) -> bool {
        self.protocol().supports_rename()
    }

    pub fn supports_upload(&self) -> bool {
        self.protocol().supports_upload()
    }

    /// Whether saving over an original file is offered for this endpoint.
    pub fn supports_replace(&self) -> bool {
        self.protocol().supports_changes()
    }

    /// Create one directory. Only a provider with a create-only request takes part.
    pub async fn create_directory(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        match self {
            Self::Sftp(files) => files.create_directory(request, path).await,
            Self::WebDav(files) => files.create_directory(request, path).await,
            Self::S3(files) => files.create_directory(request, path).await,
            Self::Ftp(_) => Err(Error::Unsupported),
        }
    }

    /// Move one entry to a vacant name.
    pub async fn rename_new(
        &self,
        request: RequestContext<'_>,
        source: &FilePath,
        destination: &FilePath,
    ) -> Result<(), Error> {
        match self {
            Self::Sftp(files) => files.rename_new(request, source, destination).await,
            Self::WebDav(files) => files.rename_new(request, source, destination).await,
            // The adapter reports its own limit instead of pretending to move.
            Self::S3(files) => files.rename_new(request, source, destination).await,
            Self::Ftp(_) => Err(Error::Unsupported),
        }
    }

    pub async fn remove_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        match self {
            Self::Sftp(files) => files.remove_file(request, path).await,
            Self::WebDav(files) => files.remove_file(request, path).await,
            Self::S3(files) => files.remove_file(request, path).await,
            Self::Ftp(_) => Err(Error::Unsupported),
        }
    }

    /// Remove one empty directory.
    pub async fn remove_directory(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        match self {
            Self::Sftp(files) => files.remove_directory(request, path).await,
            Self::WebDav(files) => files.remove_directory(request, path).await,
            // A bucket prefix has no empty-collection delete.
            Self::Ftp(_) | Self::S3(_) => Err(Error::Unsupported),
        }
    }

    /// Publish a new file. SFTP uploads go through its staged, resumable path
    /// instead, so this handles the single-request providers.
    pub async fn upload_new_file(
        &self,
        request: RequestContext<'_>,
        destination: &FilePath,
        source: &mut dyn FileReader,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
    ) -> Result<u64, Error> {
        match self {
            Self::WebDav(files) => {
                files
                    .upload_new_file(request, destination, source, cancel, progress)
                    .await
            }
            Self::S3(files) => {
                files
                    .upload_new_file(request, destination, source, cancel, progress)
                    .await
            }
            Self::Sftp(_) | Self::Ftp(_) => Err(Error::Unsupported),
        }
    }

    /// Replace a small original only when the server offers a strong snapshot tag.
    pub async fn replace_small_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
        expected: &[u8],
        replacement: &[u8],
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        match self {
            Self::Sftp(files) => {
                files
                    .replace_small_file(request, path, expected, replacement, cancel)
                    .await
            }
            Self::WebDav(files) => {
                files
                    .replace_small_file(request, path, expected, replacement, cancel)
                    .await
            }
            Self::S3(files) => {
                files
                    .replace_small_file(request, path, expected, replacement, cancel)
                    .await
            }
            Self::Ftp(_) => Err(Error::Unsupported),
        }
    }

    /// Open one regular file. `size` is the listing's byte length when the
    /// protocol cannot report it from an open handle.
    pub async fn open_read(
        self: &Arc<Self>,
        request: RequestContext<'_>,
        path: &FilePath,
        size: Option<u64>,
    ) -> Result<Box<dyn FileReader>, Error> {
        Ok(match self.as_ref() {
            Self::Sftp(files) => Box::new(files.open_read(request, path).await?),
            Self::Ftp(files) => Box::new(files.open_read(request, path).await?),
            Self::WebDav(files) => Box::new(PathReader {
                provider: Arc::clone(files) as Arc<dyn FileProvider>,
                path: path.clone(),
                size,
            }),
            Self::S3(files) => Box::new(PathReader {
                provider: Arc::clone(files) as Arc<dyn FileProvider>,
                path: path.clone(),
                size,
            }),
        })
    }
}

/// WebDAV and S3 read a bounded range by path rather than through an open
/// handle. The wrapper keeps the shared reader contract.
struct PathReader {
    provider: Arc<dyn FileProvider>,
    path: FilePath,
    size: Option<u64>,
}

impl FileReader for PathReader {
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
            let limit =
                NonZeroU32::new(limit.get().min(MAX_READ_BYTES)).ok_or(Error::InvalidInput)?;
            self.provider
                .read_range(request, &self.path, offset, limit)
                .await
        })
    }
}

impl FileProvider for RemoteProvider {
    fn open_directory<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
    ) -> CapabilityFuture<'a, Box<dyn DirectoryReader>> {
        match self {
            Self::Sftp(files) => files.open_directory(request, path),
            Self::Ftp(files) => files.open_directory(request, path),
            Self::WebDav(files) => files.open_directory(request, path),
            Self::S3(files) => files.open_directory(request, path),
        }
    }

    fn read_range<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        match self {
            Self::Sftp(files) => files.read_range(request, path, offset, limit),
            Self::Ftp(files) => files.read_range(request, path, offset, limit),
            Self::WebDav(files) => files.read_range(request, path, offset, limit),
            Self::S3(files) => files.read_range(request, path, offset, limit),
        }
    }
}

/// The file protocol of a saved endpoint, if the Files workspace can mount it.
pub(super) fn protocol_of(target: &ConnectionTarget) -> Option<RemoteProtocol> {
    match target {
        ConnectionTarget::Ssh { .. } => Some(RemoteProtocol::Sftp),
        ConnectionTarget::Ftp { .. } => Some(RemoteProtocol::Ftp),
        ConnectionTarget::WebDav { .. } => Some(RemoteProtocol::WebDav),
        ConnectionTarget::S3 { .. } => Some(RemoteProtocol::S3),
        ConnectionTarget::LocalShell { .. }
        | ConnectionTarget::Vnc { .. }
        | ConnectionTarget::Rdp { .. }
        | ConnectionTarget::Spice { .. }
        | ConnectionTarget::X11 { .. } => None,
    }
}

/// A display label for a saved endpoint: its name and the one address that
/// identifies where the pane will mount.
pub(super) fn label(profile: &ConnectionProfile) -> String {
    let name = profile.name();
    match profile.target() {
        ConnectionTarget::Ssh { host, port, .. } | ConnectionTarget::Ftp { host, port, .. } => {
            if host.contains(':') {
                format!("{name} · [{host}]:{port}")
            } else {
                format!("{name} · {host}:{port}")
            }
        }
        ConnectionTarget::WebDav { url, .. } => {
            let address = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .unwrap_or(url);
            format!("{name} · {address}")
        }
        ConnectionTarget::S3 { bucket, prefix, .. } => {
            let prefix = prefix.trim_matches('/');
            if prefix.is_empty() {
                format!("{name} · {bucket}")
            } else {
                format!("{name} · {bucket}/{prefix}")
            }
        }
        ConnectionTarget::LocalShell { .. }
        | ConnectionTarget::Vnc { .. }
        | ConnectionTarget::Rdp { .. }
        | ConnectionTarget::Spice { .. }
        | ConnectionTarget::X11 { .. } => name.to_owned(),
    }
}

pub(crate) struct Login {
    profile: ConnectionProfile,
    username: String,
    secret: Option<SecretBytes>,
    supplied_pin: Option<SshFingerprint>,
    endpoint: Option<SshEndpoint>,
}

impl Login {
    pub fn new(
        profile: &ConnectionProfile,
        username: &str,
        secret: &str,
        pin: &str,
    ) -> Result<Self, Error> {
        if secret.len() > MAX_SECRET_BYTES || username.trim().len() > 256 || pin.trim().len() > 128
        {
            return Err(Error::InvalidInput);
        }
        let username = username.trim().to_owned();
        let secret = (!secret.is_empty()).then(|| SecretBytes::new(secret.as_bytes().to_vec()));
        let secret = secret.transpose()?;
        let supplied_pin = (!pin.trim().is_empty())
            .then(|| parse_fingerprint(pin.trim()))
            .transpose()?;
        let (profile, endpoint) = match profile.target() {
            ConnectionTarget::Ssh {
                host,
                port,
                username: saved,
            } => {
                if profile.credential().is_some()
                    && secret.is_none()
                    && saved.as_deref().unwrap_or_default() != username
                {
                    return Err(Error::AuthenticationFailed);
                }
                let endpoint = SshEndpoint::new(host, *port)?;
                // Each login carries the typed account name, not the saved one.
                let mut credential = profile.credential();
                if secret.is_some() {
                    credential = Some(SecretRef::new(1)?);
                }
                let profile = ConnectionProfile::new(
                    profile.id(),
                    profile.name().to_owned(),
                    ConnectionTarget::Ssh {
                        host: host.clone(),
                        port: *port,
                        username: Some(username.clone()).filter(|name| !name.is_empty()),
                    },
                    credential,
                )?;
                (profile, Some(endpoint))
            }
            ConnectionTarget::Ftp {
                host,
                port,
                explicit_tls,
                ..
            } => {
                FtpEndpoint::new(host, *port)?;
                FtpAccount::new(username.clone(), SecretRef::new(1)?)?;
                (
                    ConnectionProfile::new(
                        profile.id(),
                        profile.name().to_owned(),
                        ConnectionTarget::Ftp {
                            host: host.clone(),
                            port: *port,
                            username: username.clone(),
                            explicit_tls: *explicit_tls,
                        },
                        None,
                    )?,
                    None,
                )
            }
            ConnectionTarget::WebDav { url, .. } => (
                ConnectionProfile::new(
                    profile.id(),
                    profile.name().to_owned(),
                    ConnectionTarget::WebDav {
                        url: url.clone(),
                        username: username.clone(),
                    },
                    None,
                )?,
                None,
            ),
            ConnectionTarget::S3 {
                endpoint,
                region,
                bucket,
                prefix,
                access_key,
            } => {
                let access_key = if username.is_empty() {
                    access_key.clone()
                } else {
                    username.clone()
                };
                let target = ConnectionTarget::S3 {
                    endpoint: endpoint.clone(),
                    region: region.clone(),
                    bucket: bucket.clone(),
                    prefix: prefix.clone(),
                    access_key: access_key.clone(),
                };
                (
                    ConnectionProfile::new(profile.id(), profile.name().to_owned(), target, None)?,
                    None,
                )
            }
            ConnectionTarget::LocalShell { .. }
            | ConnectionTarget::Vnc { .. }
            | ConnectionTarget::Rdp { .. }
            | ConnectionTarget::Spice { .. }
            | ConnectionTarget::X11 { .. } => {
                return Err(Error::Unsupported);
            }
        };
        Ok(Self {
            profile,
            username,
            secret,
            supplied_pin,
            endpoint,
        })
    }

    pub(super) async fn open(
        mut self,
        owner: Owner,
        keys: Arc<dyn HostKeyStore>,
        shutdown: CancellationToken,
        stop: CancellationToken,
    ) -> Result<(Mounted, Pane), Error> {
        let cancelled = || stop.is_cancelled();
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let request = RequestContext::new(owner, deadline, &cancelled);
        tokio::select! {
            biased;
            _ = stop.cancelled() => Err(Error::Cancelled),
            result = timeout_at(deadline.into(), async {
                let provider = self.connect(owner, keys, &shutdown, &stop, request).await?;
                let label = self.label();
                let pane = read_pane(&provider, request, FilePath::default()).await?;
                Ok((Mounted { label, provider: Arc::new(provider) }, pane))
            }) => result.map_err(|_| Error::DeadlineExceeded)?,
        }
    }

    /// Opens the SCP adapter over the same authorised SSH route. Only an SSH
    /// endpoint can start a legacy SCP transfer.
    pub async fn open_scp(
        mut self,
        owner: Owner,
        keys: Arc<dyn HostKeyStore>,
        shutdown: CancellationToken,
        stop: CancellationToken,
    ) -> Result<ScpFiles, Error> {
        let cancelled = || stop.is_cancelled();
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let request = RequestContext::new(owner, deadline, &cancelled);
        if !matches!(self.profile.target(), ConnectionTarget::Ssh { .. }) {
            return Err(Error::Unsupported);
        }
        let (ssh, profile) = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(Error::Cancelled),
            result = timeout_at(deadline.into(), self.authorize(request, keys, &stop)) => {
                result.map_err(|_| Error::DeadlineExceeded)??
            }
        };
        ScpFiles::new(ssh, owner, profile, SshOptions::default(), &shutdown)
    }

    async fn connect(
        &mut self,
        owner: Owner,
        keys: Arc<dyn HostKeyStore>,
        shutdown: &CancellationToken,
        stop: &CancellationToken,
        request: RequestContext<'_>,
    ) -> Result<RemoteProvider, Error> {
        // The saved target is cloned so that the SSH branch can take the login
        // by mutable reference without overlapping borrows.
        let target = self.profile.target().clone();
        match target {
            ConnectionTarget::Ssh { .. } => {
                let (ssh, profile) = self.authorize(request, keys, stop).await?;
                Ok(RemoteProvider::Sftp(Arc::new(SftpFiles::new(
                    ssh,
                    owner,
                    profile,
                    SshOptions::default(),
                    shutdown,
                )?)))
            }
            ConnectionTarget::Ftp {
                host,
                port,
                explicit_tls,
                ..
            } => {
                let endpoint = FtpEndpoint::new(&host, port)?;
                let account = FtpAccount::new(self.username.clone(), SecretRef::new(1)?)?;
                let options = if explicit_tls {
                    FtpOptions::explicit_tls()
                } else {
                    FtpOptions::plaintext()
                };
                let secret = self.secret.take().ok_or(Error::AuthenticationFailed)?;
                let credentials: Arc<dyn SecretStore> = Arc::new(SessionSecret {
                    owner,
                    reference: SecretRef::new(1)?,
                    secret,
                });
                Ok(RemoteProvider::Ftp(FtpFiles::new(
                    credentials,
                    owner,
                    endpoint,
                    account,
                    options,
                    shutdown,
                )?))
            }
            ConnectionTarget::WebDav { url, .. } => {
                let credentials = match self.secret.take() {
                    Some(secret) => Some(WebDavCredentials::new(self.username.clone(), secret)?),
                    None => None,
                };
                Ok(RemoteProvider::WebDav(Arc::new(WebDavFiles::new(
                    owner,
                    &url,
                    credentials,
                    shutdown,
                )?)))
            }
            ConnectionTarget::S3 {
                endpoint,
                region,
                bucket,
                prefix,
                access_key,
            } => {
                let config = S3Config::new(&endpoint, &region, &bucket, &prefix)?;
                let secret = self.secret.take().ok_or(Error::AuthenticationFailed)?;
                let credentials = S3Credentials::new(
                    owner,
                    SecretBytes::new(access_key.into_bytes())?,
                    secret,
                    None,
                )?;
                Ok(RemoteProvider::S3(Arc::new(S3Files::new(
                    config,
                    credentials,
                    shutdown,
                )?)))
            }
            ConnectionTarget::LocalShell { .. }
            | ConnectionTarget::Vnc { .. }
            | ConnectionTarget::Rdp { .. }
            | ConnectionTarget::Spice { .. }
            | ConnectionTarget::X11 { .. } => Err(Error::Unsupported),
        }
    }

    pub(crate) async fn authorize(
        &mut self,
        request: RequestContext<'_>,
        keys: Arc<dyn HostKeyStore>,
        stop: &CancellationToken,
    ) -> Result<(SshProvider, ConnectionProfile), Error> {
        let endpoint = self.endpoint.as_ref().ok_or(Error::Unsupported)?;
        let verified =
            verify_host(keys.as_ref(), request, endpoint, self.supplied_pin, stop).await?;
        let keys = termera_protocols::ssh::reviewed_host_keys(
            keys,
            request.owner(),
            endpoint.clone(),
            verified,
        );
        let reference = self
            .profile
            .credential()
            .ok_or(Error::AuthenticationFailed)?;
        let credentials: Arc<dyn SecretStore> = match self.secret.take() {
            Some(secret) => Arc::new(SessionSecret {
                owner: request.owner(),
                reference,
                secret,
            }),
            None => Arc::new(
                tokio::task::spawn_blocking(OsVault::open)
                    .await
                    .map_err(|_| Error::Internal)??,
            ),
        };
        Ok((SshProvider::new(keys, credentials), self.profile.clone()))
    }

    pub fn label(&self) -> String {
        label(&self.profile)
    }
}

async fn verify_host(
    keys: &dyn HostKeyStore,
    request: RequestContext<'_>,
    endpoint: &SshEndpoint,
    supplied: Option<SshFingerprint>,
    stop: &CancellationToken,
) -> Result<SshFingerprint, Error> {
    if let Some(saved) = keys.trusted_host_key(request, endpoint).await? {
        return if supplied.is_none_or(|pin| pin == saved) {
            Ok(saved)
        } else {
            Err(Error::SshHostKeyChanged)
        };
    }
    let expected = supplied.ok_or(Error::SshHostUnknown)?;
    if Box::pin(inspect_host_key(endpoint, stop)).await? != expected {
        return Err(Error::SshHostKeyChanged);
    }

    match keys
        .set_trusted_host_key(request, endpoint, None, Some(expected))
        .await
    {
        Err(Error::Conflict)
            if keys.trusted_host_key(request, endpoint).await? == Some(expected) =>
        {
            Ok(expected)
        }
        Err(Error::Conflict) => Err(Error::SshHostKeyChanged),
        result => result.map(|()| expected),
    }
}

/// A one-shot credential store for a secret the user typed for this mount.
struct SessionSecret {
    owner: Owner,
    reference: SecretRef,
    secret: SecretBytes,
}

impl SecretStore for SessionSecret {
    fn read(&self, owner: Owner, reference: SecretRef) -> Result<SecretBytes, Error> {
        if owner != self.owner || reference != self.reference {
            return Err(Error::NotFound);
        }
        SecretBytes::new(self.secret.as_bytes().to_vec())
    }

    fn write(&self, _: Owner, _: SecretRef, _: &SecretBytes) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn delete(&self, _: Owner, _: SecretRef) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use termera_storage::SqliteStore;
    use tokio::runtime::Handle;

    use crate::domain::{ConnectionId, TenantId, UserId};

    use super::*;

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    fn profile(target: ConnectionTarget) -> ConnectionProfile {
        ConnectionProfile::new(ConnectionId::new(1).unwrap(), "Remote".into(), target, None)
            .unwrap()
    }

    fn ftp_target(explicit_tls: bool) -> ConnectionTarget {
        ConnectionTarget::Ftp {
            host: "ftp.example".into(),
            port: NonZeroU16::new(21).unwrap(),
            username: "operator".into(),
            explicit_tls,
        }
    }

    #[tokio::test]
    async fn sftp_requires_a_pin_for_a_new_owner_and_does_not_rotate_trust() {
        let store = SqliteStore::open(":memory:", Handle::current()).unwrap();
        let endpoint = SshEndpoint::new("127.0.0.1", NonZeroU16::new(22).unwrap()).unwrap();
        let stop = CancellationToken::new();
        let request =
            |owner| RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &|| false);
        let pin = [1; 32];
        store
            .set_trusted_host_key(request(owner(1)), &endpoint, None, Some(pin))
            .await
            .unwrap();
        assert_eq!(
            verify_host(&store, request(owner(1)), &endpoint, None, &stop).await,
            Ok(pin)
        );
        assert_eq!(
            verify_host(&store, request(owner(1)), &endpoint, Some([2; 32]), &stop).await,
            Err(Error::SshHostKeyChanged)
        );
        assert_eq!(
            store
                .trusted_host_key(request(owner(1)), &endpoint)
                .await
                .unwrap(),
            Some(pin)
        );
        assert_eq!(
            verify_host(&store, request(owner(2)), &endpoint, None, &stop).await,
            Err(Error::SshHostUnknown)
        );
    }

    #[tokio::test]
    async fn a_reviewed_desktop_login_cannot_restore_a_forgotten_key() {
        let store = Arc::new(SqliteStore::open(":memory:", Handle::current()).unwrap());
        let endpoint = SshEndpoint::new("host.test", NonZeroU16::new(22).unwrap()).unwrap();
        let request =
            || RequestContext::new(owner(1), Instant::now() + Duration::from_secs(3), &|| false);
        let pin = [3; 32];
        store
            .set_trusted_host_key(request(), &endpoint, None, Some(pin))
            .await
            .unwrap();
        let reviewed = termera_protocols::ssh::reviewed_host_keys(
            store.clone(),
            owner(1),
            endpoint.clone(),
            pin,
        );
        let stop = CancellationToken::new();
        store
            .set_trusted_host_key(request(), &endpoint, Some(pin), None)
            .await
            .unwrap();
        assert_eq!(
            verify_host(reviewed.as_ref(), request(), &endpoint, Some(pin), &stop).await,
            Err(Error::SshHostUnknown)
        );
        assert_eq!(
            store.trusted_host_key(request(), &endpoint).await.unwrap(),
            None
        );
        store
            .set_trusted_host_key(request(), &endpoint, None, Some([4; 32]))
            .await
            .unwrap();
        assert_eq!(
            reviewed.trusted_host_key(request(), &endpoint).await,
            Err(Error::SshHostKeyChanged)
        );
    }

    #[test]
    fn session_password_is_readable_only_by_its_owner_and_reference() {
        let reference = SecretRef::new(1).unwrap();
        let vault = SessionSecret {
            owner: owner(1),
            reference,
            secret: SecretBytes::new(b"test password".to_vec()).unwrap(),
        };
        assert!(vault.read(owner(1), reference).is_ok());
        assert_eq!(
            vault.read(owner(2), reference).unwrap_err(),
            Error::NotFound
        );
        assert_eq!(
            vault
                .read(owner(1), SecretRef::new(2).unwrap())
                .unwrap_err(),
            Error::NotFound
        );
    }

    #[test]
    fn saved_ssh_credentials_cannot_follow_a_different_account() {
        let saved = ConnectionProfile::new(
            ConnectionId::new(1).unwrap(),
            "Remote".into(),
            ConnectionTarget::Ssh {
                host: "example.org".into(),
                port: NonZeroU16::new(22).unwrap(),
                username: Some("saved".into()),
            },
            Some(SecretRef::new(9).unwrap()),
        )
        .unwrap();
        assert!(matches!(
            Login::new(&saved, "other", "", ""),
            Err(Error::AuthenticationFailed)
        ));
        let original = Login::new(&saved, "saved", "", "").unwrap();
        assert_eq!(original.profile.credential(), saved.credential());
        let typed = Login::new(&saved, "other", "fixture", "").unwrap();
        assert_ne!(typed.profile.credential(), saved.credential());
        assert!(typed.secret.is_some());
    }

    #[test]
    fn only_providers_that_refuse_an_existing_name_offer_changes() {
        for protocol in [
            RemoteProtocol::Sftp,
            RemoteProtocol::WebDav,
            RemoteProtocol::S3,
        ] {
            assert!(protocol.supports_changes());
            assert!(protocol.supports_upload());
        }
        assert!(!RemoteProtocol::Ftp.supports_changes());
        assert!(!RemoteProtocol::Ftp.supports_upload());
        // A bucket prefix has no atomic no-overwrite rename.
        assert!(RemoteProtocol::Sftp.supports_rename());
        assert!(RemoteProtocol::WebDav.supports_rename());
        assert!(!RemoteProtocol::S3.supports_rename());
        assert!(RemoteProtocol::Sftp.supports_scp());
        for protocol in [
            RemoteProtocol::Ftp,
            RemoteProtocol::WebDav,
            RemoteProtocol::S3,
        ] {
            assert!(!protocol.supports_scp());
        }
    }

    #[test]
    fn the_typed_secret_is_labelled_for_the_protocol() {
        assert_eq!(RemoteProtocol::S3.secret_label(), "files-remote-secret-key");
        assert_eq!(RemoteProtocol::Ftp.secret_label(), "files-remote-password");
        assert_eq!(
            RemoteProtocol::WebDav.secret_label(),
            "files-remote-password"
        );
        assert_eq!(RemoteProtocol::Sftp.secret_label(), "files-remote-password");
    }

    #[test]
    fn remote_logins_reject_local_targets_and_oversized_secrets() {
        assert!(matches!(
            Login::new(
                &profile(ConnectionTarget::LocalShell {
                    shell: crate::domain::LocalShellKind::Default,
                }),
                "user",
                "secret",
                ""
            ),
            Err(Error::Unsupported)
        ));
        let oversized = "s".repeat(MAX_SECRET_BYTES + 1);
        assert!(matches!(
            Login::new(&profile(ftp_target(true)), "user", &oversized, ""),
            Err(Error::InvalidInput)
        ));
    }

    #[test]
    fn remote_logins_label_the_saved_endpoint() {
        let ftp = Login::new(&profile(ftp_target(true)), "user", "secret", "").unwrap();
        assert_eq!(protocol_of(ftp.profile.target()), Some(RemoteProtocol::Ftp));
        assert_eq!(ftp.label(), "Remote · ftp.example:21");

        let webdav = Login::new(
            &profile(ConnectionTarget::WebDav {
                url: "https://dav.example/me/".into(),
                username: String::new(),
            }),
            "user",
            "secret",
            "",
        )
        .unwrap();
        assert_eq!(
            protocol_of(webdav.profile.target()),
            Some(RemoteProtocol::WebDav)
        );
        assert_eq!(webdav.label(), "Remote · dav.example/me/");

        let s3 = Login::new(
            &profile(ConnectionTarget::S3 {
                endpoint: "https://s3.example".into(),
                region: "us-east-1".into(),
                bucket: "bucket".into(),
                prefix: "logs/2026".into(),
                access_key: "saved-key".into(),
            }),
            "",
            "secret",
            "",
        )
        .unwrap();
        assert_eq!(protocol_of(s3.profile.target()), Some(RemoteProtocol::S3));
        assert_eq!(s3.label(), "Remote · bucket/logs/2026");
    }

    #[test]
    fn s3_logins_use_the_saved_access_key_when_the_form_leaves_it_empty() {
        let login = Login::new(
            &profile(ConnectionTarget::S3 {
                endpoint: "https://s3.example".into(),
                region: "us-east-1".into(),
                bucket: "bucket".into(),
                prefix: String::new(),
                access_key: "saved-key".into(),
            }),
            "",
            "secret",
            "",
        )
        .unwrap();
        let ConnectionTarget::S3 { access_key, .. } = login.profile.target() else {
            panic!("an S3 login keeps an S3 target");
        };
        assert_eq!(access_key, "saved-key");
        assert!(login.secret.is_some());
    }

    #[test]
    fn a_missing_secret_is_reported_before_any_network_work() {
        let login = Login::new(&profile(ftp_target(true)), "user", "", "").unwrap();
        assert!(login.secret.is_none());
    }

    #[test]
    fn plaintext_ftp_is_kept_only_when_it_was_saved() {
        let login = Login::new(&profile(ftp_target(false)), "user", "secret", "").unwrap();
        let ConnectionTarget::Ftp { explicit_tls, .. } = login.profile.target() else {
            panic!("an FTP login keeps an FTP target");
        };
        assert!(!explicit_tls);
    }
}
