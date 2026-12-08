// SPDX-License-Identifier: GPL-3.0-only

//! Versioned, encrypted revision files exchanged through a sync transport.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use termera_domain::Error;
use termera_security::Passphrase;

const MAGIC: &[u8; 4] = b"TSYN";
const CONTAINER_VERSION: u8 = 1;
const FILE_PREFIX: &str = "termera-sync-";
const FILE_SUFFIX: &str = ".json";
const DEVICE_BYTES: usize = 8;
const DEVICE_HEX: usize = DEVICE_BYTES * 2;
const NUMBER_HEX: usize = 16;
const MAX_HEADER_BYTES: usize = 4096;
const MAX_PARENTS: usize = 8;
const MAX_REVISION_NUMBER: u64 = 1 << 62;
/// Largest revision file accepted from a transport, including the header and age envelope.
pub const MAX_REVISION_BYTES: usize = 4 * 1024 * 1024 + 16 * 1024;
/// Most revision files listed for one endpoint.
pub const MAX_REVISIONS: usize = 4096;

/// An opaque per-installation identifier embedded in revision names.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DeviceId([u8; DEVICE_BYTES]);

impl DeviceId {
    pub fn random() -> Result<Self, Error> {
        let mut bytes = [0_u8; DEVICE_BYTES];
        getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
        Ok(Self(bytes))
    }

    pub fn from_hex(text: &str) -> Result<Self, Error> {
        if text.len() != DEVICE_HEX || !text.bytes().all(|byte| is_lower_hex(byte)) {
            return Err(Error::InvalidInput);
        }
        let mut bytes = [0_u8; DEVICE_BYTES];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)
                .map_err(|_| Error::InvalidInput)?;
        }
        Ok(Self(bytes))
    }

    pub fn to_hex(self) -> String {
        let mut text = String::with_capacity(DEVICE_HEX);
        for byte in self.0 {
            text.push_str(&format!("{byte:02x}"));
        }
        text
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(&self.to_hex())
    }
}

impl Serialize for DeviceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for DeviceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        DeviceId::from_hex(&text).map_err(de::Error::custom)
    }
}

/// A monotonically increasing revision number plus the device that created it.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RevisionId {
    number: u64,
    device: DeviceId,
}

impl RevisionId {
    pub fn new(number: u64, device: DeviceId) -> Result<Self, Error> {
        if number == 0 || number > MAX_REVISION_NUMBER {
            return Err(Error::InvalidInput);
        }
        Ok(Self { number, device })
    }

    pub const fn number(self) -> u64 {
        self.number
    }

    pub const fn device(self) -> DeviceId {
        self.device
    }

    pub fn next(self) -> Result<Self, Error> {
        Self::new(self.number.saturating_add(1), self.device)
    }

    /// The stable transport file name.
    pub fn file_name(self) -> String {
        format!(
            "{FILE_PREFIX}{:016x}-{}{FILE_SUFFIX}",
            self.number,
            self.device.to_hex()
        )
    }

    pub fn parse_name(name: &str) -> Result<Self, Error> {
        let rest = name
            .strip_prefix(FILE_PREFIX)
            .and_then(|name| name.strip_suffix(FILE_SUFFIX))
            .ok_or(Error::InvalidInput)?;
        let (number, device) = rest.split_once('-').ok_or(Error::InvalidInput)?;
        if number.len() != NUMBER_HEX || !number.bytes().all(is_lower_hex) {
            return Err(Error::InvalidInput);
        }
        let number = u64::from_str_radix(number, 16).map_err(|_| Error::InvalidInput)?;
        Self::new(number, DeviceId::from_hex(device)?)
    }
}

impl fmt::Display for RevisionId {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(&self.file_name())
    }
}

impl Serialize for RevisionId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.file_name())
    }
}

impl<'de> Deserialize<'de> for RevisionId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        RevisionId::parse_name(&text).map_err(de::Error::custom)
    }
}

fn is_lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

/// The visible part of a revision file. Its payload is encrypted.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevisionHeader {
    revision: u64,
    device: String,
    parents: Vec<String>,
    created_at_unix_seconds: u64,
}

impl RevisionHeader {
    pub fn new(
        id: RevisionId,
        parents: Vec<RevisionId>,
        created_at_unix_seconds: u64,
    ) -> Result<Self, Error> {
        if parents.len() > MAX_PARENTS {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            revision: id.number,
            device: id.device.to_hex(),
            parents: parents.iter().map(ToString::to_string).collect(),
            created_at_unix_seconds,
        })
    }

    pub fn id(&self) -> Result<RevisionId, Error> {
        RevisionId::new(self.revision, DeviceId::from_hex(&self.device)?)
    }

    pub fn parents(&self) -> Result<Vec<RevisionId>, Error> {
        self.parents
            .iter()
            .map(|name| RevisionId::parse_name(name))
            .collect()
    }

    pub const fn created_at_unix_seconds(&self) -> u64 {
        self.created_at_unix_seconds
    }
}

/// A decoded revision container.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedRevision {
    pub header: RevisionHeader,
    /// age ciphertext of the configuration archive.
    pub ciphertext: Vec<u8>,
}

/// Encode a revision file with a fixed header and an encrypted payload.
pub fn encode_revision(
    id: RevisionId,
    parents: Vec<RevisionId>,
    created_at_unix_seconds: u64,
    ciphertext: &[u8],
) -> Result<Vec<u8>, Error> {
    let header = RevisionHeader::new(id, parents, created_at_unix_seconds)?;
    let header = serde_json::to_vec(&header).map_err(|_| Error::Internal)?;
    if header.len() > MAX_HEADER_BYTES || ciphertext.len() > MAX_REVISION_BYTES {
        return Err(Error::ResourceExhausted);
    }
    let total = 4 + 1 + 4 + header.len() + ciphertext.len();
    if total > MAX_REVISION_BYTES {
        return Err(Error::ResourceExhausted);
    }
    let mut encoded = Vec::with_capacity(total);
    encoded.extend_from_slice(MAGIC);
    encoded.push(CONTAINER_VERSION);
    encoded.extend_from_slice(&(header.len() as u32).to_be_bytes());
    encoded.extend_from_slice(&header);
    encoded.extend_from_slice(ciphertext);
    Ok(encoded)
}

/// Decode and validate a revision file. The caller still authenticates and
/// decrypts the payload, and checks that the header matches the file name.
pub fn decode_revision(encoded: &[u8]) -> Result<DecodedRevision, Error> {
    if encoded.len() > MAX_REVISION_BYTES
        || encoded.len() < 4 + 1 + 4
        || &encoded[..4] != MAGIC
        || encoded[4] != CONTAINER_VERSION
    {
        return Err(Error::InvalidInput);
    }
    let header_len = u32::from_be_bytes(encoded[5..9].try_into().map_err(|_| Error::InvalidInput)?);
    let header_len = usize::try_from(header_len).map_err(|_| Error::InvalidInput)?;
    if header_len > MAX_HEADER_BYTES || 9 + header_len > encoded.len() {
        return Err(Error::InvalidInput);
    }
    let header: RevisionHeader =
        serde_json::from_slice(&encoded[9..9 + header_len]).map_err(|_| Error::InvalidInput)?;
    let ciphertext = encoded[9 + header_len..].to_vec();
    if ciphertext.is_empty() {
        return Err(Error::InvalidInput);
    }
    Ok(DecodedRevision { header, ciphertext })
}

/// Validate a transport listing and return it in ascending revision order.
pub fn sorted_revisions(mut revisions: Vec<RevisionId>) -> Result<Vec<RevisionId>, Error> {
    if revisions.len() > MAX_REVISIONS {
        return Err(Error::ResourceExhausted);
    }
    revisions.sort_unstable();
    revisions.dedup();
    Ok(revisions)
}

/// Encrypt an archive for transport. Run on a blocking worker.
pub fn encrypt_archive(archive: &[u8], passphrase: &Passphrase) -> Result<Vec<u8>, Error> {
    termera_storage::encrypt_configuration(archive, passphrase)
}

/// Decrypt and validate an archive received from a transport. Run on a blocking worker.
pub fn decrypt_archive(ciphertext: &[u8], passphrase: &Passphrase) -> Result<Vec<u8>, Error> {
    termera_storage::decrypt_configuration(ciphertext, passphrase)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(number: u64) -> RevisionId {
        RevisionId::new(number, DeviceId::from_hex("0123456789abcdef").unwrap()).unwrap()
    }

    #[test]
    fn names_round_trip_and_reject_unsafe_input() {
        let revision = id(7);
        let name = revision.file_name();
        assert_eq!(name, "termera-sync-0000000000000007-0123456789abcdef.json");
        assert_eq!(RevisionId::parse_name(&name), Ok(revision));
        for invalid in [
            "",
            "termera-sync-7-0123456789abcdef.json",
            "termera-sync-0000000000000007-0123456789ABCDEF.json",
            "termera-sync-0000000000000000-0123456789abcdef.json",
            "termera-sync-0000000000000007-0123456789abcdef.txt",
            "termera-sync-0000000000000007-0123456789abcde.json",
            "../termera-sync-0000000000000007-0123456789abcdef.json",
        ] {
            assert_eq!(RevisionId::parse_name(invalid), Err(Error::InvalidInput));
        }
        assert_eq!(
            RevisionId::new(0, revision.device()),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            RevisionId::new(MAX_REVISION_NUMBER + 1, revision.device()),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn revision_files_carry_a_bounded_authenticated_payload() {
        let parents = vec![id(1), id(2)];
        let encoded =
            encode_revision(id(3), parents.clone(), 1_800_000_000, b"ciphertext").unwrap();
        let decoded = decode_revision(&encoded).unwrap();
        assert_eq!(decoded.header.id().unwrap(), id(3));
        assert_eq!(decoded.header.parents().unwrap(), parents);
        assert_eq!(decoded.header.created_at_unix_seconds(), 1_800_000_000);
        assert_eq!(decoded.ciphertext, b"ciphertext");

        assert_eq!(
            encode_revision(id(3), vec![id(1); MAX_PARENTS + 1], 0, b"x"),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            encode_revision(id(3), Vec::new(), 0, &vec![0; MAX_REVISION_BYTES + 1]),
            Err(Error::ResourceExhausted)
        );
        assert_eq!(decode_revision(b"TSYN"), Err(Error::InvalidInput));
        assert_eq!(
            decode_revision(b"NOPE\x01\x00\x00\x00\x00"),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn sorting_is_bounded_and_deterministic() {
        let other = DeviceId::from_hex("fedcba9876543210").unwrap();
        let revisions = vec![
            RevisionId::new(3, other).unwrap(),
            id(2),
            id(2),
            RevisionId::new(3, DeviceId::from_hex("0123456789abcdef").unwrap()).unwrap(),
        ];
        let sorted = sorted_revisions(revisions).unwrap();
        assert_eq!(sorted.len(), 3);
        assert_eq!(sorted[0], id(2));
        assert_eq!(sorted[2].device(), other);
        assert_eq!(
            sorted_revisions(vec![id(1); MAX_REVISIONS + 1]),
            Err(Error::ResourceExhausted)
        );
    }
}
