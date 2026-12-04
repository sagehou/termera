// SPDX-License-Identifier: GPL-3.0-only

//! UI-independent application layer for Termera.
//!
//! ```
//! use termera_core as _;
//! ```
#![forbid(unsafe_code)]

pub use termera_domain as domain;

use std::sync::Arc;

use domain::{
    Capability, ConnectionId, ConnectionProfile, Error, LocalePreference, RequestContext, Session,
    SessionProvider, Store,
};

#[derive(Debug, Eq, PartialEq)]
pub struct AvailableConnection {
    pub profile: ConnectionProfile,
    pub capabilities: Vec<Capability>,
}

#[derive(Clone)]
pub struct Application {
    store: Arc<dyn Store>,
    sessions: Arc<dyn SessionProvider>,
}

impl Application {
    pub fn new(store: Arc<dyn Store>, sessions: Arc<dyn SessionProvider>) -> Self {
        Self { store, sessions }
    }

    pub async fn list_connections(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<AvailableConnection>, Error> {
        request.check()?;
        let profiles = self.store.list_connections(request).await?;
        request.check()?;
        Ok(profiles
            .into_iter()
            .map(|profile| AvailableConnection {
                capabilities: self.sessions.capabilities(profile.target()).to_vec(),
                profile,
            })
            .collect())
    }

    pub async fn save_connection(
        &self,
        request: RequestContext<'_>,
        profile: ConnectionProfile,
    ) -> Result<(), Error> {
        request.check()?;
        self.store.save_connection(request, profile).await
    }

    pub async fn locale_preference(
        &self,
        request: RequestContext<'_>,
    ) -> Result<LocalePreference, Error> {
        request.check()?;
        let preference = self.store.locale_preference(request).await?;
        request.check()?;
        Ok(preference)
    }

    pub async fn save_locale_preference(
        &self,
        request: RequestContext<'_>,
        preference: LocalePreference,
    ) -> Result<(), Error> {
        request.check()?;
        self.store.save_locale_preference(request, preference).await
    }

    pub async fn open_session(
        &self,
        request: RequestContext<'_>,
        connection_id: ConnectionId,
        capability: Capability,
    ) -> Result<Session, Error> {
        request.check()?;
        let profile = self.store.connection(request, connection_id).await?;
        request.check()?;
        if !self
            .sessions
            .capabilities(profile.target())
            .contains(&capability)
        {
            return Err(Error::Unsupported);
        }
        let started = self.sessions.start(request, profile, capability).await?;
        Ok(Session {
            id: started.id,
            owner: request.owner(),
            connection_id,
            capability,
            state: started.state,
        })
    }
}
