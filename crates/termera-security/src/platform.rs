// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use keyring_core::{CredentialStore, Entry};
use termera_domain::{Error, Owner, SecretRef};
use zeroize::Zeroize;

use crate::{SecretBytes, SecretStore, account};

const PROFILE_SERVICE: &str = "com.sagehou.termera";
const GATEWAY_SERVICE: &str = "com.sagehou.termera.ai";

pub struct OsVault {
    store: Arc<CredentialStore>,
    service: &'static str,
}

impl OsVault {
    /// Open the current user's native credential store.
    pub fn open() -> Result<Self, Error> {
        #[cfg(target_os = "linux")]
        let store = dbus_secret_service_keyring_store::Store::new_with_configuration(
            &std::collections::HashMap::from([("connect-timeout", "5")]),
        );
        #[cfg(target_os = "macos")]
        let store = apple_native_keyring_store::keychain::Store::new();
        #[cfg(target_os = "windows")]
        let store = windows_native_keyring_store::Store::new();
        Ok(Self {
            store: store.map_err(keyring_error)?,
            service: PROFILE_SERVICE,
        })
    }

    /// Model credentials live outside the account namespace used by SSH,
    /// file and database profiles, even if their numeric references coincide.
    pub fn model_gateway() -> Result<Self, Error> {
        Ok(Self {
            service: GATEWAY_SERVICE,
            ..Self::open()?
        })
    }

    fn entry(&self, owner: Owner, reference: SecretRef) -> Result<Entry, Error> {
        self.store
            .build(self.service, &account(owner, reference), None)
            .map_err(keyring_error)
    }
}

impl SecretStore for OsVault {
    fn read(&self, owner: Owner, reference: SecretRef) -> Result<SecretBytes, Error> {
        SecretBytes::new(
            self.entry(owner, reference)?
                .get_secret()
                .map_err(keyring_error)?,
        )
    }

    fn write(&self, owner: Owner, reference: SecretRef, secret: &SecretBytes) -> Result<(), Error> {
        self.entry(owner, reference)?
            .set_secret(secret.as_bytes())
            .map_err(keyring_error)
    }

    fn delete(&self, owner: Owner, reference: SecretRef) -> Result<(), Error> {
        self.entry(owner, reference)?
            .delete_credential()
            .map_err(keyring_error)
    }
}

fn keyring_error(error: keyring_core::Error) -> Error {
    use keyring_core::Error as Keyring;
    match error {
        Keyring::NoEntry => Error::NotFound,
        Keyring::NoStorageAccess(_) => Error::PermissionDenied,
        Keyring::Invalid(..) | Keyring::TooLong(..) => Error::InvalidInput,
        Keyring::Ambiguous(_) => Error::Conflict,
        Keyring::NotSupportedByStore(_) => Error::Unsupported,
        Keyring::BadEncoding(mut data) | Keyring::BadDataFormat(mut data, _) => {
            data.zeroize();
            Error::Internal
        }
        _ => Error::Unavailable,
    }
}

#[test]
fn gateway_credentials_do_not_reuse_existing_profile_targets() {
    assert_eq!(PROFILE_SERVICE, "com.sagehou.termera");
    assert_ne!(GATEWAY_SERVICE, PROFILE_SERVICE);
}
