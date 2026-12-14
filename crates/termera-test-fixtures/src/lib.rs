// SPDX-License-Identifier: GPL-3.0-only

//! In-memory implementations for exercising the shared service contracts.
#![forbid(unsafe_code)]

#[cfg(feature = "terminal-runtime")]
pub use termera_terminal;

use std::{collections::BTreeMap, sync::Mutex};

use termera_domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error,
    LocalePreference, Owner, RequestContext, SecretRef, SessionId, SessionProvider, SessionStart,
    SessionState, Store,
};

#[derive(Default)]
pub struct MemoryStore {
    connections: Mutex<BTreeMap<(Owner, ConnectionId), ConnectionProfile>>,
    locales: Mutex<BTreeMap<Owner, LocalePreference>>,
}

impl Store for MemoryStore {
    fn list_connections<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<ConnectionProfile>> {
        Box::pin(async move {
            let connections = self.connections.lock().map_err(|_| Error::Internal)?;
            request.check()?;
            Ok(connections
                .iter()
                .filter(|((owner, _), _)| *owner == request.owner())
                .map(|(_, profile)| profile.clone())
                .collect())
        })
    }

    fn connection<'a>(
        &'a self,
        request: RequestContext<'a>,
        id: ConnectionId,
    ) -> CapabilityFuture<'a, ConnectionProfile> {
        Box::pin(async move {
            let connections = self.connections.lock().map_err(|_| Error::Internal)?;
            request.check()?;
            connections
                .get(&(request.owner(), id))
                .cloned()
                .ok_or(Error::NotFound)
        })
    }

    fn save_connection<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: ConnectionProfile,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            let mut connections = self.connections.lock().map_err(|_| Error::Internal)?;
            request.check()?;
            connections.insert((request.owner(), profile.id()), profile);
            Ok(())
        })
    }

    fn delete_connection<'a>(
        &'a self,
        request: RequestContext<'a>,
        id: ConnectionId,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            let mut connections = self.connections.lock().map_err(|_| Error::Internal)?;
            request.check()?;
            connections
                .remove(&(request.owner(), id))
                .map(|_| ())
                .ok_or(Error::NotFound)
        })
    }

    fn locale_preference<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, LocalePreference> {
        Box::pin(async move {
            let locales = self.locales.lock().map_err(|_| Error::Internal)?;
            request.check()?;
            Ok(locales.get(&request.owner()).cloned().unwrap_or_default())
        })
    }

    fn save_locale_preference<'a>(
        &'a self,
        request: RequestContext<'a>,
        preference: LocalePreference,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            let mut locales = self.locales.lock().map_err(|_| Error::Internal)?;
            request.check()?;
            if preference.tag().is_some() {
                locales.insert(request.owner(), preference);
            } else {
                locales.remove(&request.owner());
            }
            Ok(())
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ObservedStart {
    pub owner: Owner,
    pub connection_id: ConnectionId,
    pub capability: Capability,
    pub credential: Option<SecretRef>,
}

#[derive(Default)]
struct Starts {
    count: u128,
    last: Option<ObservedStart>,
}

#[derive(Default)]
pub struct MockSessionProvider {
    starts: Mutex<Starts>,
}

impl MockSessionProvider {
    pub fn start_count(&self) -> u128 {
        self.starts.lock().unwrap().count
    }

    pub fn last_start(&self) -> Option<ObservedStart> {
        self.starts.lock().unwrap().last
    }
}

impl SessionProvider for MockSessionProvider {
    fn capabilities(&self, target: &ConnectionTarget) -> &[Capability] {
        match target {
            ConnectionTarget::LocalShell { .. } => &[Capability::Terminal],
            ConnectionTarget::Ssh { .. } => &[Capability::Terminal, Capability::FileTransfer],
            ConnectionTarget::Vnc { .. } => &[Capability::RemoteDesktop],
            ConnectionTarget::Rdp { .. }
            | ConnectionTarget::Spice { .. }
            | ConnectionTarget::X11 { .. } => &[Capability::RemoteDesktop],
            ConnectionTarget::Ftp { .. }
            | ConnectionTarget::WebDav { .. }
            | ConnectionTarget::S3 { .. } => &[Capability::FileTransfer],
        }
    }

    fn start<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: ConnectionProfile,
        capability: Capability,
    ) -> CapabilityFuture<'a, SessionStart> {
        Box::pin(async move {
            let mut starts = self.starts.lock().map_err(|_| Error::Internal)?;
            request.check()?;
            let count = starts
                .count
                .checked_add(1)
                .ok_or(Error::ResourceExhausted)?;
            let id = SessionId::new(count)?;
            starts.last = Some(ObservedStart {
                owner: request.owner(),
                connection_id: profile.id(),
                capability,
                credential: profile.credential(),
            });
            starts.count = count;
            Ok(SessionStart {
                id,
                state: SessionState::Created,
            })
        })
    }
}
