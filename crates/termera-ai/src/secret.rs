// SPDX-License-Identifier: GPL-3.0-only

//! A credential buffer that never renders its contents.

use std::fmt;

use termera_domain::Error;

/// Largest credential the AI services accept.
pub const MAX_SECRET_BYTES: usize = 8 * 1024;

/// One credential value held in memory for the lifetime of a request.
///
/// The value is zeroed when dropped and its `Debug` representation is redacted.
/// It is never included in a model context, an audit entry, or an error.
pub struct SecretText {
    bytes: Vec<u8>,
}

impl SecretText {
    pub fn new(text: impl Into<String>) -> Result<Self, Error> {
        let text = text.into();
        if text.is_empty()
            || text.len() > MAX_SECRET_BYTES
            || text.chars().any(|character| character.is_control())
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            bytes: text.into_bytes(),
        })
    }

    /// Read the credential for the one call that needs it.
    pub fn expose(&self) -> &str {
        // Construction accepts only `String` input, so the buffer stays valid UTF-8.
        std::str::from_utf8(&self.bytes).unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// A credential is never empty; the method exists for lint symmetry.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

impl fmt::Debug for SecretText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretText(<redacted>)")
    }
}

impl Drop for SecretText {
    fn drop(&mut self) {
        self.bytes.fill(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_redacted_and_bounded() {
        let secret = SecretText::new("sk-live-0123456789").unwrap();
        assert_eq!(secret.expose(), "sk-live-0123456789");
        assert_eq!(format!("{secret:?}"), "SecretText(<redacted>)");
        assert_eq!(secret.len(), 18);

        assert!(SecretText::new("").is_err());
        assert!(SecretText::new("line\nbreak").is_err());
        assert!(SecretText::new("x".repeat(MAX_SECRET_BYTES + 1)).is_err());
    }
}
