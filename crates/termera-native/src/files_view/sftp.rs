// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use termera_protocols::ssh::{
    ScpFiles, SftpFiles, SshOptions, SshProvider, inspect_host_key, parse_fingerprint,
};
use termera_security::{MAX_SECRET_BYTES, OsVault, SecretBytes, SecretStore};
use tokio::time::timeout_at;
use tokio_util::sync::CancellationToken;

use crate::domain::{
    ConnectionProfile, ConnectionTarget, Error, HostKeyStore, Owner, RequestContext, SecretRef,
    SshEndpoint, SshFingerprint, files::FilePath,
};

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
    pub provider: Arc<SftpFiles>,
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

pub(super) struct Login {
    profile: ConnectionProfile,
    endpoint: SshEndpoint,
    supplied_pin: Option<SshFingerprint>,
    password: Option<SecretBytes>,
}

impl Login {
    pub fn new(
        profile: &ConnectionProfile,
        username: &str,
        password: &str,
        pin: &str,
    ) -> Result<Self, Error> {
        let ConnectionTarget::Ssh { host, port, .. } = profile.target() else {
            return Err(Error::InvalidInput);
        };
        let endpoint = SshEndpoint::new(host, *port)?;
        if password.len() > MAX_SECRET_BYTES
            || username.trim().len() > 256
            || pin.trim().len() > 128
        {
            return Err(Error::InvalidInput);
        }
        let mut credential = profile.credential();
        let password = if password.is_empty() {
            None
        } else {
            // Each login has its own ephemeral store with one credential.
            credential = Some(SecretRef::new(1)?);
            Some(SecretBytes::new(password.as_bytes().to_vec())?)
        };
        let supplied_pin = (!pin.trim().is_empty())
            .then(|| parse_fingerprint(pin.trim()))
            .transpose()?;
        let profile = ConnectionProfile::new(
            profile.id(),
            profile.name().to_owned(),
            ConnectionTarget::Ssh {
                host: host.clone(),
                port: *port,
                username: Some(username.trim().into()),
            },
            credential,
        )?;
        Ok(Self {
            profile,
            endpoint,
            supplied_pin,
            password,
        })
    }

    pub async fn open(
        self,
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
                let (ssh, profile) = self.authorize(request, keys, &stop).await?;
                let label = label(&profile);
                let provider = Arc::new(SftpFiles::new(
                    ssh,
                    owner,
                    profile,
                    SshOptions::default(),
                    &shutdown,
                )?);
                let pane = read_pane(provider.as_ref(), request, FilePath::default()).await?;
                Ok((Mounted { label, provider }, pane))
            }) => result.map_err(|_| Error::DeadlineExceeded)?,
        }
    }

    pub async fn open_scp(
        self,
        owner: Owner,
        keys: Arc<dyn HostKeyStore>,
        shutdown: CancellationToken,
        stop: CancellationToken,
    ) -> Result<ScpFiles, Error> {
        let cancelled = || stop.is_cancelled();
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let request = RequestContext::new(owner, deadline, &cancelled);
        let (ssh, profile) = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(Error::Cancelled),
            result = timeout_at(deadline.into(), self.authorize(request, keys, &stop)) => {
                result.map_err(|_| Error::DeadlineExceeded)??
            }
        };
        ScpFiles::new(ssh, owner, profile, SshOptions::default(), &shutdown)
    }

    async fn authorize(
        self,
        request: RequestContext<'_>,
        keys: Arc<dyn HostKeyStore>,
        stop: &CancellationToken,
    ) -> Result<(SshProvider, ConnectionProfile), Error> {
        verify_host(
            keys.as_ref(),
            request,
            &self.endpoint,
            self.supplied_pin,
            stop,
        )
        .await?;
        let reference = self
            .profile
            .credential()
            .ok_or(Error::AuthenticationFailed)?;
        let credentials: Arc<dyn SecretStore> = match self.password {
            Some(password) => Arc::new(SessionPassword {
                owner: request.owner(),
                reference,
                password,
            }),
            None => Arc::new(
                tokio::task::spawn_blocking(OsVault::open)
                    .await
                    .map_err(|_| Error::Internal)??,
            ),
        };
        Ok((SshProvider::new(keys, credentials), self.profile))
    }
}

pub(super) fn label(profile: &ConnectionProfile) -> String {
    let ConnectionTarget::Ssh { host, port, .. } = profile.target() else {
        return profile.name().into();
    };
    if host.contains(':') {
        format!("{} · [{host}]:{port}", profile.name())
    } else {
        format!("{} · {host}:{port}", profile.name())
    }
}

async fn verify_host(
    keys: &dyn HostKeyStore,
    request: RequestContext<'_>,
    endpoint: &SshEndpoint,
    supplied: Option<SshFingerprint>,
    stop: &CancellationToken,
) -> Result<(), Error> {
    if let Some(saved) = keys.trusted_host_key(request, endpoint).await? {
        return if supplied.is_none_or(|pin| pin == saved) {
            Ok(())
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
            Ok(())
        }
        Err(Error::Conflict) => Err(Error::SshHostKeyChanged),
        result => result,
    }
}

struct SessionPassword {
    owner: Owner,
    reference: SecretRef,
    password: SecretBytes,
}

impl SecretStore for SessionPassword {
    fn read(&self, owner: Owner, reference: SecretRef) -> Result<SecretBytes, Error> {
        if owner != self.owner || reference != self.reference {
            return Err(Error::NotFound);
        }
        SecretBytes::new(self.password.as_bytes().to_vec())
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

    use crate::domain::{TenantId, UserId};

    use super::*;

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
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
            Ok(())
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

    #[test]
    fn session_password_is_readable_only_by_its_owner_and_reference() {
        let reference = SecretRef::new(1).unwrap();
        let vault = SessionPassword {
            owner: owner(1),
            reference,
            password: SecretBytes::new(b"test password".to_vec()).unwrap(),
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
}
