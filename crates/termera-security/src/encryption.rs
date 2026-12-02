// SPDX-License-Identifier: GPL-3.0-only

use std::{
    io::{Read, Write},
    iter,
    sync::Mutex,
};

use age::{DecryptError, Decryptor, Encryptor, scrypt, secrecy::SecretString};
use termera_domain::Error;
use zeroize::Zeroizing;

const WORK_FACTOR: u8 = 17;
pub(crate) const ENVELOPE_OVERHEAD: usize = 8 * 1024;
const MAX_PLAINTEXT: usize = 4 * 1024 * 1024;
static SCRYPT: Mutex<()> = Mutex::new(());

/// Passphrases stay in memory for the lifetime of the unlocked service.
pub struct Passphrase(SecretString);

impl Passphrase {
    pub fn new(value: String) -> Result<Self, Error> {
        let value = Zeroizing::new(value);
        if value.len() > 1024 || value.trim().chars().count() < 12 {
            return Err(Error::InvalidInput);
        }
        Ok(Self(SecretString::from(value.as_str())))
    }

    /// Encrypt a bounded payload in the age format. Run on a blocking worker.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, Error> {
        self.seal(&[], plaintext)
    }

    /// Decrypt and authenticate the complete age payload. Run on a blocking worker.
    pub fn decrypt(&self, encrypted: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.open(encrypted, MAX_PLAINTEXT)
    }

    pub(crate) fn seal(&self, prefix: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, Error> {
        if plaintext.len().saturating_add(prefix.len()) > MAX_PLAINTEXT {
            return Err(Error::ResourceExhausted);
        }
        let _permit = SCRYPT.lock().map_err(|_| Error::Internal)?;
        let mut recipient = scrypt::Recipient::new(self.0.clone());
        recipient.set_work_factor(WORK_FACTOR);
        let encryptor = Encryptor::with_recipients(iter::once(&recipient as &dyn age::Recipient))
            .map_err(|_| Error::Internal)?;
        let mut writer = encryptor
            .wrap_output(Vec::new())
            .map_err(|_| Error::Internal)?;
        writer.write_all(prefix).map_err(|_| Error::Internal)?;
        writer.write_all(plaintext).map_err(|_| Error::Internal)?;
        writer.finish().map_err(|_| Error::Internal)
    }

    pub(crate) fn open(
        &self,
        encrypted: &[u8],
        max_plaintext: usize,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        if encrypted.len() > max_plaintext + ENVELOPE_OVERHEAD {
            return Err(Error::ResourceExhausted);
        }
        let decryptor = Decryptor::new_buffered(encrypted).map_err(|_| Error::InvalidInput)?;
        if !decryptor.is_scrypt() {
            return Err(Error::InvalidInput);
        }
        let _permit = SCRYPT.lock().map_err(|_| Error::Internal)?;
        let mut identity = scrypt::Identity::new(self.0.clone());
        identity.set_max_work_factor(WORK_FACTOR);
        let mut reader = decryptor
            .decrypt(iter::once(&identity as &dyn age::Identity))
            .map_err(|error| match error {
                DecryptError::DecryptionFailed
                | DecryptError::KeyDecryptionFailed
                | DecryptError::NoMatchingKeys => Error::AuthenticationFailed,
                DecryptError::ExcessiveWork { .. } => Error::ResourceExhausted,
                _ => Error::InvalidInput,
            })?
            .take((max_plaintext + 1) as u64);
        let mut plaintext =
            Zeroizing::new(Vec::with_capacity(encrypted.len().min(max_plaintext + 1)));
        reader
            .read_to_end(&mut plaintext)
            .map_err(|_| Error::InvalidInput)?;
        if plaintext.len() > max_plaintext {
            return Err(Error::ResourceExhausted);
        }
        Ok(plaintext)
    }
}
