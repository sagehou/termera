// SPDX-License-Identifier: GPL-3.0-only

//! Shared TLS roots for the native-protocol and HTTP adapters.

use std::path::Path;

use rustls::{ClientConfig, RootCertStore, pki_types::CertificateDer};
use termera_domain::Error;
use webpki_roots::TLS_SERVER_ROOTS;

pub(crate) fn client_config(root: Option<&Path>) -> Result<ClientConfig, Error> {
    let mut roots = RootCertStore::empty();
    roots.extend(TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = root {
        add_root_certificate(&mut roots, path)?;
    }
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

fn add_root_certificate(roots: &mut RootCertStore, path: &Path) -> Result<(), Error> {
    let data = std::fs::read(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Error::NotFound,
        std::io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        _ => Error::Unavailable,
    })?;
    if data.is_empty() {
        return Err(Error::InvalidInput);
    }
    let mut reader = data.as_slice();
    let mut added = 0_usize;
    for certificate in rustls_pemfile::certs(&mut reader) {
        let certificate = certificate.map_err(|_| Error::InvalidInput)?;
        roots.add(certificate).map_err(|_| Error::InvalidInput)?;
        added += 1;
    }
    if added == 0 {
        roots
            .add(CertificateDer::from(data))
            .map_err(|_| Error::InvalidInput)?;
    }
    Ok(())
}
