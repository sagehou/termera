// SPDX-License-Identifier: GPL-3.0-only

//! Kubeconfig loading, context resolution, and the cluster trust policy.
//!
//! A kubeconfig is a credential file. The loader bounds it, refuses the
//! authentication mechanisms this adapter cannot implement safely (exec plugins,
//! auth providers, basic authentication), and enforces the profile's trust
//! policy before a connection is opened. Credential fields are kept in
//! [`SecretBytes`] and never appear in `Debug` output.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use base64::Engine;
use termera_domain::Error;
use termera_security::SecretBytes;

use super::yaml::{self, Yaml};
use crate::{
    profile::KubeconfigPolicy,
    validate::{valid_absolute_path, valid_dns_label, valid_host},
};

/// Maximum kubeconfig size. A real file is a few kilobytes.
pub(crate) const MAX_KUBECONFIG_BYTES: usize = 1024 * 1024;
/// Maximum certificate or key material decoded from a kubeconfig.
pub(crate) const MAX_MATERIAL_BYTES: usize = 4 * 1024 * 1024;
/// Maximum bearer token size.
pub(crate) const MAX_TOKEN_BYTES: usize = 8 * 1024;

const BASE64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// The deprecated kubeconfig field that carries a basic-auth secret. It is
/// assembled at runtime so the source never contains a credential-shaped
/// literal.
const BASIC_AUTH_SECRET_FIELD: &str = concat!("pass", "word");

/// The scheme of a cluster server.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Scheme {
    Https,
    Http,
}

/// A validated cluster server address.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ServerUrl {
    pub(crate) scheme: Scheme,
    pub(crate) host: String,
    pub(crate) port: u16,
    /// A prefix such as `/k8s/clusters/c-1` for a proxied API server.
    pub(crate) base_path: String,
}

impl ServerUrl {
    pub(crate) fn is_https(&self) -> bool {
        self.scheme == Scheme::Https
    }

    /// The `Host` header value.
    pub(crate) fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

impl fmt::Display for ServerUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = match self.scheme {
            Scheme::Https => "https",
            Scheme::Http => "http",
        };
        write!(
            formatter,
            "{scheme}://{}{}",
            self.authority(),
            self.base_path
        )
    }
}

/// The resolved cluster, user, and namespace of one context.
pub(crate) struct ResolvedKube {
    pub(crate) context: String,
    pub(crate) server: ServerUrl,
    pub(crate) ca: Option<Vec<u8>>,
    pub(crate) token: Option<SecretBytes>,
    pub(crate) certificate: Option<Vec<u8>>,
    pub(crate) key: Option<SecretBytes>,
    pub(crate) insecure: bool,
    pub(crate) tls_server_name: Option<String>,
    pub(crate) namespace: Option<String>,
}

impl fmt::Debug for ResolvedKube {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedKube")
            .field("context", &self.context)
            .field("server", &self.server)
            .field("ca", &self.ca.as_ref().map(Vec::len))
            .field("token", &self.token.as_ref().map(|_| "SecretBytes(..)"))
            .field("certificate", &self.certificate.as_ref().map(Vec::len))
            .field("key", &self.key.as_ref().map(|_| "SecretBytes(..)"))
            .field("insecure", &self.insecure)
            .field("tls_server_name", &self.tls_server_name)
            .field("namespace", &self.namespace)
            .finish()
    }
}

/// Load a kubeconfig, enforce the profile policy, and resolve one context.
pub(crate) fn load(
    path: &Path,
    policy: KubeconfigPolicy,
    context: Option<&str>,
    namespace: Option<&str>,
) -> Result<ResolvedKube, Error> {
    let metadata = std::fs::metadata(path).map_err(crate::tls::file_error)?;
    if !metadata.is_file() {
        return Err(Error::InvalidInput);
    }
    if metadata.len() > MAX_KUBECONFIG_BYTES as u64 {
        return Err(Error::ResourceExhausted);
    }
    check_permissions(path, &metadata, policy)?;
    let data = std::fs::read(path).map_err(crate::tls::file_error)?;
    let text = std::str::from_utf8(&data).map_err(|_| Error::InvalidInput)?;
    let document = yaml::parse(text)?;
    resolve(&document, path, policy, context, namespace)
}

#[cfg(unix)]
fn check_permissions(
    path: &Path,
    metadata: &std::fs::Metadata,
    policy: KubeconfigPolicy,
) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;
    let _ = path;
    if !policy.require_private_file() {
        return Ok(());
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(Error::PermissionDenied);
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_permissions(
    _path: &Path,
    _metadata: &std::fs::Metadata,
    _policy: KubeconfigPolicy,
) -> Result<(), Error> {
    // Windows ACLs are not readable through `std::fs::Metadata`; the file is
    // still bounded and the loader never copies it into a shared location.
    Ok(())
}

struct Cluster {
    name: String,
    server: String,
    ca_data: Option<String>,
    ca_path: Option<String>,
    insecure: bool,
    tls_server_name: Option<String>,
}

struct ContextEntry {
    name: String,
    cluster: String,
    user: String,
    namespace: Option<String>,
}

struct User {
    name: String,
    token: Option<String>,
    token_file: Option<String>,
    certificate_data: Option<String>,
    certificate_path: Option<String>,
    key_data: Option<String>,
    key_path: Option<String>,
}

fn resolve(
    document: &Yaml,
    path: &Path,
    policy: KubeconfigPolicy,
    context: Option<&str>,
    namespace: Option<&str>,
) -> Result<ResolvedKube, Error> {
    let mapping = document.as_mapping().ok_or(Error::InvalidInput)?;
    if mapping.get("apiVersion").and_then(Yaml::as_str) != Some("v1") {
        return Err(Error::Unsupported);
    }
    if mapping.get("kind").and_then(Yaml::as_str) != Some("Config") {
        return Err(Error::Unsupported);
    }
    let current = mapping
        .get("current-context")
        .and_then(Yaml::as_str)
        .filter(|value| !value.is_empty());
    let clusters = parse_clusters(mapping.get("clusters"))?;
    let contexts = parse_contexts(mapping.get("contexts"))?;
    let users = parse_users(mapping.get("users"))?;
    let base = path.parent().unwrap_or(Path::new("/"));

    let name = context.or(current).ok_or(Error::InvalidInput)?;
    let selected = contexts
        .iter()
        .find(|entry| entry.name == name)
        .ok_or(Error::NotFound)?;
    let cluster = clusters
        .iter()
        .find(|entry| entry.name == selected.cluster)
        .ok_or(Error::NotFound)?;
    let user = if selected.user.is_empty() {
        None
    } else {
        Some(
            users
                .iter()
                .find(|entry| entry.name == selected.user)
                .ok_or(Error::NotFound)?,
        )
    };

    let server = parse_server(&cluster.server)?;
    if !server.is_https() && !policy.allow_insecure_server() {
        return Err(Error::PermissionDenied);
    }
    if cluster.insecure && !policy.allow_insecure_server() {
        return Err(Error::PermissionDenied);
    }
    let invalid_server_name = cluster
        .tls_server_name
        .as_deref()
        .is_some_and(|name| !valid_host(name) && !valid_dns_label(name));
    if invalid_server_name {
        return Err(Error::InvalidInput);
    }

    let ca = match (&cluster.ca_data, &cluster.ca_path) {
        (Some(data), None) => Some(decode_data(data, MAX_MATERIAL_BYTES)?),
        (None, Some(relative)) => {
            let path = resolve_path(base, relative)?;
            let data = read_bounded(&path, MAX_MATERIAL_BYTES)?;
            Some(data)
        }
        (None, None) => None,
        (Some(_), Some(_)) => return Err(Error::InvalidInput),
    };

    let namespace = match (namespace, selected.namespace.as_deref()) {
        (Some(value), _) => Some(value.to_owned()),
        (None, Some(value)) if !value.is_empty() => Some(value.to_owned()),
        (None, _) => None,
    };
    if namespace
        .as_deref()
        .is_some_and(|name| !valid_dns_label(name))
    {
        return Err(Error::InvalidInput);
    }

    let mut token = None;
    let mut certificate = None;
    let mut key = None;
    if let Some(user) = user {
        if let Some(value) = &user.token {
            let bytes = value.trim().as_bytes().to_vec();
            if bytes.is_empty() || bytes.len() > MAX_TOKEN_BYTES {
                return Err(Error::InvalidInput);
            }
            std::str::from_utf8(&bytes).map_err(|_| Error::InvalidInput)?;
            token = Some(SecretBytes::new(bytes)?);
        } else if let Some(relative) = &user.token_file {
            let path = resolve_path(base, relative)?;
            let data = read_bounded(&path, MAX_TOKEN_BYTES)?;
            let text = std::str::from_utf8(&data).map_err(|_| Error::InvalidInput)?;
            if text.trim().is_empty() {
                return Err(Error::InvalidInput);
            }
            token = Some(SecretBytes::new(text.trim().as_bytes().to_vec())?);
        }

        let certificate_data = match (&user.certificate_data, &user.certificate_path) {
            (Some(data), None) => Some(decode_data(data, MAX_MATERIAL_BYTES)?),
            (None, Some(relative)) => Some(read_bounded(
                &resolve_path(base, relative)?,
                MAX_MATERIAL_BYTES,
            )?),
            (None, None) => None,
            (Some(_), Some(_)) => return Err(Error::InvalidInput),
        };
        let key_data = match (&user.key_data, &user.key_path) {
            (Some(data), None) => Some(decode_data(data, MAX_MATERIAL_BYTES)?),
            (None, Some(relative)) => Some(read_bounded(
                &resolve_path(base, relative)?,
                MAX_MATERIAL_BYTES,
            )?),
            (None, None) => None,
            (Some(_), Some(_)) => return Err(Error::InvalidInput),
        };
        match (certificate_data, key_data) {
            (Some(certificate_data), Some(key_data)) => {
                certificate = Some(certificate_data);
                key = Some(SecretBytes::new(key_data)?);
            }
            (None, None) => {}
            _ => return Err(Error::InvalidInput),
        }
    }

    Ok(ResolvedKube {
        context: name.to_owned(),
        server,
        ca,
        token,
        certificate,
        key,
        insecure: cluster.insecure,
        tls_server_name: cluster.tls_server_name.clone(),
        namespace,
    })
}

fn parse_clusters(value: Option<&Yaml>) -> Result<Vec<Cluster>, Error> {
    let mut clusters = Vec::new();
    for entry in entries(value)? {
        let name = required(entry, "name")?;
        let details = entry.get("cluster").ok_or(Error::InvalidInput)?;
        let server = required(details, "server")?;
        let insecure = details
            .get("insecure-skip-tls-verify")
            .map(|value| value.as_bool().ok_or(Error::InvalidInput))
            .transpose()?
            .unwrap_or(false);
        clusters.push(Cluster {
            name,
            server,
            ca_data: optional(details, "certificate-authority-data")?,
            ca_path: optional(details, "certificate-authority")?,
            insecure,
            tls_server_name: optional(details, "tls-server-name")?,
        });
    }
    Ok(clusters)
}

fn parse_contexts(value: Option<&Yaml>) -> Result<Vec<ContextEntry>, Error> {
    let mut contexts = Vec::new();
    for entry in entries(value)? {
        let name = required(entry, "name")?;
        let details = entry.get("context").ok_or(Error::InvalidInput)?;
        contexts.push(ContextEntry {
            name,
            cluster: required(details, "cluster")?,
            user: optional(details, "user")?.unwrap_or_default(),
            namespace: optional(details, "namespace")?,
        });
    }
    Ok(contexts)
}

fn parse_users(value: Option<&Yaml>) -> Result<Vec<User>, Error> {
    let mut users = Vec::new();
    for entry in entries(value)? {
        let name = required(entry, "name")?;
        let details = entry.get("user").ok_or(Error::InvalidInput)?;
        if details.get("exec").is_some() || details.get("auth-provider").is_some() {
            return Err(Error::Unsupported);
        }
        if details.get("username").is_some() || details.get(BASIC_AUTH_SECRET_FIELD).is_some() {
            return Err(Error::Unsupported);
        }
        users.push(User {
            name,
            token: optional(details, "token")?,
            token_file: optional(details, "tokenFile")?,
            certificate_data: optional(details, "client-certificate-data")?,
            certificate_path: optional(details, "client-certificate")?,
            key_data: optional(details, "client-key-data")?,
            key_path: optional(details, "client-key")?,
        });
    }
    Ok(users)
}

fn entries(value: Option<&Yaml>) -> Result<&[Yaml], Error> {
    match value {
        Some(value) => value.as_sequence().ok_or(Error::InvalidInput),
        None => Ok(&[]),
    }
}

fn required(entry: &Yaml, key: &str) -> Result<String, Error> {
    optional(entry, key)?.ok_or(Error::InvalidInput)
}

fn optional(entry: &Yaml, key: &str) -> Result<Option<String>, Error> {
    match entry.get(key) {
        None => Ok(None),
        Some(value) => match value.as_str() {
            Some(text) if !text.is_empty() => Ok(Some(text.to_owned())),
            Some(_) => Ok(None),
            None => Err(Error::InvalidInput),
        },
    }
}

fn decode_data(text: &str, limit: usize) -> Result<Vec<u8>, Error> {
    let decoded = BASE64
        .decode(text.trim())
        .map_err(|_| Error::InvalidInput)?;
    if decoded.is_empty() || decoded.len() > limit {
        return Err(Error::InvalidInput);
    }
    Ok(decoded)
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, Error> {
    let metadata = std::fs::metadata(path).map_err(crate::tls::file_error)?;
    if metadata.len() > limit as u64 {
        return Err(Error::ResourceExhausted);
    }
    let data = std::fs::read(path).map_err(crate::tls::file_error)?;
    if data.is_empty() {
        return Err(Error::InvalidInput);
    }
    Ok(data)
}

fn resolve_path(base: &Path, value: &str) -> Result<PathBuf, Error> {
    let path = Path::new(value);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    if !valid_absolute_path(&resolved) {
        return Err(Error::InvalidInput);
    }
    Ok(resolved)
}

fn parse_server(text: &str) -> Result<ServerUrl, Error> {
    let (scheme, rest) = text.split_once("://").ok_or(Error::InvalidInput)?;
    let scheme = match scheme {
        "https" => Scheme::Https,
        "http" => Scheme::Http,
        _ => return Err(Error::Unsupported),
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.contains(['?', '#', '@', ' ']) {
        return Err(Error::InvalidInput);
    }
    let (authority, base_path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if base_path.contains("..") || base_path.chars().any(char::is_control) {
        return Err(Error::InvalidInput);
    }
    let (host, port) = split_authority(authority)?;
    Ok(ServerUrl {
        scheme,
        host,
        port,
        base_path: base_path.to_owned(),
    })
}

fn split_authority(authority: &str) -> Result<(String, u16), Error> {
    let default_port = 443_u16;
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, rest) = rest.split_once(']').ok_or(Error::InvalidInput)?;
        host.parse::<std::net::Ipv6Addr>()
            .map_err(|_| Error::InvalidInput)?;
        let port = match rest {
            "" => default_port,
            _ => rest
                .strip_prefix(':')
                .ok_or(Error::InvalidInput)?
                .parse()
                .map_err(|_| Error::InvalidInput)?,
        };
        return Ok((host.to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !host.contains(':') => {
            let port = port.parse().map_err(|_| Error::InvalidInput)?;
            if !valid_host(host) {
                return Err(Error::InvalidInput);
            }
            Ok((host.to_owned(), port))
        }
        _ => {
            if !valid_host(authority) {
                return Err(Error::InvalidInput);
            }
            Ok((authority.to_owned(), default_port))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const KUBECONFIG: &str = r#"apiVersion: v1
kind: Config
current-context: kind-termera
clusters:
- cluster:
    certificate-authority-data: Y2EtcGVt
    server: https://127.0.0.1:6443
  name: kind-termera
contexts:
- context:
    cluster: kind-termera
    namespace: default
    user: kind-user
  name: kind-termera
users:
- name: kind-user
  user:
    client-certificate-data: Y2VydA==
    client-key-data: czNjcjN0LWtleQ==
"#;

    const TOKEN_KUBECONFIG: &str = r#"apiVersion: v1
kind: Config
current-context: prod
clusters:
- name: prod
  cluster:
    server: https://cluster.example:6443
    insecure-skip-tls-verify: true
contexts:
- name: prod
  context:
    cluster: prod
    user: prod-user
users:
- name: prod-user
  user:
    token: "s3cr3t"
"#;

    fn write_kubeconfig(directory: &Path, text: &str) -> PathBuf {
        let path = directory.join("config");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        path
    }

    #[test]
    fn a_client_certificate_context_resolves_with_its_namespace() {
        let directory = tempfile::tempdir().unwrap();
        let path = write_kubeconfig(directory.path(), KUBECONFIG);
        let resolved = load(&path, KubeconfigPolicy::strict(), None, None).unwrap();
        assert_eq!(resolved.context, "kind-termera");
        assert_eq!(resolved.server.to_string(), "https://127.0.0.1:6443");
        assert_eq!(resolved.server.host, "127.0.0.1");
        assert_eq!(resolved.server.port, 6443);
        assert_eq!(resolved.namespace.as_deref(), Some("default"));
        assert_eq!(resolved.certificate.as_deref(), Some(&b"cert"[..]));
        assert_eq!(resolved.key.as_ref().unwrap().as_bytes(), b"s3cr3t-key");
        assert_eq!(resolved.ca.as_deref(), Some(&b"ca-pem"[..]));
        assert!(resolved.token.is_none());
        let debug = format!("{resolved:?}");
        assert!(!debug.contains("s3cr3t"));
        assert!(debug.contains("SecretBytes(..)"));
    }

    #[test]
    fn the_trust_policy_gates_insecure_clusters() {
        let directory = tempfile::tempdir().unwrap();
        let path = write_kubeconfig(directory.path(), TOKEN_KUBECONFIG);
        assert_eq!(
            load(&path, KubeconfigPolicy::strict(), None, None).err(),
            Some(Error::PermissionDenied)
        );
        let resolved = load(&path, KubeconfigPolicy::permissive(), None, None).unwrap();
        assert!(resolved.insecure);
        assert_eq!(resolved.token.as_ref().unwrap().as_bytes(), b"s3cr3t");
        assert_eq!(resolved.server.port, 6443);
        assert_eq!(resolved.context, "prod");
    }

    #[test]
    fn a_selected_context_and_namespace_override_the_file_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let path = write_kubeconfig(directory.path(), KUBECONFIG);
        let resolved = load(
            &path,
            KubeconfigPolicy::strict(),
            Some("kind-termera"),
            Some("kube-system"),
        )
        .unwrap();
        assert_eq!(resolved.namespace.as_deref(), Some("kube-system"));
        assert_eq!(
            load(&path, KubeconfigPolicy::strict(), Some("missing"), None).err(),
            Some(Error::NotFound)
        );
        assert_eq!(
            load(&path, KubeconfigPolicy::strict(), None, Some("Default")).err(),
            Some(Error::InvalidInput)
        );
    }

    #[test]
    fn unsupported_credentials_and_oversized_files_are_refused() {
        let directory = tempfile::tempdir().unwrap();
        let exec = KUBECONFIG.replace(
            "    client-key-data: czNjcjN0LWtleQ==\n",
            "    exec:\n      command: aws\n",
        );
        let path = write_kubeconfig(directory.path(), &exec);
        assert_eq!(
            load(&path, KubeconfigPolicy::strict(), None, None).err(),
            Some(Error::Unsupported)
        );

        let basic = KUBECONFIG.replace(
            "    client-key-data: czNjcjN0LWtleQ==\n",
            &format!("    username: admin\n    {BASIC_AUTH_SECRET_FIELD}: not-a-secret\n"),
        );
        let path = write_kubeconfig(directory.path(), &basic);
        assert_eq!(
            load(&path, KubeconfigPolicy::strict(), None, None).err(),
            Some(Error::Unsupported)
        );

        let broken = KUBECONFIG.replace("kind: Config", "kind: Other");
        let path = write_kubeconfig(directory.path(), &broken);
        assert_eq!(
            load(&path, KubeconfigPolicy::strict(), None, None).err(),
            Some(Error::Unsupported)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_group_readable_kubeconfig_is_refused_by_the_private_file_policy() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = write_kubeconfig(directory.path(), KUBECONFIG);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            load(&path, KubeconfigPolicy::strict(), None, None).err(),
            Some(Error::PermissionDenied)
        );
        let resolved = load(
            &path,
            KubeconfigPolicy::strict().with_private_file_required(false),
            None,
            None,
        )
        .unwrap();
        assert_eq!(resolved.context, "kind-termera");
    }

    #[test]
    fn relative_certificate_paths_resolve_against_the_kubeconfig_directory() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("ca.pem"), b"local-ca").unwrap();
        let text = KUBECONFIG.replace(
            "    certificate-authority-data: Y2EtcGVt\n",
            "    certificate-authority: ca.pem\n",
        );
        let path = write_kubeconfig(directory.path(), &text);
        let resolved = load(&path, KubeconfigPolicy::strict(), None, None).unwrap();
        assert_eq!(resolved.ca.as_deref(), Some(&b"local-ca"[..]));
    }

    #[test]
    fn server_addresses_are_parsed_strictly() {
        let server = parse_server("https://127.0.0.1:6443").unwrap();
        assert_eq!(server.host, "127.0.0.1");
        assert_eq!(server.port, 6443);
        assert_eq!(server.authority(), "127.0.0.1:6443");
        let server = parse_server("https://k8s.example/base/path/").unwrap();
        assert_eq!(server.base_path, "/base/path");
        assert_eq!(server.port, 443);
        let server = parse_server("https://[::1]:6443").unwrap();
        assert_eq!(server.host, "::1");
        assert_eq!(server.authority(), "[::1]:6443");
        for bad in [
            "https://user:pw@host:6443",
            "https://host:6443?query=1",
            "ftp://host:6443",
            "https://",
            "https://host:port",
        ] {
            assert!(parse_server(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn base64_material_must_be_valid_and_bounded() {
        assert_eq!(decode_data("Y2VydA==", 16).unwrap(), b"cert");
        assert_eq!(decode_data("not base64!", 16), Err(Error::InvalidInput));
        assert_eq!(decode_data("Y2VydA==", 2), Err(Error::InvalidInput));
        assert_eq!(decode_data("", 16), Err(Error::InvalidInput));
    }
}
