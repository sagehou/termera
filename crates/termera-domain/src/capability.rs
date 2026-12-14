// SPDX-License-Identifier: GPL-3.0-only

use std::{future::Future, pin::Pin, time::Instant};

use crate::{
    Capability, ConnectionId, ConnectionProfile, ConnectionTarget, Error, LocalePreference, Owner,
    SessionStart,
};

pub type CapabilityFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

/// Scope and budget for one call, shared with every adapter it invokes.
#[derive(Clone, Copy)]
pub struct RequestContext<'a> {
    owner: Owner,
    deadline: Instant,
    cancelled: &'a (dyn Fn() -> bool + Sync),
}

impl<'a> RequestContext<'a> {
    pub const fn new(
        owner: Owner,
        deadline: Instant,
        cancelled: &'a (dyn Fn() -> bool + Sync),
    ) -> Self {
        Self {
            owner,
            deadline,
            cancelled,
        }
    }

    pub const fn owner(self) -> Owner {
        self.owner
    }

    pub const fn deadline(self) -> Instant {
        self.deadline
    }

    pub fn check(self) -> Result<(), Error> {
        if (self.cancelled)() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(Error::DeadlineExceeded);
        }
        Ok(())
    }
}

/// Persistence of connection metadata and the saved locale override.
///
/// Every operation is scoped by both IDs in `request.owner()`. An inaccessible
/// connection resolves to `NotFound`. A successful write reports the committed result.
pub trait Store: Send + Sync {
    fn list_connections<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<ConnectionProfile>>;

    fn connection<'a>(
        &'a self,
        request: RequestContext<'a>,
        id: ConnectionId,
    ) -> CapabilityFuture<'a, ConnectionProfile>;

    fn save_connection<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: ConnectionProfile,
    ) -> CapabilityFuture<'a, ()>;

    /// Remove a saved profile. Live sessions keep their original target.
    fn delete_connection<'a>(
        &'a self,
        request: RequestContext<'a>,
        id: ConnectionId,
    ) -> CapabilityFuture<'a, ()>;

    fn locale_preference<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, LocalePreference>;

    fn save_locale_preference<'a>(
        &'a self,
        request: RequestContext<'a>,
        preference: LocalePreference,
    ) -> CapabilityFuture<'a, ()>;
}

/// Start a session for a requested capability on a saved connection.
///
/// Capability discovery is local and non-blocking. An implementation must honor
/// the request deadline and cancellation while starting a session. After a
/// successful start, the session has its own lifecycle and shutdown.
pub trait SessionProvider: Send + Sync {
    fn capabilities(&self, target: &ConnectionTarget) -> &[Capability];

    fn start<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: ConnectionProfile,
        capability: Capability,
    ) -> CapabilityFuture<'a, SessionStart>;
}
