// SPDX-License-Identifier: GPL-3.0-only

//! Interactive, single-attempt SSH for a client without an OS credential vault.
//! Only the approved host key is persisted. Losing the transport requires a new prompt.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use termera_domain::{
    Capability, CapabilityFuture, ConnectionProfile, ConnectionTarget, Error, HostKeyStore, Owner,
    RequestContext, SecretRef, Session, SshEndpoint, SshFingerprint,
};
use termera_security::{MAX_SECRET_BYTES, SecretBytes, SecretStore};
use termera_session::{ConnectMode, Connector, TerminalTransport, Transport};
use tokio_util::sync::CancellationToken;

use super::{SshOptions, SshProvider, inspect_host_key, transport::CONNECT_TIMEOUT};

/// A normal login must never silently restore a removed pin.
#[derive(Clone, Copy)]
pub enum PromptPin {
    Saved(SshFingerprint),
    TrustNew(SshFingerprint),
}

/// The default instance only advertises capabilities, without accepting a login.
#[derive(Default)]
pub struct PasswordTerminal(Option<Attempt>);

struct Attempt {
    saved: ConnectionProfile,
    transient: ConnectionProfile,
    trust: Arc<ReviewedKey>,
    first_use: bool,
    password: Mutex<Option<SecretBytes>>,
}

impl PasswordTerminal {
    pub fn new(
        owner: Owner,
        profile: &ConnectionProfile,
        keys: Arc<dyn HostKeyStore>,
        account: &str,
        password: &str,
        pin: PromptPin,
    ) -> Result<Self, Error> {
        let ConnectionTarget::Ssh { host, port, .. } = profile.target() else {
            return Err(Error::Unsupported);
        };
        let account = account.trim();
        if account.is_empty() || account.len() > 256 || password.len() > MAX_SECRET_BYTES {
            return Err(Error::InvalidInput);
        }
        let password = SecretBytes::new(password.as_bytes().to_vec())?;
        let transient = ConnectionProfile::new(
            profile.id(),
            profile.name().to_owned(),
            ConnectionTarget::Ssh {
                host: host.clone(),
                port: *port,
                username: Some(account.to_owned()),
            },
            Some(SecretRef::new(1)?),
        )?;
        let (expected, first_use) = match pin {
            PromptPin::Saved(key) => (key, false),
            PromptPin::TrustNew(key) => (key, true),
        };
        Ok(Self(Some(Attempt {
            saved: profile.clone(),
            transient,
            trust: Arc::new(ReviewedKey {
                keys,
                owner,
                endpoint: SshEndpoint::new(host, *port)?,
                expected,
            }),
            first_use,
            password: Mutex::new(Some(password)),
        })))
    }

    /// Consume this prompt for a separate file session. All operations use
    /// channels on this authenticated route. No password survives the login.
    pub async fn open_files(self, shutdown: &CancellationToken) -> Result<super::SftpFiles, Error> {
        let attempt = self.0.ok_or(Error::AuthenticationFailed)?;
        let connection = attempt.authenticate(shutdown).await?;
        Ok(super::SftpFiles::authenticated(
            attempt.trust.owner,
            connection,
            shutdown,
        ))
    }
}

impl Attempt {
    async fn authenticate(&self, stop: &CancellationToken) -> Result<super::SshConnection, Error> {
        let password = self
            .password
            .lock()
            .map_err(|_| Error::Internal)?
            .take()
            .ok_or(Error::AuthenticationFailed)?;
        let key = &self.trust;
        if self.first_use {
            // Never learn a key from the authentication attempt itself.
            if inspect_host_key(&key.endpoint, stop).await? != key.expected {
                return Err(Error::SshHostKeyChanged);
            }
            let cancelled = || stop.is_cancelled();
            let request = RequestContext::new(
                self.trust.owner,
                Instant::now() + CONNECT_TIMEOUT,
                &cancelled,
            );
            match key
                .keys
                .set_trusted_host_key(request, &key.endpoint, None, Some(key.expected))
                .await
            {
                // A competing confirmation is safe only if the pin still
                // matches. The provider checks it again before dialing.
                Ok(()) | Err(Error::Conflict) => {}
                Err(error) => return Err(error),
            }
        }
        let secret = PromptSecret {
            owner: self.trust.owner,
            reference: self
                .transient
                .credential()
                .ok_or(Error::AuthenticationFailed)?,
            value: Mutex::new(Some(password)),
        };
        let provider = SshProvider::new(key.clone(), Arc::new(secret));
        provider
            .connect(
                self.trust.owner,
                &self.transient,
                &SshOptions::default(),
                stop,
            )
            .await
    }
}

impl Connector for PasswordTerminal {
    fn capabilities(&self, target: &ConnectionTarget) -> &[Capability] {
        if matches!(target, ConnectionTarget::Ssh { .. }) {
            &[Capability::Terminal]
        } else {
            &[]
        }
    }

    fn connect<'a>(
        &'a self,
        session: Session,
        profile: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>> {
        Box::pin(async move {
            Ok(self.connect_terminal(session, profile, mode).await?.io as Box<dyn Transport>)
        })
    }

    fn connect_terminal<'a>(
        &'a self,
        session: Session,
        profile: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, TerminalTransport> {
        Box::pin(async move {
            if mode != ConnectMode::Start || session.capability != Capability::Terminal {
                return Err(Error::Unsupported);
            }
            let attempt = self.0.as_ref().ok_or(Error::AuthenticationFailed)?;
            if session.owner != attempt.trust.owner
                || session.connection_id != profile.id()
                || *profile != attempt.saved
            {
                return Err(Error::NotFound);
            }
            let stop = CancellationToken::new();
            let _cancel_on_drop = stop.clone().drop_guard();
            attempt
                .authenticate(&stop)
                .await?
                .open_resizable_shell(&stop)
                .await
        })
    }
}

/// Compare the live store with the exact fingerprint from the prompt on the
/// provider's own read. A concurrent key rotation must not redirect a password.
/// Read-only trust for a reviewed endpoint. A removed pin cannot be learned
/// again by a pending login, and a replacement requires a new review.
pub fn reviewed_host_keys(
    keys: Arc<dyn HostKeyStore>,
    owner: Owner,
    endpoint: SshEndpoint,
    expected: SshFingerprint,
) -> Arc<dyn HostKeyStore> {
    Arc::new(ReviewedKey {
        keys,
        owner,
        endpoint,
        expected,
    })
}

struct ReviewedKey {
    keys: Arc<dyn HostKeyStore>,
    owner: Owner,
    endpoint: SshEndpoint,
    expected: SshFingerprint,
}

impl HostKeyStore for ReviewedKey {
    fn trusted_host_key<'a>(
        &'a self,
        request: RequestContext<'a>,
        endpoint: &'a SshEndpoint,
    ) -> CapabilityFuture<'a, Option<SshFingerprint>> {
        Box::pin(async move {
            request.check()?;
            if request.owner() != self.owner || *endpoint != self.endpoint {
                return Err(Error::NotFound);
            }
            match self.keys.trusted_host_key(request, endpoint).await? {
                Some(pin) if pin == self.expected => Ok(Some(pin)),
                Some(_) => Err(Error::SshHostKeyChanged),
                None => Err(Error::SshHostUnknown),
            }
        })
    }

    fn set_trusted_host_key<'a>(
        &'a self,
        _: RequestContext<'a>,
        _: &'a SshEndpoint,
        _: Option<SshFingerprint>,
        _: Option<SshFingerprint>,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async { Err(Error::Unsupported) })
    }
}

struct PromptSecret {
    owner: Owner,
    reference: SecretRef,
    value: Mutex<Option<SecretBytes>>,
}

impl SecretStore for PromptSecret {
    fn read(&self, owner: Owner, reference: SecretRef) -> Result<SecretBytes, Error> {
        if owner != self.owner || reference != self.reference {
            return Err(Error::NotFound);
        }
        self.value
            .lock()
            .map_err(|_| Error::Internal)?
            .take()
            .ok_or(Error::AuthenticationFailed)
    }

    fn write(&self, _: Owner, _: SecretRef, _: &SecretBytes) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn delete(&self, _: Owner, _: SecretRef) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
}
