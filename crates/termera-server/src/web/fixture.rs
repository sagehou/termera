// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::BTreeMap, io, sync::Arc};

use axum::http::HeaderValue;
use termera_core::domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error,
    LocalShellKind, LocalePreference, Owner, RequestContext, Session, Store,
};
use termera_session::{
    CHUNK_BYTES, ConnectMode, Connector, SessionManager, SessionPolicy, Transport,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, duplex},
    runtime::Handle,
};

use super::{Credentials, Web};

#[cfg(feature = "web-proof")]
pub struct Config {
    listener: super::Listener,
    credentials: Credentials,
}

#[cfg(feature = "web-proof")]
impl Config {
    pub fn from_env() -> Result<Self, Box<dyn std::error::Error>> {
        use std::{env, fs::File, io::Read};
        use termera_core::domain::{TenantId, UserId};

        let path = env::var_os("TERMERA_WEB_TOKEN_DIGEST_FILE")
            .ok_or_else(|| super::invalid_config("set TERMERA_WEB_TOKEN_DIGEST_FILE"))?;
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(
                super::invalid_config("the proof token digest must be a regular file").into(),
            );
        }
        let mut contents = String::new();
        file.take(67).read_to_string(&mut contents)?;
        let digest = if contents.len() <= 66 {
            super::decode_digest(contents.trim_end_matches(['\r', '\n']))
        } else {
            None
        }
        .ok_or_else(|| {
            super::invalid_config("the SHA-256 token digest must contain 64 hexadecimal characters")
        })?;
        let owner = Owner {
            tenant_id: TenantId::new(1)?,
            user_id: UserId::new(1)?,
        };
        Ok(Self {
            listener: super::Listener::from_env()?,
            credentials: [(owner, digest)].into(),
        })
    }
}

#[cfg(feature = "web-proof")]
pub async fn run(
    config: Config,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    let web = web(config.listener.origin.clone(), config.credentials)?;
    super::run(config.listener, Arc::new(web), shutdown).await
}

pub(super) fn web(origin: HeaderValue, credentials: Credentials) -> Result<Web, io::Error> {
    let store = Arc::new(Profiles::new(credentials.keys().copied()).map_err(io::Error::other)?);
    let sessions = Arc::new(SessionManager::new(
        Handle::current(),
        Arc::new(Echo),
        SessionPolicy {
            max_retries: 0,
            ..Default::default()
        },
    ));
    Web::new(origin, credentials, store, sessions, false)
}

pub(super) struct Profiles(BTreeMap<Owner, ConnectionProfile>);

impl Profiles {
    pub(super) fn new(owners: impl IntoIterator<Item = Owner>) -> Result<Self, Error> {
        let id = ConnectionId::new(1)?;
        let sample = ConnectionProfile::new(
            id,
            "Mock terminal".into(),
            ConnectionTarget::LocalShell {
                shell: LocalShellKind::Default,
            },
            None,
        )?;
        Ok(Self(
            owners
                .into_iter()
                .map(|owner| (owner, sample.clone()))
                .collect(),
        ))
    }
}

impl Store for Profiles {
    fn list_connections<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<ConnectionProfile>> {
        Box::pin(async move {
            request.check()?;
            Ok(self.0.get(&request.owner()).cloned().into_iter().collect())
        })
    }

    fn connection<'a>(
        &'a self,
        request: RequestContext<'a>,
        id: ConnectionId,
    ) -> CapabilityFuture<'a, ConnectionProfile> {
        Box::pin(async move {
            request.check()?;
            self.0
                .get(&request.owner())
                .filter(|profile| profile.id() == id)
                .cloned()
                .ok_or(Error::NotFound)
        })
    }

    fn save_connection<'a>(
        &'a self,
        _: RequestContext<'a>,
        _: ConnectionProfile,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async { Err(Error::Unsupported) })
    }

    fn delete_connection<'a>(
        &'a self,
        _: RequestContext<'a>,
        _: ConnectionId,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async { Err(Error::Unsupported) })
    }

    fn locale_preference<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, LocalePreference> {
        Box::pin(async move {
            request.check()?;
            Ok(LocalePreference::default())
        })
    }

    fn save_locale_preference<'a>(
        &'a self,
        _: RequestContext<'a>,
        _: LocalePreference,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async { Err(Error::Unsupported) })
    }
}

pub(super) struct Echo;

impl Connector for Echo {
    fn capabilities(&self, target: &ConnectionTarget) -> &[Capability] {
        match target {
            ConnectionTarget::LocalShell { .. } => &[Capability::Terminal],
            _ => &[],
        }
    }

    fn connect<'a>(
        &'a self,
        _: Session,
        _: &'a ConnectionProfile,
        mode: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>> {
        Box::pin(async move {
            if mode != ConnectMode::Start {
                return Err(Error::Unsupported);
            }
            let (stream, mut peer) = duplex(2 * CHUNK_BYTES);
            tokio::spawn(async move {
                let mut bytes = [0; CHUNK_BYTES];
                while let Ok(count) = peer.read(&mut bytes).await {
                    if count == 0 || peer.write_all(&bytes[..count]).await.is_err() {
                        break;
                    }
                }
            });
            Ok(Box::new(stream) as Box<dyn Transport>)
        })
    }
}
