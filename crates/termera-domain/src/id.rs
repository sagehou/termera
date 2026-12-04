// SPDX-License-Identifier: GPL-3.0-only

use std::{fmt, num::NonZeroU128, str::FromStr};

use crate::Error;

macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub struct $name(NonZeroU128);

        impl $name {
            pub const fn new(value: u128) -> Result<Self, Error> {
                match NonZeroU128::new(value) {
                    Some(value) => Ok(Self(value)),
                    None => Err(Error::InvalidInput),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{:032x}", self.0)
            }
        }

        impl FromStr for $name {
            type Err = Error;

            fn from_str(text: &str) -> Result<Self, Error> {
                if text.len() != 32
                    || !text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                {
                    return Err(Error::InvalidInput);
                }
                let value = u128::from_str_radix(text, 16).map_err(|_| Error::InvalidInput)?;
                Self::new(value)
            }
        }
    };
}

id!(ConnectionId);
id!(SessionId);
id!(TenantId);
id!(UserId);
id!(
    /// Opaque reference to a credential held by a secure store.
    SecretRef
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_without_losing_high_bits() {
        let id = ConnectionId::new(u128::MAX).unwrap();
        assert_eq!(id.to_string(), "ffffffffffffffffffffffffffffffff");
        assert_eq!(id.to_string().parse(), Ok(id));
        assert_eq!(
            SessionId::new(1).unwrap().to_string(),
            "00000000000000000000000000000001"
        );
    }

    #[test]
    fn ids_require_the_canonical_nonzero_string() {
        for bad in [
            "",
            "1",
            "00000000000000000000000000000000",
            "+0000000000000000000000000000001",
            "0000000000000000000000000000000A",
            "0000000000000000000000000000000z",
            "00000000000000000000000000000001 ",
        ] {
            assert_eq!(bad.parse::<ConnectionId>(), Err(Error::InvalidInput));
        }
    }
}
