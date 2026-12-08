// SPDX-License-Identifier: GPL-3.0-only

//! Shared TLS materials for the runtime and cluster transports.

use std::{path::Path, sync::Arc};

use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime},
};
use termera_domain::Error;
use webpki_roots::TLS_SERVER_ROOTS;

/// Public roots plus one optional certificate authority.
pub(crate) fn roots(root: Option<&[u8]>) -> Result<RootCertStore, Error> {
    let mut store = RootCertStore::empty();
    store.extend(TLS_SERVER_ROOTS.iter().cloned());
    if let Some(data) = root {
        let certificates = certificates(data)?;
        for certificate in certificates {
            store.add(certificate).map_err(|_| Error::InvalidInput)?;
        }
    }
    Ok(store)
}

/// Parse a PEM certificate bundle, or one DER certificate.
pub(crate) fn certificates(data: &[u8]) -> Result<Vec<CertificateDer<'static>>, Error> {
    if data.is_empty() {
        return Err(Error::InvalidInput);
    }
    let mut reader = data;
    let mut certificates = Vec::new();
    for certificate in rustls_pemfile::certs(&mut reader) {
        certificates.push(certificate.map_err(|_| Error::InvalidInput)?);
    }
    if certificates.is_empty() {
        // A DER certificate is one SEQUENCE; anything else is not a bundle.
        if data.first() != Some(&0x30) || data.len() < 4 {
            return Err(Error::InvalidInput);
        }
        certificates.push(CertificateDer::from(data.to_vec()));
    }
    Ok(certificates)
}

/// Read a certificate authority file.
pub(crate) fn read_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, Error> {
    let data = std::fs::read(path).map_err(file_error)?;
    certificates(&data)
}

/// Parse the private key of a client identity.
pub(crate) fn private_key(data: &[u8]) -> Result<PrivateKeyDer<'static>, Error> {
    let mut reader = data;
    rustls_pemfile::private_key(&mut reader)
        .map_err(|_| Error::InvalidInput)?
        .ok_or(Error::InvalidInput)
}

/// Build the client configuration for a TLS transport.
pub(crate) fn client_config(
    roots: RootCertStore,
    identity: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
) -> Result<Arc<ClientConfig>, Error> {
    let config = match identity {
        Some((chain, key)) => ClientConfig::builder()
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, key)
            .map_err(|_| Error::InvalidInput)?,
        None => ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    };
    Ok(Arc::new(config))
}

/// Build a client configuration that accepts any server certificate. It exists
/// only for a kubeconfig that disables verification and a profile policy that
/// allows it; the signature checks still use the installed provider's
/// algorithms.
pub(crate) fn insecure_client_config(
    identity: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
) -> Result<Arc<ClientConfig>, Error> {
    let builder = ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoVerification));
    let config = match identity {
        Some((chain, key)) => builder
            .with_client_auth_cert(chain, key)
            .map_err(|_| Error::InvalidInput)?,
        None => builder.with_no_client_auth(),
    };
    Ok(Arc::new(config))
}

/// A verifier that accepts the presented certificate chain. The handshake
/// signatures are still checked against the provider's supported algorithms.
struct NoVerification;

impl std::fmt::Debug for NoVerification {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NoVerification")
    }
}

fn provider() -> Result<&'static Arc<CryptoProvider>, rustls::Error> {
    CryptoProvider::get_default()
        .ok_or_else(|| rustls::Error::General("no crypto provider is installed".to_owned()))
}

impl ServerCertVerifier for NoVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            certificate,
            signature,
            &provider()?.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            signature,
            &provider()?.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider()
            .map(|provider| {
                provider
                    .signature_verification_algorithms
                    .supported_schemes()
            })
            .unwrap_or_default()
    }
}

/// Resolve the SNI name for a host or an explicit override.
pub(crate) fn server_name(name: &str) -> Result<ServerName<'static>, Error> {
    ServerName::try_from(name.to_owned()).map_err(|_| Error::InvalidInput)
}

pub(crate) fn file_error(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::NotFound => Error::NotFound,
        std::io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        _ => Error::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAF: &str = "-----BEGIN CERTIFICATE-----
MIIBhTCCASugAwIBAgIQIRi6zePL6mKjOipn+dNuaTAKBggqhkjOPQQDAjASMRAw
DgYDVQQKEwdBY21lIENvMB4XDTE3MTAyMDE5NDMwNloXDTE4MTAyMDE5NDMwNlow
EjEQMA4GA1UEChMHQWNtZSBDbzBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABD0d
7VNhbWvZLWPuj/RtHFjvtJBEwOkhbN/BnnE8rnZR8+sbwnc/KhCk3FhnpHZnQz7B
5aETbbIgmuvewdjvSBSjYzBhMA4GA1UdDwEB/wQEAwICpDATBgNVHSUEDDAKBggr
BgEFBQcDATAPBgNVHRMBAf8EBTADAQH/MCkGA1UdEQQiMCCCDmxvY2FsaG9zdDo1
NDUzgg4xMjcuMC4wLjE6NTQ1MzAKBggqhkjOPQQDAgNIADBFAiEA2zpJEPQyz6/l
Wf86aX6PepsntZv2GYlA5UpabfT2EZICICpJ5h/iI+i341gBmLiAFQOyTDT+/wQc
6MF9+Yw1Yy0t
-----END CERTIFICATE-----";

    #[test]
    fn pem_and_der_certificates_are_accepted() {
        let pem = certificates(LEAF.as_bytes()).unwrap();
        assert_eq!(pem.len(), 1);
        let der = {
            let mut reader = LEAF.as_bytes();
            let certificate = rustls_pemfile::certs(&mut reader).next().unwrap().unwrap();
            certificate.as_ref().to_vec()
        };
        assert_eq!(certificates(&der).unwrap().len(), 1);
        assert_eq!(certificates(b""), Err(Error::InvalidInput));
        assert_eq!(certificates(b"not a certificate"), Err(Error::InvalidInput));
    }

    #[test]
    fn roots_include_the_public_bundle_and_refuse_junk() {
        let store = roots(None).unwrap();
        assert!(!store.is_empty());
        assert_eq!(
            roots(Some(b"junk")).err(),
            Some(Error::InvalidInput)
        );
    }

    #[test]
    fn server_names_reject_an_empty_host() {
        assert!(server_name("docker.example").is_ok());
        assert!(server_name("127.0.0.1").is_ok());
        assert_eq!(server_name(""), Err(Error::InvalidInput));
    }

    #[test]
    fn a_missing_key_is_an_input_error() {
        assert_eq!(private_key(b"junk"), Err(Error::InvalidInput));
    }
}
