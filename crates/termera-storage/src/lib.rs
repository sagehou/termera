// SPDX-License-Identifier: GPL-3.0-only

//! SQLite adapters for non-secret configuration owned by the shared application.
#![forbid(unsafe_code)]

mod archive;
mod database;
mod host_keys;
mod profiles;
mod settings;
mod workspace;

pub use archive::{
    ConfigurationConflict, MergedConfiguration, decrypt_configuration, encrypt_configuration,
    merge_configuration,
};
pub use database::SqliteStore;
pub use settings::{TerminalPreferences, TransferPreferences};
pub use workspace::{RecentConnection, SavedWorkspace};
