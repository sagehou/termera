// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;

use termera_core::domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error,
    LocalePreference, Owner, RequestContext, Session, Store,
};
use termera_session::{CHUNK_BYTES, ConnectMode, Connector, Transport};
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

pub(super) struct Profiles(BTreeMap<Owner, ConnectionProfile>);

impl Profiles {
    pub(super) fn new(owners: impl IntoIterator<Item = Owner>) -> Result<Self, Error> {
        let id = ConnectionId::new(1)?;
        let sample = ConnectionProfile::new(
            id,
            "Mock terminal".into(),
            ConnectionTarget::LocalShell,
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
            ConnectionTarget::LocalShell => &[Capability::Terminal],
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
