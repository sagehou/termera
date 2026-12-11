// SPDX-License-Identifier: GPL-3.0-only

//! Domain data and capability contracts shared by Termera services and adapters.
#![forbid(unsafe_code)]

mod capability;
pub mod files;
mod id;
mod model;
mod ssh;

pub use capability::{CapabilityFuture, RequestContext, SessionProvider, Store};
pub use id::{ConnectionId, SecretRef, SessionId, TenantId, UserId};
pub use model::{
    Capability, ConnectionOrganization, ConnectionProfile, ConnectionTarget, Error, LocalShellKind,
    LocalePreference, Owner, Session, SessionEvent, SessionStart, SessionState,
};
pub use ssh::{HostKeyStore, SshEndpoint, SshFingerprint};
