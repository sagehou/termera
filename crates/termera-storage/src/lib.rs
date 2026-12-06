// SPDX-License-Identifier: GPL-3.0-only

//! SQLite adapters for non-secret configuration owned by the shared application.
#![forbid(unsafe_code)]

mod archive;
mod database;
mod host_keys;
mod profiles;
mod workspace;

pub use archive::{decrypt_configuration, encrypt_configuration};
pub use database::SqliteStore;
pub use workspace::{RecentConnection, SavedWorkspace};
