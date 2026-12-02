// SPDX-License-Identifier: GPL-3.0-only

use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;
use termera_domain::{Error, Owner, SecretRef};

use crate::{
    MAX_SECRET_BYTES, Passphrase, SecretBytes, SecretStore, account, encryption::ENVELOPE_OVERHEAD,
};

const MARKER_FILE: &str = "vault.age";
const MARKER: &[u8] = b"termera vault v1\n";

pub struct EncryptedVault {
    directory: PathBuf,
    passphrase: Passphrase,
}

impl EncryptedVault {
    /// Initialise an app-owned directory, or unlock an existing encrypted vault.
    pub fn open(directory: impl AsRef<Path>, passphrase: Passphrase) -> Result<Self, Error> {
        let directory = directory.as_ref();
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .recursive(true)
            .create(directory)
            .map_err(io_error)?;
        let metadata = fs::symlink_metadata(directory).map_err(io_error)?;
        if !metadata.is_dir() {
            return Err(Error::InvalidInput);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(Error::PermissionDenied);
            }
        }

        let marker = directory.join(MARKER_FILE);
        if !marker.try_exists().map_err(io_error)? {
            for entry in fs::read_dir(directory).map_err(io_error)? {
                let path = entry.map_err(io_error)?.path();
                if path != marker && path.extension().is_some_and(|ext| ext == "age") {
                    return Err(Error::Conflict);
                }
            }
            let encrypted = passphrase.encrypt(MARKER)?;
            match write_file(&marker, &encrypted, false) {
                Ok(()) => {
                    return Ok(Self {
                        directory: directory.to_owned(),
                        passphrase,
                    });
                }
                Err(Error::Conflict) => {}
                Err(error) => return Err(error),
            }
        }

        let encrypted = read_file(&marker, MARKER.len() + ENVELOPE_OVERHEAD)?;
        if passphrase.open(&encrypted, MARKER.len())?.as_slice() != MARKER {
            return Err(Error::AuthenticationFailed);
        }
        Ok(Self {
            directory: directory.to_owned(),
            passphrase,
        })
    }

    fn entry(&self, owner: Owner, reference: SecretRef) -> (PathBuf, String) {
        let id = account(owner, reference);
        let path = self.directory.join(format!("{id}.age"));
        (path, format!("termera credential v1 {id}\n"))
    }
}

impl SecretStore for EncryptedVault {
    fn read(&self, owner: Owner, reference: SecretRef) -> Result<SecretBytes, Error> {
        let (path, binding) = self.entry(owner, reference);
        let limit = MAX_SECRET_BYTES + binding.len();
        let encrypted = read_file(&path, limit + ENVELOPE_OVERHEAD)?;
        let plaintext = self.passphrase.open(&encrypted, limit)?;
        let secret = plaintext
            .strip_prefix(binding.as_bytes())
            .ok_or(Error::AuthenticationFailed)?;
        SecretBytes::new(secret.to_vec())
    }

    fn write(&self, owner: Owner, reference: SecretRef, secret: &SecretBytes) -> Result<(), Error> {
        let (path, binding) = self.entry(owner, reference);
        let encrypted = self
            .passphrase
            .seal(binding.as_bytes(), secret.as_bytes())?;
        write_file(&path, &encrypted, true)
    }

    fn delete(&self, owner: Owner, reference: SecretRef) -> Result<(), Error> {
        let (path, _) = self.entry(owner, reference);
        fs::remove_file(path).map_err(io_error)
    }
}

fn write_file(path: &Path, data: &[u8], replace: bool) -> Result<(), Error> {
    let parent = path.parent().ok_or(Error::InvalidInput)?;
    let mut file = NamedTempFile::new_in(parent).map_err(io_error)?;
    file.write_all(data).map_err(io_error)?;
    file.as_file().sync_all().map_err(io_error)?;
    if replace {
        file.persist(path).map_err(|error| io_error(error.error))?;
    } else {
        file.persist_noclobber(path)
            .map_err(|error| io_error(error.error))?;
    }
    Ok(())
}

fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>, Error> {
    if !fs::symlink_metadata(path).map_err(io_error)?.is_file() {
        return Err(Error::InvalidInput);
    }
    let file = File::open(path).map_err(io_error)?;
    if !file.metadata().map_err(io_error)?.is_file() {
        return Err(Error::InvalidInput);
    }
    let mut data = Vec::new();
    file.take((limit + 1) as u64)
        .read_to_end(&mut data)
        .map_err(io_error)?;
    if data.len() > limit {
        return Err(Error::ResourceExhausted);
    }
    Ok(data)
}

fn io_error(error: io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::NotFound => Error::NotFound,
        io::ErrorKind::AlreadyExists => Error::Conflict,
        io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        _ => Error::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use termera_domain::{TenantId, UserId};

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    fn password() -> Passphrase {
        Passphrase::new("fixture-only vault passphrase".into()).unwrap()
    }

    #[test]
    fn ciphertext_is_bound_to_the_owner_and_reopens_with_the_correct_password() {
        let temporary = tempdir().unwrap();
        let path = temporary.path().join("vault");
        let reference = SecretRef::new(1).unwrap();
        let data = b"fixture-token-value";
        let secret = SecretBytes::new(data.to_vec()).unwrap();
        let credential_file = {
            let vault = EncryptedVault::open(&path, password()).unwrap();
            vault.write(owner(1), reference, &secret).unwrap();
            assert_eq!(
                vault.read(owner(2), reference).unwrap_err(),
                Error::NotFound
            );
            let (file, _) = vault.entry(owner(1), reference);
            let encrypted = fs::read(&file).unwrap();
            assert!(encrypted.starts_with(b"age-encryption.org/v1\n"));
            assert!(!encrypted.windows(data.len()).any(|bytes| bytes == data));
            file
        };
        assert!(matches!(
            EncryptedVault::open(
                &path,
                Passphrase::new("incorrect fixture passphrase".into()).unwrap()
            ),
            Err(Error::AuthenticationFailed),
        ));

        let vault = EncryptedVault::open(&path, password()).unwrap();
        assert_eq!(vault.read(owner(1), reference).unwrap().as_bytes(), data);
        let (different_owner, _) = vault.entry(owner(2), reference);
        fs::copy(&credential_file, &different_owner).unwrap();
        assert_eq!(
            vault.read(owner(2), reference).unwrap_err(),
            Error::AuthenticationFailed
        );

        fs::remove_file(path.join(MARKER_FILE)).unwrap();
        assert!(matches!(
            EncryptedVault::open(&path, password()),
            Err(Error::Conflict)
        ));
        vault.delete(owner(1), reference).unwrap();
        assert_eq!(
            vault.read(owner(1), reference).unwrap_err(),
            Error::NotFound
        );
    }

    #[test]
    fn malformed_payload_and_short_passphrase_are_rejected() {
        assert!(matches!(
            Passphrase::new("short".into()),
            Err(Error::InvalidInput)
        ));
        assert_eq!(
            password().decrypt(b"garbage").unwrap_err(),
            Error::InvalidInput
        );
        assert_eq!(
            format!("{:?}", SecretBytes::new(b"sample".to_vec()).unwrap()),
            "SecretBytes(..)"
        );
    }
}
