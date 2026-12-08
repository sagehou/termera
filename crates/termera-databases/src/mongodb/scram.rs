// SPDX-License-Identifier: GPL-3.0-only

//! SCRAM-SHA-256 client for MongoDB authentication.
//!
//! MongoDB stores and verifies server-side SCRAM verifiers. The adapter only
//! needs the client conversation: client-first, client-final with proof, and
//! verification of the server signature. SASLprep is not implemented; this
//! boundary accepts ASCII user names and passwords.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use termera_domain::Error;

type HmacSha256 = Hmac<Sha256>;

pub(crate) struct ScramClient {
    client_first_bare: String,
    server_first: String,
    secret: Vec<u8>,
    salted: [u8; 32],
    server_signature: Option<[u8; 32]>,
}

impl ScramClient {
    pub(crate) fn new(username: &str, secret: &[u8], nonce: &str) -> Result<Self, Error> {
        if username.is_empty()
            || username.len() > 256
            || !username.is_ascii()
            || secret.is_empty()
            || !secret.is_ascii()
            || nonce.is_empty()
            || nonce.len() > 256
        {
            return Err(Error::InvalidInput);
        }
        let escaped = username.replace('=', "=3D").replace(',', "=2C");
        Ok(Self {
            client_first_bare: format!("n={escaped},r={nonce}"),
            server_first: String::new(),
            secret: secret.to_vec(),
            salted: [0; 32],
            server_signature: None,
        })
    }

    pub(crate) fn first_message(&self) -> Vec<u8> {
        format!("n,,{}", self.client_first_bare).into_bytes()
    }

    pub(crate) fn continue_message(&mut self, server_first: &[u8]) -> Result<Vec<u8>, Error> {
        let server_first =
            std::str::from_utf8(server_first).map_err(|_| Error::AuthenticationFailed)?;
        let attributes = attributes(server_first)?;
        let server_nonce = value(&attributes, "r")?;
        let salt = value(&attributes, "s")?;
        let iterations = value(&attributes, "i")?
            .parse::<u32>()
            .map_err(|_| Error::AuthenticationFailed)?;
        if !(4096..=1_000_000).contains(&iterations) {
            return Err(Error::AuthenticationFailed);
        }
        let client_nonce = self
            .client_first_bare
            .split_once(",r=")
            .map(|(_, nonce)| nonce)
            .ok_or(Error::Internal)?;
        if !server_nonce.starts_with(client_nonce) || server_nonce.len() == client_nonce.len() {
            return Err(Error::AuthenticationFailed);
        }
        let salt = STANDARD
            .decode(salt)
            .map_err(|_| Error::AuthenticationFailed)?;
        if salt.is_empty() {
            return Err(Error::AuthenticationFailed);
        }
        self.server_first = server_first.to_owned();
        self.salted = pbkdf2_sha256(&self.secret, &salt, iterations);
        let client_key = hmac(&self.salted, b"Client Key");
        let stored_key = sha256(&client_key);
        let client_final_without_proof = format!("c=biws,r={server_nonce}");
        let auth_message = format!(
            "{},{},{}",
            self.client_first_bare, self.server_first, client_final_without_proof
        );
        let client_signature = hmac(&stored_key, auth_message.as_bytes());
        let proof = xor(&client_key, &client_signature);
        let server_key = hmac(&self.salted, b"Server Key");
        self.server_signature = Some(hmac(&server_key, auth_message.as_bytes()));
        Ok(format!("{client_final_without_proof},p={}", STANDARD.encode(proof)).into_bytes())
    }

    pub(crate) fn verify(&self, server_final: &[u8]) -> Result<(), Error> {
        let server_final =
            std::str::from_utf8(server_final).map_err(|_| Error::AuthenticationFailed)?;
        let attributes = attributes(server_final)?;
        if attributes.iter().any(|(key, _)| *key == "e") {
            return Err(Error::AuthenticationFailed);
        }
        let signature = value(&attributes, "v")?;
        let signature = STANDARD
            .decode(signature)
            .map_err(|_| Error::AuthenticationFailed)?;
        let expected = self.server_signature.ok_or(Error::AuthenticationFailed)?;
        if signature.len() != expected.len() || !constant_time_eq(&signature, &expected) {
            return Err(Error::AuthenticationFailed);
        }
        Ok(())
    }
}

pub(crate) fn nonce() -> Result<String, Error> {
    let mut bytes = [0_u8; 18];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
    Ok(STANDARD.encode(bytes))
}

fn attributes(message: &str) -> Result<Vec<(&str, &str)>, Error> {
    message
        .split(',')
        .map(|attribute| attribute.split_once('=').ok_or(Error::AuthenticationFailed))
        .collect()
}

fn value<'a>(attributes: &[(&'a str, &'a str)], key: &str) -> Result<&'a str, Error> {
    attributes
        .iter()
        .find_map(|(name, value)| (*name == key).then_some(*value))
        .ok_or(Error::AuthenticationFailed)
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    let bytes = mac.finalize().into_bytes();
    let mut output = [0_u8; 32];
    output.copy_from_slice(&bytes);
    output
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(data);
    let bytes = digest.finalize();
    let mut output = [0_u8; 32];
    output.copy_from_slice(&bytes);
    output
}

fn xor(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut output = [0_u8; 32];
    for (index, byte) in output.iter_mut().enumerate() {
        *byte = left[index] ^ right[index];
    }
    output
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (left, right) in left.iter().zip(right) {
        difference |= left ^ right;
    }
    difference == 0
}

fn pbkdf2_sha256(secret: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut first = Vec::with_capacity(salt.len() + 4);
    first.extend_from_slice(salt);
    first.extend_from_slice(&1_u32.to_be_bytes());
    let mut previous = hmac(secret, &first);
    let mut output = previous;
    for _ in 1..iterations {
        previous = hmac(secret, &previous);
        for (output, previous) in output.iter_mut().zip(previous) {
            *output ^= previous;
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_rfc_7677_sha_256_vector() {
        let nonce = "rOprNGfwEbeRWgbNEkqO";
        let mut client = ScramClient::new("user", b"pencil", nonce).unwrap();
        assert_eq!(
            client.first_message(),
            b"n,,n=user,r=rOprNGfwEbeRWgbNEkqO".to_vec()
        );
        let server_first = b"r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        let reply = client.continue_message(server_first).unwrap();
        assert_eq!(
            reply,
            b"c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=".to_vec()
        );
        client
            .verify(b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=")
            .unwrap();
        assert!(
            client
                .verify(b"v=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
                .is_err()
        );
    }

    #[test]
    fn rejects_a_server_nonce_prefix_mismatch() {
        let mut client = ScramClient::new("user", b"pencil", "client").unwrap();
        assert_eq!(
            client.continue_message(b"r=other,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096"),
            Err(Error::AuthenticationFailed)
        );
    }
}
