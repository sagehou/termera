// SPDX-License-Identifier: GPL-3.0-only

//! Credential storage and passphrase protection at the application boundary.
#![forbid(unsafe_code)]

mod encryption;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod platform;
mod vault;

use std::fmt;

use termera_domain::{Error, Owner, SecretRef};
use zeroize::Zeroizing;

pub use encryption::Passphrase;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub use platform::OsVault;
pub use vault::EncryptedVault;

pub const MAX_SECRET_BYTES: usize = 128 * 1024;

/// Credential contents are only exposed explicitly to an adapter that needs them.
pub struct SecretBytes(Zeroizing<Vec<u8>>);

impl SecretBytes {
    pub fn new(bytes: Vec<u8>) -> Result<Self, Error> {
        let bytes = Self(Zeroizing::new(bytes));
        if bytes.as_bytes().is_empty() || bytes.as_bytes().len() > MAX_SECRET_BYTES {
            return Err(Error::InvalidInput);
        }
        Ok(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretBytes(..)")
    }
}

/// Call on an application-owned blocking worker. A key is scoped to its owner.
pub trait SecretStore: Send + Sync {
    fn read(&self, owner: Owner, reference: SecretRef) -> Result<SecretBytes, Error>;
    fn write(&self, owner: Owner, reference: SecretRef, secret: &SecretBytes) -> Result<(), Error>;
    fn delete(&self, owner: Owner, reference: SecretRef) -> Result<(), Error>;
}

fn account(owner: Owner, reference: SecretRef) -> String {
    format!("{}_{}_{}", owner.tenant_id, owner.user_id, reference)
}
